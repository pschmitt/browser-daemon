//! The command-line client: `browser-daemon session list`, `profile backup create`, ...
//! It talks to the HTTP API of one node (peers are reached through it) and covers
//! what the dashboard does.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand};
use reqwest::Method;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::shares::{ShareKind, ShareView};
use crate::{MeshOverview, MeshProfile, MeshRecording, MeshSession};

type R<T> = Result<T, Box<dyn std::error::Error>>;

/// Exit statuses (clap itself uses 2 for a bad command line).
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_FOUND: i32 = 3;
pub const EXIT_UNREACHABLE: i32 = 4;
pub const EXIT_CANCELLED: i32 = 5;
pub const EXIT_UNAUTHORIZED: i32 = 6;

/// An error with its own exit status (others exit with 1).
#[derive(Debug)]
pub struct ExitError {
    pub code: i32,
    pub msg: String,
}

impl std::fmt::Display for ExitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for ExitError {}

fn fail<T>(code: i32, msg: impl Into<String>) -> R<T> {
    Err(Box::new(ExitError {
        code,
        msg: msg.into(),
    }))
}

/// The exit status for an error of a command.
pub fn exit_code(e: &(dyn std::error::Error + 'static)) -> i32 {
    e.downcast_ref::<ExitError>().map_or(1, |e| e.code)
}

const UNAUTHORIZED: &str = "Unauthorized: pass --secret-file (or set BROWSER_DAEMON_SECRET_FILE)";

/// Which daemon to talk to, and how.
#[derive(Args, Debug, Clone)]
pub struct Endpoint {
    /// Daemon to talk to; its peers are reachable through it (default: the
    /// first line of ~/.config/browser-daemon/url, else /etc/browser-daemon/url,
    /// else http://127.0.0.1:3001).
    #[arg(
        long,
        global = true,
        default_value_t = default_url(),
        env = "BROWSER_DAEMON_URL"
    )]
    pub url: String,

    /// File holding the cluster secret (default: the one the NixOS module's
    /// `clusterSecretFile` exports in `$BROWSER_DAEMON_SECRET_FILE`, else
    /// /run/secrets/browser-daemon/cluster-secret when readable).
    #[arg(long, global = true, env = "BROWSER_DAEMON_SECRET_FILE")]
    pub secret_file: Option<PathBuf>,
}

#[derive(Args, Debug, Clone)]
pub struct Conn {
    #[command(flatten)]
    pub endpoint: Endpoint,
    /// Print JSON instead of tables.
    #[arg(long, global = true)]
    pub json: bool,
}

/// The daemon a machine talks to when neither `--url` nor `BROWSER_DAEMON_URL`
/// says: a file, because a new environment variable does not reach shells that
/// started before it (tmux panes inherit the server's environment).
pub(crate) fn default_url() -> String {
    let user = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|dir| dir.join("browser-daemon/url"));
    user.into_iter()
        .chain([PathBuf::from("/etc/browser-daemon/url")])
        .find_map(|path| url_from(&std::fs::read_to_string(path).ok()?))
        .unwrap_or_else(|| "http://127.0.0.1:3001".to_owned())
}

/// The first non-empty, non-comment line of a URL file.
fn url_from(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
}

mod commands;
pub use commands::*;

pub async fn extension(args: ExtensionArgs) -> R<()> {
    let c = Client::connect(&args.conn).await?;
    let req = match args.cmd {
        ExtensionCmd::Pair {
            origin,
            lifetime_secs,
            remember,
        } => c
            .req(Method::POST, "/api/extension/pair")
            .json(&json!({"origin": origin, "lifetime_secs": lifetime_secs, "remember": remember})),
        ExtensionCmd::List => {
            let all = c.call(c.req(Method::GET, "/api/extension/nodes")).await?;
            if c.json {
                c.print_json(&all);
                return Ok(());
            }
            let rows: Vec<Vec<String>> = all["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| {
                    let text = |k: &str| n[k].as_str().unwrap_or("").to_string();
                    let expires = n["expires_at"].as_u64().unwrap_or(0);
                    vec![
                        text("name"),
                        text("browser"),
                        if n["online"].as_bool() == Some(true) {
                            "online"
                        } else {
                            "offline"
                        }
                        .into(),
                        n["tabs"].as_array().map_or(0, Vec::len).to_string(),
                        if text("version").is_empty() {
                            "-".into()
                        } else {
                            text("version")
                        },
                        if n["remembered"].as_bool() == Some(true) {
                            "yes"
                        } else {
                            "no"
                        }
                        .into(),
                        if expires == 0 {
                            "never".into()
                        } else {
                            until(expires, now_secs())
                        },
                        text("id"),
                    ]
                })
                .collect();
            table(
                &[
                    "NAME",
                    "BROWSER",
                    "STATUS",
                    "SHARED TABS",
                    "VERSION",
                    "REMEMBERED",
                    "EXPIRES",
                    "ID",
                ],
                &rows,
            );
            return Ok(());
        }
        ExtensionCmd::Show { browser } => {
            let all = c.call(c.req(Method::GET, "/api/extension/nodes")).await?;
            let found = all["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|n| {
                    n["id"].as_str() == Some(&browser) || n["name"].as_str() == Some(&browser)
                })
                .cloned();
            return match found {
                Some(n) => {
                    c.print_json(&n);
                    Ok(())
                }
                None => fail(EXIT_NOT_FOUND, format!("no paired browser {browser}")),
            };
        }
        ExtensionCmd::Revoke { id } => c.req(Method::DELETE, &format!("/api/extension/nodes/{id}")),
        ExtensionCmd::Command {
            id,
            tab,
            action,
            params,
        } => {
            let params = if params == "-" {
                let mut input = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
                input
            } else {
                params
            };
            let params: Value = serde_json::from_str(&params)?;
            c.req(Method::POST, &format!("/api/extension/nodes/{id}/command"))
                .json(&json!({"tab": tab, "action": action, "params": params}))
        }
    };
    c.print_json(&c.call(req).await?);
    Ok(())
}

/// For `browser-daemon tabs`: every session tab of the mesh, the sessions
/// (for their names) and the browsers paired with this daemon (their shared
/// tabs), as the API returns them.
pub(crate) async fn remote_tabs(conn: &Conn) -> R<(Value, Value, Value)> {
    let c = Client::connect(conn).await?;
    let nodes = c.call(c.req(Method::GET, "/api/extension/nodes")).await?;
    Ok((
        serde_json::to_value(&c.ov.targets)?,
        serde_json::to_value(&c.ov.sessions)?,
        nodes,
    ))
}

pub(crate) struct TabOpenOptions<'a> {
    pub group: Option<&'a str>,
    /// A Firefox container, by name or cookieStoreId.
    pub container: Option<&'a str>,
    pub background: bool,
}

/// Open a tab on an explicitly chosen mesh browser or managed session.
pub(crate) async fn new_remote_tab(
    conn: &Conn,
    node: Option<&str>,
    session: Option<&str>,
    target: Option<&str>,
    options: TabOpenOptions<'_>,
) -> R<Value> {
    let c = Client::connect(conn).await?;
    let browser = node.filter(|name| session.is_none() && c.check_node(name).is_err());
    if let Some(browser) = browser {
        let daemons: Vec<_> = std::iter::once(c.ov.local_node.name.clone())
            .chain(
                c.ov.peers
                    .iter()
                    .filter(|p| p.status == "online")
                    .map(|p| p.name.clone()),
            )
            .collect();
        let reports = futures_util::future::join_all(
            daemons
                .iter()
                .map(|daemon| c.call(c.req(Method::GET, &c.api(daemon, "/extension/nodes")))),
        )
        .await;
        let mut matches = Vec::new();
        for (daemon, report) in daemons.iter().zip(reports) {
            let report = match report {
                Ok(report) => report,
                Err(_) => continue,
            };
            let nodes: Vec<crate::extension::NodeInfo> =
                serde_json::from_value(report["nodes"].clone())?;
            matches.extend(
                nodes
                    .into_iter()
                    .filter(|n| {
                        n.online && (n.id.to_string() == browser || n.name.starts_with(browser))
                    })
                    .map(|n| (daemon, n)),
            );
        }
        if matches
            .iter()
            .any(|(_, n)| n.id.to_string() == browser || n.name == browser)
        {
            matches.retain(|(_, n)| n.id.to_string() == browser || n.name == browser);
        }
        let [(daemon, browser)] = matches.as_slice() else {
            return fail(
                EXIT_NOT_FOUND,
                if matches.is_empty() {
                    format!("No online shared browser '{browser}'")
                } else {
                    format!(
                        "More than one shared browser matches '{browser}'; use its exact name or UUID"
                    )
                },
            );
        };
        let tab = browser
            .opener()
            .ok_or("The browser owner must allow opening shared tabs")?;
        let path = c.api(daemon, &format!("/extension/nodes/{}/command", browser.id));
        let reply = c
            .call(c.req(Method::POST, &path).json(&json!({
                "tab": tab, "action": "open-tab", "params": { "url": target.unwrap_or("about:blank"), "tab_group": options.group, "container": options.container, "activate": !options.background },
            })))
            .await?;
        let tab = reply["result"]["tab"].as_u64().ok_or_else(|| {
            reply["error"]
                .as_str()
                .unwrap_or("The browser did not open a tab")
                .to_string()
        })?;
        return Ok(
            json!({ "id": format!("{}:{tab}", browser.name), "browser": browser.id, "tab": tab, "node": daemon }),
        );
    }
    if options.group.is_some() {
        return fail(
            2,
            "--tab-group requires a local or extension-backed browser",
        );
    }
    if options.container.is_some() {
        return fail(
            2,
            "--container requires a local or extension-backed Firefox",
        );
    }
    let (node, id) = if let Some(session) = session {
        let s = c.session(session, node)?;
        (s.node_name.clone(), s.session.id.to_string())
    } else {
        let node = c.node_or_local(node)?;
        let response = c
            .call(
                c.slow(Method::POST, &c.api(&node, "/sessions"))
                    .json(&json!({ "persistent": true })),
            )
            .await?;
        let id = response["id"]
            .as_str()
            .ok_or("The daemon did not return a session ID")?
            .into();
        (node, id)
    };
    let url = enc(target.unwrap_or("about:blank"));
    let path = c.devtools(
        &node,
        &format!(
            "/json/new?url={url}&session_id={id}&background={}",
            options.background
        ),
    );
    let result = c
        .call(c.req(Method::PUT, &path))
        .await
        .map_err(|error| format!("Could not open a tab in session {id} on {node}: {error}"))?;
    let tab = result["id"]
        .as_str()
        .ok_or("The daemon did not return a tab ID")?;
    Ok(json!({ "id": tab, "session": id, "node": node }))
}

/// For `browser-daemon tabs`: a command to a tab of a browser paired with the
/// daemon (the extension's `focus`, `close`, `screenshot`, `content`, `pdf`),
/// and its answer.
pub(crate) async fn shared_tab_call(
    conn: &Conn,
    node_id: &str,
    tab: &str,
    action: &str,
    params: Value,
) -> R<Value> {
    let c = Client::connect(conn).await?;
    let tab: u64 = tab
        .parse()
        .map_err(|_| format!("not a browser tab id: {tab}"))?;
    let path = format!("/api/extension/nodes/{}/command", enc(node_id));
    c.call(
        c.req(Method::POST, &path)
            .json(&json!({"tab": tab, "action": action, "params": params})),
    )
    .await
}

/// `shared_tab_call` without an answer (activate, close).
pub(crate) async fn shared_tab_command(
    conn: &Conn,
    node_id: &str,
    tab: &str,
    action: &str,
) -> R<()> {
    shared_tab_call(conn, node_id, tab, action, json!({})).await?;
    Ok(())
}

/// For `browser-daemon tabs screenshot|pdf|text|html`: one DevTools call on a
/// session tab (Chromium), over its node's `/devtools/page/{target}`.
pub(crate) async fn session_tab_cdp(
    conn: &Conn,
    node_url: &str,
    target: &str,
    method: &str,
    params: Value,
) -> R<Value> {
    use futures_util::{SinkExt as _, StreamExt as _};
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest as _, Message};
    let http = reqwest::Client::new();
    let base = conn.endpoint.url.trim_end_matches('/').to_string();
    let secret = crate::tui::find_secret(&http, &base, conn.endpoint.secret_file.as_ref()).await?;
    let ws = node_url
        .trim_end_matches('/')
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    let mut request = format!("{ws}/devtools/page/{}", enc(target)).into_client_request()?;
    if let Some(secret) = secret {
        request
            .headers_mut()
            .insert("X-Browser-Cluster-Secret", secret.parse()?);
    }
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| "the session's node did not answer")??;
    socket
        .send(Message::Text(
            json!({"id": 1, "method": method, "params": params})
                .to_string()
                .into(),
        ))
        .await?;
    let answer = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(message) = socket.next().await {
            if let Message::Text(text) = message? {
                let value: Value = serde_json::from_str(&text)?;
                if value["id"] == 1 {
                    return Ok::<Value, Box<dyn std::error::Error>>(value);
                }
            }
        }
        Err("the session closed the connection".into())
    })
    .await
    .map_err(|_| "the session did not answer in time")??;
    if let Some(message) = answer["error"]["message"].as_str() {
        return Err(format!("{method}: {message}").into());
    }
    Ok(answer["result"].clone())
}

/// For `browser-daemon tabs activate|close`: a session tab (DevTools
/// `/json/activate` or `/json/close` on its node).
pub(crate) async fn session_tab_command(
    conn: &Conn,
    node: &str,
    target: &str,
    action: &str,
) -> R<()> {
    let c = Client::connect(conn).await?;
    let path = c.devtools(node, &format!("/json/{action}/{}", enc(target)));
    c.call(c.req(Method::PUT, &path)).await?;
    Ok(())
}

struct Client {
    http: reqwest::Client,
    base: String,
    secret: Option<String>,
    json: bool,
    ov: MeshOverview,
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

/// As long as a node waits for a peer's slowest answers.
const SLOW: Duration = Duration::from_secs(3600);

impl Client {
    async fn connect(conn: &Conn) -> R<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        let base = conn.endpoint.url.trim_end_matches('/').to_string();
        let secret =
            crate::tui::find_secret(&http, &base, conn.endpoint.secret_file.as_ref()).await?;
        let mut req = http
            .get(format!("{base}/api/mesh/overview"))
            .timeout(Duration::from_secs(30));
        if let Some(ref s) = secret {
            req = req.header("X-Browser-Cluster-Secret", s);
        }
        let res = match req.send().await {
            Ok(res) => res,
            Err(e) => {
                return fail(
                    EXIT_UNREACHABLE,
                    format!(
                        "no browser-daemon answers at {base} ({}); pass --url, set BROWSER_DAEMON_URL or write it to /etc/browser-daemon/url",
                        e.without_url()
                    ),
                )
            }
        };
        if res.status() == reqwest::StatusCode::UNAUTHORIZED {
            return fail(EXIT_UNAUTHORIZED, UNAUTHORIZED);
        }
        if !res.status().is_success() {
            return fail(EXIT_UNREACHABLE, format!("{base}: HTTP {}", res.status()));
        }
        let ov = res.json().await?;
        Ok(Self {
            http,
            base,
            secret,
            json: conn.json,
            ov,
        })
    }

    fn req(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let mut req = self
            .http
            .request(method, format!("{}{}", self.base, path))
            .timeout(Duration::from_secs(60));
        if let Some(ref s) = self.secret {
            req = req.header("X-Browser-Cluster-Secret", s);
        }
        req
    }

    /// A request that may take as long as the daemon needs: starting or stopping a
    /// browser, or copying and packing a profile.
    fn slow(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.req(method, path).timeout(SLOW)
    }

    /// Send, fail with the API's own message, return the JSON answer (null when empty).
    async fn call(&self, req: reqwest::RequestBuilder) -> R<Value> {
        let res = match req.send().await {
            Ok(res) => res,
            Err(e) => return fail(EXIT_UNREACHABLE, format!("{}: {e}", self.base)),
        };
        let status = res.status();
        let text = res.text().await?;
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return fail(EXIT_UNAUTHORIZED, UNAUTHORIZED);
        }
        if !status.is_success() {
            let msg = value["error"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if text.is_empty() {
                        status.to_string()
                    } else {
                        text
                    }
                });
            let code = if status == reqwest::StatusCode::NOT_FOUND {
                EXIT_NOT_FOUND
            } else {
                1
            };
            return fail(code, msg);
        }
        Ok(value)
    }

    /// API path of `path` on `node`: local, or through the daemon's peer proxy.
    fn api(&self, node: &str, path: &str) -> String {
        if node == self.ov.local_node.name {
            format!("/api{path}")
        } else {
            format!("/api/peers/{}{path}", enc(node))
        }
    }

    /// DevTools HTTP path (`/json/...`) on `node`.
    fn devtools(&self, node: &str, path: &str) -> String {
        if node == self.ov.local_node.name {
            path.to_string()
        } else {
            format!("/api/peers/{}{path}", enc(node))
        }
    }

    fn check_node(&self, node: &str) -> R<()> {
        let known = node == self.ov.local_node.name || self.ov.peers.iter().any(|p| p.name == node);
        if known {
            Ok(())
        } else {
            fail(EXIT_NOT_FOUND, format!("Unknown node '{node}'"))
        }
    }

    /// The node to act on: the one named, else the one asked.
    fn node_or_local(&self, node: Option<&str>) -> R<String> {
        match node {
            Some(n) => {
                self.check_node(n)?;
                Ok(n.to_string())
            }
            None => Ok(self.ov.local_node.name.clone()),
        }
    }

    fn session(&self, key: &str, node: Option<&str>) -> R<&MeshSession> {
        let hits: Vec<&MeshSession> = self
            .ov
            .sessions
            .iter()
            .filter(|s| node.is_none_or(|n| s.node_name == n))
            .collect();
        resolve(
            hits,
            key,
            "session",
            |s| Some(s.session.id.to_string()),
            |s| Some(s.session.name.clone()),
            |s| format!("{} {} on {}", s.session.id, s.session.name, s.node_name),
        )
    }

    fn profile(&self, key: &str, node: Option<&str>) -> R<&MeshProfile> {
        let hits: Vec<&MeshProfile> = self
            .ov
            .profiles
            .iter()
            .filter(|p| node.is_none_or(|n| p.node_name == n))
            .collect();
        resolve(
            hits,
            key,
            "profile",
            |p| p.profile.id.map(|id| id.to_string()),
            |p| Some(p.profile.name.clone()),
            |p| format!("{} on {}", p.profile.name, p.node_name),
        )
    }

    fn recording(&self, key: &str) -> R<&MeshRecording> {
        let hits: Vec<&MeshRecording> = self.ov.recordings.iter().collect();
        resolve(
            hits,
            key,
            "recording",
            |r| Some(r.recording.id.to_string()),
            |_| None,
            |r| format!("{} on {}", r.recording.id, r.node_name),
        )
    }

    fn print_json(&self, v: &Value) {
        println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    }

    /// One result: JSON with `--json` (a line per item when a command has several
    /// targets), the short text otherwise.
    fn say(&self, v: Value, text: impl std::fmt::Display) {
        if self.json {
            println!("{}", serde_json::to_string(&v).unwrap_or_default());
        } else {
            println!("{text}");
        }
    }
}

/// Shortest id prefix that counts as a match.
const MIN_PREFIX: usize = 4;

/// The item `key` names: an exact id wins over an exact name, which wins over an
/// id prefix. Within the deciding tier exactly one item must match, else the
/// error says what was ambiguous.
fn resolve<'a, T>(
    items: Vec<&'a T>,
    key: &str,
    what: &str,
    id: impl Fn(&T) -> Option<String>,
    name: impl Fn(&T) -> Option<String>,
    describe: impl Fn(&T) -> String,
) -> R<&'a T> {
    let matches = |tier: usize, x: &T| match tier {
        0 => id(x).is_some_and(|i| i == key),
        1 => name(x).is_some_and(|n| n == key),
        _ => key.len() >= MIN_PREFIX && id(x).is_some_and(|i| i.starts_with(key)),
    };
    for tier in 0..3 {
        let hits: Vec<&T> = items.iter().copied().filter(|x| matches(tier, x)).collect();
        match hits.as_slice() {
            [] => {}
            [x] => return Ok(x),
            many => {
                return fail(
                    1,
                    format!(
                        "'{key}' matches several {what}s (use --node, or more of the id):\n  {}",
                        many.iter()
                            .map(|x| describe(x))
                            .collect::<Vec<_>>()
                            .join("\n  ")
                    ),
                )
            }
        }
    }
    let hint = if key.len() < MIN_PREFIX {
        format!(" (an id prefix needs at least {MIN_PREFIX} characters)")
    } else {
        String::new()
    };
    fail(EXIT_NOT_FOUND, format!("No {what} '{key}'{hint}"))
}

/// Several targets: the ones that resolved, and how many did not (reported as they come).
struct Tally {
    failed: usize,
    total: usize,
    code: i32,
}

impl Tally {
    fn new(total: usize) -> Self {
        Self {
            failed: 0,
            total,
            code: 1,
        }
    }

    fn fail(&mut self, what: &str, e: &(dyn std::error::Error + 'static)) {
        eprintln!("{what}: {e}");
        if self.failed == 0 {
            self.code = exit_code(e);
        }
        self.failed += 1;
    }

    fn finish(self, verb: &str) -> R<()> {
        if self.failed == 0 {
            Ok(())
        } else {
            fail(
                self.code,
                format!("{} of {} could not be {verb}", self.failed, self.total),
            )
        }
    }
}

// -------------------------------------------------------------------- output

/// Colors for terminal output: only on a terminal, never with NO_COLOR or a
/// dumb terminal.
pub(crate) fn color_enabled() -> bool {
    std::io::stdout().is_terminal()
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var("TERM").map_or(true, |t| t != "dumb")
}

/// A cell's color (ANSI SGR), kubecolor-style: status words by meaning,
/// otherwise the first column bold and the others alternating.
fn cell_color(col: usize, cell: &str) -> &'static str {
    let word = cell
        .trim()
        .split([' ', '('])
        .next()
        .unwrap_or("")
        .to_lowercase();
    match word.as_str() {
        "online" | "running" | "yes" | "true" | "ok" | "active" | "connected" | "ready" => "32",
        "offline" | "unreachable" | "error" | "failed" | "no" | "false" | "stopped" | "dead"
        | "expired" => "31",
        "pending" | "starting" | "paused" | "ephemeral" | "idle" | "recording" | "stale" => "33",
        "-" | "" => "2",
        _ if col == 0 => "1",
        _ if col % 2 == 1 => "36",
        _ => "0",
    }
}

/// A kubectl-style table: upper-case header, columns padded to their widest
/// cell, colored on a terminal.
pub(crate) fn table(head: &[&str], rows: &[Vec<String>]) {
    table_painted(head, rows, |_| None);
}

/// The same, with the last column of a row (by its index) as `last` paints it.
fn table_painted(head: &[&str], rows: &[Vec<String>], last: impl Fn(usize) -> Option<String>) {
    let color = color_enabled();
    let mut width: Vec<usize> = head.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, c) in row.iter().enumerate() {
            width[i] = width[i].max(c.chars().count());
        }
    }
    let line = |cells: Vec<&str>, header: bool, painted: Option<String>| {
        let mut out = String::new();
        for (i, c) in cells.iter().enumerate() {
            let last = i + 1 == cells.len();
            if let Some(painted) = painted.as_ref().filter(|_| last && color) {
                out.push_str(painted);
                continue;
            }
            let padded = if last {
                (*c).to_string()
            } else {
                format!("{:<w$}  ", c, w = width[i])
            };
            if color {
                let sgr = if header { "1" } else { cell_color(i, c) };
                // Color the text, not the padding after it.
                let text_len = padded.trim_end().len();
                out.push_str(&format!(
                    "\x1b[{sgr}m{}\x1b[0m{}",
                    &padded[..text_len],
                    &padded[text_len..]
                ));
            } else {
                out.push_str(&padded);
            }
        }
        println!("{}", out.trim_end());
    };
    line(head.to_vec(), true, None);
    for (i, row) in rows.iter().enumerate() {
        line(row.iter().map(String::as_str).collect(), false, last(i));
    }
}

fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

fn duration(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m{:02}s", secs / 60, secs % 60),
        3600..=86399 => format!("{}h{:02}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d{}h", secs / 86400, secs % 86400 / 3600),
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn ago(epoch: u64) -> String {
    format!("{} ago", duration(now_secs().saturating_sub(epoch)))
}

fn until(epoch: u64, now: u64) -> String {
    match epoch.checked_sub(now) {
        Some(left) if left > 0 => format!("in {}", duration(left)),
        _ => "expired".into(),
    }
}

fn short(id: impl ToString) -> String {
    id.to_string().chars().take(8).collect()
}

fn yes_no(b: bool) -> String {
    if b { "yes" } else { "-" }.to_string()
}

fn confirm(question: &str, yes: bool) -> R<()> {
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        return fail(EXIT_CANCELLED, format!("{question} Pass --yes to confirm."));
    }
    eprint!("{question} [y/N] ");
    std::io::stderr().flush().ok();
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if matches!(answer.trim(), "y" | "Y" | "yes") {
        Ok(())
    } else {
        fail(EXIT_CANCELLED, "Cancelled")
    }
}

/// The agents driving a session, each once: what they say they are doing after
/// their name, and that name (none for integrations and unnamed clients).
fn agent_labels(clients: &[crate::clients::ClientInfo]) -> Vec<(String, Option<&str>)> {
    let mut seen: Vec<(String, Option<&str>)> = Vec::new();
    for c in clients {
        let name = c.agent_name.as_deref().filter(|_| c.integration.is_none());
        let label = match (c.agent_name.as_deref(), c.topic.as_deref()) {
            _ if c.integration.is_some() => c.integration.clone().unwrap_or_default(),
            (Some(a), Some(t)) => format!("{a}: {t}"),
            (None, Some(t)) => t.to_string(),
            (Some(a), None) => a.to_string(),
            (None, None) if c.agent => c.kind.clone(),
            (None, None) => continue,
        };
        if !seen.iter().any(|(known, _)| *known == label) {
            seen.push((label, name));
        }
    }
    seen
}

/// The agents driving a session as text.
pub fn agents(clients: &[crate::clients::ClientInfo]) -> String {
    let labels: Vec<String> = agent_labels(clients).into_iter().map(|(l, _)| l).collect();
    if labels.is_empty() {
        "-".to_string()
    } else {
        labels.join("; ")
    }
}

/// The same with each agent in its color (for the terminal, without glyphs like
/// the other columns), or none when no agent has one.
fn painted_agents(
    clients: &[crate::clients::ClientInfo],
    looks: &crate::looks::Looks,
) -> Option<String> {
    let mut any = false;
    let parts: Vec<String> = agent_labels(clients)
        .into_iter()
        .map(
            |(label, name)| match name.and_then(|n| looks.find(n)).and_then(|look| look.color) {
                Some((r, g, b)) => {
                    any = true;
                    format!("\x1b[38;2;{r};{g};{b}m{label}\x1b[0m")
                }
                None => label,
            },
        )
        .collect();
    any.then(|| parts.join("; "))
}

/// The same for the TUI: each agent's glyph in its color, then its text.
pub fn agent_spans(
    clients: &[crate::clients::ClientInfo],
    looks: &crate::looks::Looks,
    icons: bool,
) -> ratatui::text::Line<'static> {
    use ratatui::{
        style::{Color, Style},
        text::{Line, Span},
    };
    let labels = agent_labels(clients);
    if labels.is_empty() {
        return Line::from("-");
    }
    let mut spans = Vec::new();
    for (i, (label, name)) in labels.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("; "));
        }
        let look = name.and_then(|n| looks.find(n));
        if let Some(look) = look.filter(|look| icons && !look.icon.is_empty()) {
            let style = look
                .color
                .map_or_else(Style::new, |(r, g, b)| Style::new().fg(Color::Rgb(r, g, b)));
            spans.push(Span::styled(look.icon.clone(), style));
            spans.push(Span::raw(" "));
        }
        spans.push(Span::raw(label));
    }
    Line::from(spans)
}

fn ws_url(s: &MeshSession) -> String {
    let engine = if s.session.engine == crate::BrowserEngine::Firefox {
        "firefox"
    } else {
        "chromium"
    };
    format!(
        "{}/{engine}?session_id={}",
        s.node_url.trim_end_matches('/').replacen("http", "ws", 1),
        s.session.id
    )
}

// ------------------------------------------------------------------ sessions

pub async fn session(args: SessionArgs) -> R<()> {
    let c = Client::connect(&args.conn).await?;
    match args.cmd {
        SessionCmd::List { node } => {
            if let Some(ref n) = node {
                c.check_node(n)?;
            }
            let sessions: Vec<&MeshSession> =
                c.ov.sessions
                    .iter()
                    .filter(|s| node.as_deref().is_none_or(|n| s.node_name == n))
                    .collect();
            if c.json {
                c.print_json(&serde_json::to_value(&sessions)?);
                return Ok(());
            }
            let rows: Vec<Vec<String>> = sessions
                .iter()
                .map(|s| {
                    let x = &s.session;
                    let rec = match (x.is_recording, x.recording_paused) {
                        (true, true) => "paused",
                        (true, false) => "yes",
                        _ => "-",
                    };
                    vec![
                        short(x.id),
                        x.name.clone(),
                        s.node_name.clone(),
                        format!("{:?}", x.engine).to_lowercase(),
                        x.profile.clone().unwrap_or_else(|| "-".into()),
                        duration(x.uptime_seconds),
                        x.tabs_count.to_string(),
                        rec.to_string(),
                        x.proxy.clone().unwrap_or_else(|| "-".into()),
                        agents(&x.clients),
                    ]
                })
                .collect();
            table_painted(
                &[
                    "ID", "NAME", "NODE", "ENGINE", "PROFILE", "UP", "TABS", "REC", "PROXY",
                    "AGENT",
                ],
                &rows,
                |i| painted_agents(&sessions[i].session.clients, &c.ov.agent_looks),
            );
        }
        SessionCmd::Show { session, node } => {
            let s = c.session(&session, node.as_deref())?;
            let mut v = serde_json::to_value(s)?;
            v["websocket_url"] = json!(ws_url(s));
            c.print_json(&v);
        }
        SessionCmd::New(a) => {
            let node = c.node_or_local(a.node.as_deref())?;
            let mut body = json!({ "persistent": !a.ephemeral });
            if a.no_default_tabs {
                body["default_tabs"] = json!(false);
            }
            let mut set = |k: &str, v: Value| body[k] = v;
            if let Some(v) = a.name {
                set("name", json!(v))
            }
            if let Some(v) = a.engine {
                set("engine", json!(format!("{v:?}").to_lowercase()))
            }
            if let Some(v) = a.profile {
                set("profile", json!(v))
            }
            if let Some(v) = a.width {
                set("width", json!(v))
            }
            if let Some(v) = a.height {
                set("height", json!(v))
            }
            if a.record {
                set("record", json!(true))
            }
            if a.no_record {
                set("record", json!(false))
            }
            if a.adblock {
                set("adblock", json!(true))
            }
            if a.no_adblock {
                set("adblock", json!(false))
            }
            if a.no_vault {
                set("vault", json!(false))
            }
            if let Some(v) = a.proxy {
                set("proxy", json!(v))
            }
            if let Some(v) = a.color_scheme {
                set("color_scheme", json!(format!("{v:?}").to_lowercase()))
            }
            if let Some(v) = a.idle_timeout {
                set("idle_timeout_minutes", json!(v))
            }
            if let Some(v) = a.max_memory_mb {
                set("max_memory_mb", json!(v))
            }
            if let Some(v) = a.screen {
                set("screen", json!(format!("{v:?}").to_lowercase()))
            }
            let response = if a.ephemeral_node {
                c.call(
                    c.req(Method::POST, "/api/ephemeral/sessions")
                        .timeout(Duration::from_secs(1800))
                        .json(&body),
                )
                .await?
            } else {
                c.call(c.slow(Method::POST, &c.api(&node, "/sessions")).json(&body))
                    .await?
            };
            let created = if a.ephemeral_node {
                &response["session"]
            } else {
                &response
            };
            if c.json {
                c.print_json(&response);
            } else {
                let id = created["id"].as_str().unwrap_or("?");
                let engine = created["engine"].as_str().unwrap_or("chromium");
                let base = if a.ephemeral_node {
                    response["node_url"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string()
                } else if node == c.ov.local_node.name {
                    c.ov.local_node.url.clone()
                } else {
                    c.ov.peers
                        .iter()
                        .find(|p| p.name == node)
                        .map(|p| p.url.clone())
                        .unwrap_or_default()
                };
                // An ephemeral node has a secret of its own: the address carries a
                // token of that node (valid there only), never the cluster secret.
                let token = a
                    .ephemeral_node
                    .then(|| {
                        response["node_secret"]
                            .as_str()
                            .and_then(|s| crate::auth::token_for_secret(s, crate::auth::now()))
                            .map(|(token, _)| token)
                            .or_else(|| response["node_token"].as_str().map(str::to_string))
                    })
                    .flatten();
                let auth = token.map(|t| format!("&auth={t}")).unwrap_or_default();
                let place = if a.ephemeral_node {
                    "an ephemeral node"
                } else {
                    node.as_str()
                };
                println!("{id}");
                eprintln!(
                    "{} on {place}: {}/{engine}?session_id={id}{auth}",
                    created["name"].as_str().unwrap_or(""),
                    base.trim_end_matches('/').replacen("http", "ws", 1)
                );
            }
        }
        SessionCmd::Delete { sessions, node } => {
            let mut tally = Tally::new(sessions.len());
            let mut targets = Vec::new();
            for key in &sessions {
                match c.session(key, node.as_deref()) {
                    Ok(s) => targets.push(s),
                    Err(e) => tally.fail(key, e.as_ref()),
                }
            }
            for s in targets {
                let path = c.api(&s.node_name, &format!("/sessions/{}", s.session.id));
                match c.call(c.slow(Method::DELETE, &path)).await {
                    Ok(_) => c.say(
                        json!({ "stopped": s.session.id, "name": s.session.name, "node": s.node_name }),
                        format!("stopped {} ({})", s.session.name, s.node_name),
                    ),
                    Err(e) => tally.fail(&s.session.name, e.as_ref()),
                }
            }
            tally.finish("stopped")?;
        }
        SessionCmd::StopAll { node, yes } => {
            if let Some(ref n) = node {
                c.check_node(n)?;
            }
            let sessions: Vec<&MeshSession> =
                c.ov.sessions
                    .iter()
                    .filter(|s| node.as_deref().is_none_or(|n| s.node_name == n))
                    .collect();
            if sessions.is_empty() {
                println!("No sessions");
                return Ok(());
            }
            confirm(
                &format!(
                    "Stop {} session{}{}?",
                    sessions.len(),
                    if sessions.len() == 1 { "" } else { "s" },
                    node.as_deref()
                        .map(|n| format!(" on {n}"))
                        .unwrap_or_default()
                ),
                yes,
            )?;
            let client = &c;
            let results = futures_util::future::join_all(sessions.iter().map(|s| {
                let path = c.api(&s.node_name, &format!("/sessions/{}", s.session.id));
                async move { client.call(client.slow(Method::DELETE, &path)).await }
            }))
            .await;
            let mut tally = Tally::new(sessions.len());
            for (s, r) in sessions.iter().zip(&results) {
                if let Err(e) = r {
                    tally.fail(&s.session.name, e.as_ref());
                }
            }
            println!(
                "Stopped {} of {}",
                sessions.len() - tally.failed,
                sessions.len()
            );
            tally.finish("stopped")?;
        }
        SessionCmd::Share {
            session,
            expires,
            control,
            view_only,
            node,
        } => {
            let s = c.session(&session, node.as_deref())?;
            let mode = (control || view_only).then_some(control);
            share(
                &c,
                &s.node_name,
                ShareKind::Session,
                s.session.id,
                expires,
                mode,
            )
            .await?;
        }
        SessionCmd::Note {
            session,
            text,
            node,
        } => {
            let s = c.session(&session, node.as_deref())?;
            note(
                &c,
                &s.node_name,
                "sessions",
                &s.session.id.to_string(),
                text,
            )
            .await?;
        }
        SessionCmd::Unshare { session, node } => {
            let s = c.session(&session, node.as_deref())?;
            unshare(&c, &s.node_name, s.share.as_ref()).await?;
        }
        SessionCmd::Rename {
            session,
            name,
            node,
        } => {
            let s = c.session(&session, node.as_deref())?;
            let path = c.api(&s.node_name, &format!("/sessions/{}/name", s.session.id));
            let v = c
                .call(c.req(Method::POST, &path).json(&json!({ "name": name })))
                .await?;
            done(&c, v, "renamed");
        }
        SessionCmd::Proxy {
            session,
            proxy,
            node,
        } => {
            let s = c.session(&session, node.as_deref())?;
            let path = c.api(&s.node_name, &format!("/sessions/{}/proxy", s.session.id));
            let v = c
                .call(c.req(Method::POST, &path).json(&json!({ "proxy": proxy })))
                .await?;
            done(&c, v, "proxy switched");
        }
        SessionCmd::Vault {
            session,
            enabled,
            node,
        } => {
            let s = c.session(&session, node.as_deref())?;
            let path = c.api(&s.node_name, &format!("/sessions/{}/vault", s.session.id));
            let v = c
                .call(
                    c.req(Method::POST, &path)
                        .json(&json!({ "enabled": enabled })),
                )
                .await?;
            done(&c, v, if enabled { "vault on" } else { "vault off" });
        }
        SessionCmd::IdleTimeout {
            session,
            minutes,
            node,
        } => {
            let s = c.session(&session, node.as_deref())?;
            let path = c.api(
                &s.node_name,
                &format!("/sessions/{}/idle-timeout?minutes={minutes}", s.session.id),
            );
            let v = c.call(c.req(Method::POST, &path)).await?;
            done(&c, v, "idle timeout set");
        }
        SessionCmd::Record {
            session,
            action,
            node,
        } => {
            let s = c.session(&session, node.as_deref())?;
            let verb = match action {
                RecordAction::Start => "record",
                RecordAction::Stop => "stop-record",
                RecordAction::Pause => "pause-record",
                RecordAction::Resume => "resume-record",
            };
            let path = c.api(&s.node_name, &format!("/sessions/{}/{verb}", s.session.id));
            let v = c.call(c.req(Method::POST, &path)).await?;
            done(&c, v, verb);
        }
        SessionCmd::FlightRecorder {
            session,
            action,
            seconds,
            node,
        } => {
            let s = c.session(&session, node.as_deref())?;
            let verb = match action {
                FlightAction::Start => "start",
                FlightAction::Stop => "stop",
                FlightAction::Status => "status",
                FlightAction::Save => "save",
            };
            let mut body = json!({ "action": verb });
            if let (FlightAction::Start, Some(n)) = (action, seconds) {
                body["seconds"] = json!(n);
            }
            let path = c.api(
                &s.node_name,
                &format!("/sessions/{}/flight-recorder", s.session.id),
            );
            let v = c.call(c.req(Method::POST, &path).json(&body)).await?;
            if c.json {
                c.print_json(&v);
            } else if v["active"].as_bool() == Some(true) {
                let saved = v["recording_id"]
                    .as_str()
                    .map(|id| format!(", saved as recording {id}"))
                    .unwrap_or_default();
                println!(
                    "flight recorder on: last {}s, {:.1}s buffered{saved}",
                    v["seconds"],
                    v["buffered_secs"].as_f64().unwrap_or(0.0)
                );
            } else {
                println!("flight recorder off");
            }
        }
        SessionCmd::Tabs { session, node } => {
            let s = c.session(&session, node.as_deref())?;
            let tabs: Vec<_> =
                c.ov.targets
                    .iter()
                    .filter(|t| {
                        t.target.session_id == Some(s.session.id) && t.target.target_type == "page"
                    })
                    .collect();
            if c.json {
                c.print_json(&serde_json::to_value(&tabs)?);
                return Ok(());
            }
            let rows: Vec<Vec<String>> = tabs
                .iter()
                .map(|t| {
                    vec![
                        t.target.id.clone(),
                        yes_no(t.target.audible),
                        t.target
                            .owner
                            .as_ref()
                            .map(|owner| owner.tab_label())
                            .unwrap_or_else(|| "-".into()),
                        t.target.title.clone().unwrap_or_default(),
                        t.target.url.clone(),
                    ]
                })
                .collect();
            table(&["TAB", "SOUND", "OWNER", "TITLE", "URL"], &rows);
        }
        SessionCmd::Open {
            session,
            page,
            node,
        } => {
            let s = c.session(&session, node.as_deref())?;
            let path = format!(
                "{}?url={}&session_id={}",
                c.devtools(&s.node_name, "/json/new"),
                enc(&page),
                s.session.id
            );
            let v = c.call(c.req(Method::PUT, &path)).await?;
            if c.json {
                c.print_json(&v);
            } else {
                println!("{}", v["id"].as_str().unwrap_or("opened"));
            }
        }
        SessionCmd::CloseTab { session, tab, node } => {
            let s = c.session(&session, node.as_deref())?;
            let path = c.devtools(&s.node_name, &format!("/json/close/{}", enc(&tab)));
            c.call(c.req(Method::PUT, &path)).await?;
            c.say(json!({ "closed": tab }), "closed");
        }
        SessionCmd::SaveAsProfile {
            session,
            name,
            node,
        } => {
            let s = c.session(&session, node.as_deref())?;
            let path = c.api(
                &s.node_name,
                &format!("/sessions/{}/save-as-profile", s.session.id),
            );
            let v = c
                .call(
                    c.req(Method::POST, &path)
                        .timeout(SLOW)
                        .json(&json!({ "name": name })),
                )
                .await?;
            if c.json {
                c.print_json(&v);
            } else {
                println!("{}", v["session"]["id"].as_str().unwrap_or("saved"));
                eprintln!("saved as profile {name}");
            }
        }
        SessionCmd::Url {
            session,
            node,
            token,
        } => {
            let mut url = ws_url(c.session(&session, node.as_deref())?);
            if token {
                let answer = c.call(c.req(Method::GET, "/api/auth/token")).await?;
                let Some(t) = answer["token"].as_str() else {
                    return Err("This daemon has no cluster secret: the URL needs no token".into());
                };
                url = format!("{url}&auth={}", enc(t));
            } else if !c.json {
                eprintln!(
                    "From another host, send the X-Browser-Cluster-Secret header with it, or use --token."
                );
            }
            c.say(json!({ "url": url }), &url);
        }
        SessionCmd::Downloads { session, node } => {
            let s = c.session(&session, node.as_deref())?;
            let path = c.api(
                &s.node_name,
                &format!("/sessions/{}/downloads", s.session.id),
            );
            let list = c.call(c.req(Method::GET, &path)).await?;
            if c.json {
                c.print_json(&list);
                return Ok(());
            }
            let rows: Vec<Vec<String>> = list
                .as_array()
                .into_iter()
                .flatten()
                .map(|d| {
                    let size = d["received_bytes"].as_u64().unwrap_or(0);
                    vec![
                        short_id(d["id"].as_str().unwrap_or_default()),
                        d["state"].as_str().unwrap_or_default().replace('_', " "),
                        bytes(size),
                        d["name"].as_str().unwrap_or_default().to_string(),
                        d["url"].as_str().unwrap_or_default().to_string(),
                    ]
                })
                .collect();
            if rows.is_empty() {
                println!("No downloads");
            } else {
                table(&["ID", "STATE", "SIZE", "NAME", "URL"], &rows);
            }
        }
        SessionCmd::Download {
            session,
            download,
            output,
            force,
            node,
        } => {
            let s = c.session(&session, node.as_deref())?;
            let base = c.api(
                &s.node_name,
                &format!("/sessions/{}/downloads", s.session.id),
            );
            let list = c.call(c.req(Method::GET, &base)).await?;
            let d = pick_download(list.as_array().map_or(&[][..], Vec::as_slice), &download)?;
            let id = d["id"].as_str().unwrap_or_default();
            let file = output.unwrap_or_else(|| {
                PathBuf::from(safe_filename(d["name"].as_str().unwrap_or("download")))
            });
            export_to(&c, &format!("{base}/{}", enc(id)), &file, force).await?;
        }
    }
    Ok(())
}

/// The first characters of a download id, as tables show them.
fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

/// A download by its id, its name (the newest of that name: the list comes newest
/// first), or the start of its id (4 characters or more).
fn pick_download<'a>(list: &'a [Value], key: &str) -> R<&'a Value> {
    let id = |d: &Value| d["id"].as_str().unwrap_or_default().to_string();
    if let Some(d) = list.iter().find(|d| id(d) == key) {
        return Ok(d);
    }
    if let Some(d) = list.iter().find(|d| d["name"].as_str() == Some(key)) {
        return Ok(d);
    }
    let hits: Vec<_> = list
        .iter()
        .filter(|d| key.len() >= 4 && id(d).starts_with(key))
        .collect();
    match hits.as_slice() {
        [one] => return Ok(one),
        [] => {}
        _ => {
            return fail(
                1,
                format!("'{key}' fits several downloads; use more of the id"),
            )
        }
    }
    fail(
        EXIT_NOT_FOUND,
        format!("No download '{key}' (an id prefix needs at least 4 characters)"),
    )
}

/// Print the answer as JSON, or a short confirmation.
fn done(c: &Client, v: Value, what: &str) {
    if c.json {
        c.print_json(&v);
    } else {
        println!("{what}");
    }
}

// -------------------------------------------------------------------- labels

pub async fn label(args: LabelArgs) -> R<()> {
    let c = Client::connect(&args.conn).await?;
    let local = c.ov.local_node.name.clone();
    match args.cmd {
        LabelCmd::Show { name } => {
            let carriers = |labels: &[String]| labels.contains(&name);
            let mut nodes: Vec<&str> = Vec::new();
            if carriers(&c.ov.local_node.labels) {
                nodes.push(&c.ov.local_node.name);
            }
            nodes.extend(
                c.ov.peers
                    .iter()
                    .filter(|p| carriers(&p.labels))
                    .map(|p| p.name.as_str()),
            );
            let profiles: Vec<&str> =
                c.ov.profiles
                    .iter()
                    .filter(|p| carriers(&p.profile.labels))
                    .map(|p| p.profile.name.as_str())
                    .collect();
            let sessions: Vec<String> =
                c.ov.sessions
                    .iter()
                    .filter(|s| carriers(&s.labels))
                    .map(|s| s.session.id.to_string())
                    .collect();
            let recordings: Vec<String> =
                c.ov.recordings
                    .iter()
                    .filter(|r| carriers(&r.labels))
                    .map(|r| r.recording.id.to_string())
                    .collect();
            let def = c.ov.labels.defs.get(&name);
            if def.is_none()
                && nodes.is_empty()
                && profiles.is_empty()
                && sessions.is_empty()
                && recordings.is_empty()
            {
                return fail(EXIT_NOT_FOUND, format!("no label {name}"));
            }
            c.print_json(&json!({
                "label": name,
                "icon": def.and_then(|d| d.icon.as_ref()),
                "color": def.and_then(|d| d.color.as_ref()),
                "nodes": nodes, "profiles": profiles, "sessions": sessions, "recordings": recordings,
            }));
        }
        LabelCmd::List => {
            // Every label with its users: the registry's, plus what carries one.
            let mut rows: std::collections::BTreeMap<String, [usize; 4]> = Default::default();
            for name in c.ov.labels.defs.keys() {
                rows.entry(name.clone()).or_default();
            }
            let nodes = std::iter::once(&c.ov.local_node.labels)
                .chain(c.ov.peers.iter().map(|p| &p.labels));
            for labels in nodes {
                for l in labels {
                    rows.entry(l.clone()).or_default()[0] += 1;
                }
            }
            for p in &c.ov.profiles {
                for l in &p.profile.labels {
                    rows.entry(l.clone()).or_default()[1] += 1;
                }
            }
            for s in &c.ov.sessions {
                for l in &s.labels {
                    rows.entry(l.clone()).or_default()[2] += 1;
                }
            }
            for r in &c.ov.recordings {
                for l in &r.labels {
                    rows.entry(l.clone()).or_default()[3] += 1;
                }
            }
            if c.json {
                let list: Vec<Value> = rows
                    .iter()
                    .map(|(name, n)| {
                        json!({
                            "label": name,
                            "icon": c.ov.labels.defs.get(name).and_then(|d| d.icon.as_ref()),
                            "color": c.ov.labels.defs.get(name).and_then(|d| d.color.as_ref()),
                            "nodes": n[0], "profiles": n[1], "sessions": n[2], "recordings": n[3],
                        })
                    })
                    .collect();
                c.print_json(&json!(list));
                return Ok(());
            }
            let table_rows: Vec<Vec<String>> = rows
                .iter()
                .map(|(name, n)| {
                    let icon = match c.ov.labels.defs.get(name).and_then(|d| d.icon.as_ref()) {
                        Some(crate::labels::IconDigest::Mdi { name }) => format!("mdi:{name}"),
                        Some(crate::labels::IconDigest::SimpleIcons { name }) => {
                            format!("simple-icons:{name}")
                        }
                        Some(crate::labels::IconDigest::Image { mime }) => mime.clone(),
                        None => "-".into(),
                    };
                    vec![
                        name.clone(),
                        icon,
                        c.ov.labels
                            .defs
                            .get(name)
                            .and_then(|d| d.color.clone())
                            .unwrap_or_else(|| "-".into()),
                        n[0].to_string(),
                        n[1].to_string(),
                        n[2].to_string(),
                        n[3].to_string(),
                    ]
                })
                .collect();
            table(
                &[
                    "LABEL",
                    "ICON",
                    "COLOR",
                    "NODES",
                    "PROFILES",
                    "SESSIONS",
                    "RECORDINGS",
                ],
                &table_rows,
            );
        }
        LabelCmd::Set {
            name,
            icon,
            icon_file,
            clear_icon,
            color,
            clear_color,
            rename,
        } => {
            let mut body = json!({});
            if let Some(color) = color {
                body["color"] = json!(color);
            }
            if clear_color {
                body["color"] = Value::Null;
            }
            if let Some(icon) = icon {
                let parsed = if let Some(n) = icon.strip_prefix("mdi:") {
                    Some(("mdi", n))
                } else {
                    ["simple-icons:", "si:"]
                        .iter()
                        .find_map(|p| icon.strip_prefix(p))
                        .map(|n| ("simple-icons", n))
                };
                let Some((kind, name)) = parsed else {
                    return fail(EXIT_USAGE, "An icon is written mdi:NAME (pictogrammers.com/library/mdi) or simple-icons:NAME (simpleicons.org); or use --icon-file");
                };
                body["icon"] = json!({ "kind": kind, "name": name });
            }
            if let Some(file) = icon_file {
                use base64::Engine as _;
                let mime = match std::path::Path::new(&file)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                {
                    Some("png") => "image/png",
                    Some("svg") => "image/svg+xml",
                    Some("webp") => "image/webp",
                    Some("jpg" | "jpeg") => "image/jpeg",
                    Some("gif") => "image/gif",
                    _ => {
                        return fail(
                            EXIT_USAGE,
                            "The picture must be a png, svg, webp, jpeg or gif file",
                        )
                    }
                };
                let data = base64::engine::general_purpose::STANDARD.encode(std::fs::read(&file)?);
                body["icon"] = json!({ "kind": "image", "mime": mime, "data": data });
            }
            if clear_icon {
                body["icon"] = Value::Null;
            }
            if let Some(to) = rename {
                body["rename_to"] = json!(to);
            }
            if body.as_object().is_some_and(|o| o.is_empty()) {
                return fail(
                    EXIT_USAGE,
                    "Nothing to change: give --icon, --icon-file, --clear-icon, --color, --clear-color or --rename",
                );
            }
            let path = c.api(&local, &format!("/labels/{}", enc(&name)));
            let v = c.call(c.req(Method::PUT, &path).json(&body)).await?;
            done(&c, v, "updated");
        }
        LabelCmd::Delete { name, yes } => {
            confirm(
                &format!("Delete the label {name}? It comes off every node, profile, session and recording."),
                yes,
            )?;
            let path = c.api(&local, &format!("/labels/{}", enc(&name)));
            let v = c.call(c.req(Method::DELETE, &path)).await?;
            done(&c, v, "deleted");
        }
        LabelCmd::Add {
            kind,
            target,
            labels,
        } => label_item(&c, kind, &target, json!({ "add": labels })).await?,
        LabelCmd::Remove {
            kind,
            target,
            labels,
        } => label_item(&c, kind, &target, json!({ "remove": labels })).await?,
    }
    Ok(())
}

/// Change the labels of one item, on the node that has it.
async fn label_item(c: &Client, kind: LabelKind, target: &str, body: Value) -> R<()> {
    let (node, key, kind) = match kind {
        LabelKind::Node => {
            c.check_node(target)?;
            (target.to_string(), target.to_string(), "node")
        }
        LabelKind::Profile => {
            let p = c.profile(target, None)?;
            (p.node_name.clone(), p.profile.name.clone(), "profile")
        }
        LabelKind::Session => {
            let s = c.session(target, None)?;
            (s.node_name.clone(), s.session.id.to_string(), "session")
        }
        LabelKind::Recording => {
            let r = c.recording(target)?;
            (r.node_name.clone(), r.recording.id.to_string(), "recording")
        }
    };
    let path = c.api(&node, &format!("/item-labels/{kind}/{}", enc(&key)));
    let v = c.call(c.req(Method::PUT, &path).json(&body)).await?;
    if c.json {
        c.print_json(&v);
    } else {
        let labels: Vec<&str> = v
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        println!(
            "{kind} {key}: {}",
            if labels.is_empty() {
                "no labels".to_string()
            } else {
                labels.join(", ")
            }
        );
    }
    Ok(())
}

// ------------------------------------------------------------------ profiles

pub async fn profile(args: ProfileArgs) -> R<()> {
    let c = Client::connect(&args.conn).await?;
    match args.cmd {
        ProfileCmd::List { node, labels } => {
            if let Some(ref n) = node {
                c.check_node(n)?;
            }
            let wanted = match crate::profiles::normalize_labels(&labels) {
                Ok(v) => v,
                Err(e) => return fail(EXIT_USAGE, &e),
            };
            let profiles: Vec<&MeshProfile> =
                c.ov.profiles
                    .iter()
                    .filter(|p| node.as_deref().is_none_or(|n| p.node_name == n))
                    .filter(|p| wanted.iter().all(|l| p.profile.labels.contains(l)))
                    .collect();
            if c.json {
                c.print_json(&serde_json::to_value(&profiles)?);
                return Ok(());
            }
            let rows: Vec<Vec<String>> = profiles
                .iter()
                .map(|p| {
                    let x = &p.profile;
                    vec![
                        x.name.clone(),
                        p.node_name.clone(),
                        format!("{:?}", x.engine).to_lowercase(),
                        bytes(x.size_bytes),
                        yes_no(x.is_active),
                        x.proxy.clone().unwrap_or_else(|| "-".into()),
                        format!("{:?}", x.color_scheme).to_lowercase(),
                        if x.labels.is_empty() {
                            "-".to_string()
                        } else {
                            x.labels.join(",")
                        },
                        if x.tabs.is_empty() {
                            "-".to_string()
                        } else {
                            x.tabs.join(" ")
                        },
                    ]
                })
                .collect();
            table(
                &[
                    "NAME", "NODE", "ENGINE", "SIZE", "ACTIVE", "PROXY", "SCHEME", "LABELS", "TABS",
                ],
                &rows,
            );
        }
        ProfileCmd::Note {
            profile,
            text,
            node,
        } => {
            let p = c.profile(&profile, node.as_deref())?;
            let key = p
                .profile
                .id
                .map_or_else(|| p.profile.name.clone(), |id| id.to_string());
            note(&c, &p.node_name, "profiles", &key, text).await?;
        }
        ProfileCmd::Show { profile, node } => {
            let p = c.profile(&profile, node.as_deref())?;
            let path = c.api(&p.node_name, &format!("/profiles/{}", enc(&p.profile.name)));
            c.print_json(&c.call(c.req(Method::GET, &path)).await?);
        }
        ProfileCmd::New {
            name,
            node,
            engine,
            clone_from,
            proxy,
            color_scheme,
            tabs,
            record,
            record_audio,
            labels,
        } => {
            let node = c.node_or_local(node.as_deref())?;
            let mut body = json!({ "name": name });
            if let Some(v) = engine {
                body["engine"] = json!(format!("{v:?}").to_lowercase())
            }
            if let Some(v) = clone_from {
                body["clone_from"] = json!(v)
            }
            if let Some(v) = proxy {
                body["proxy"] = json!(v)
            }
            if let Some(v) = color_scheme {
                body["color_scheme"] = json!(format!("{v:?}").to_lowercase())
            }
            if !tabs.is_empty() {
                body["tabs"] = json!(tabs)
            }
            if let Some(v) = record {
                body["record"] = v.json()
            }
            if let Some(v) = record_audio {
                body["record_audio"] = v.json()
            }
            if !labels.is_empty() {
                body["labels"] = json!(labels)
            }
            let v = c
                .call(c.slow(Method::POST, &c.api(&node, "/profiles")).json(&body))
                .await?;
            done(&c, v, &format!("created {name} on {node}"));
        }
        ProfileCmd::Set {
            profile,
            node,
            name,
            proxy,
            pool,
            color_scheme,
            tabs,
            clear_tabs,
            record,
            record_audio,
            icon,
            clear_icon,
            labels,
            add_labels,
            remove_labels,
            clear_labels,
        } => {
            let p = c.profile(&profile, node.as_deref())?;
            let icon_given = icon.is_some() || clear_icon;
            let icon_path = c.api(
                &p.node_name,
                &format!("/profiles/{}/icon", enc(&p.profile.name)),
            );
            if let Some(file) = icon {
                let mime = match std::path::Path::new(&file)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                {
                    Some("png") => "image/png",
                    Some("svg") => "image/svg+xml",
                    Some("webp") => "image/webp",
                    Some("jpg" | "jpeg") => "image/jpeg",
                    Some("gif") => "image/gif",
                    _ => {
                        return fail(
                            EXIT_USAGE,
                            "The picture must be a png, svg, webp, jpeg or gif file",
                        )
                    }
                };
                let bytes = std::fs::read(&file)?;
                let req = c
                    .req(Method::PUT, &icon_path)
                    .header("Content-Type", mime)
                    .body(bytes);
                let v = c.call(req).await?;
                done(&c, v, "picture set");
            }
            if clear_icon {
                let v = c.call(c.req(Method::DELETE, &icon_path)).await?;
                done(&c, v, "picture removed");
            }
            let mut body = json!({});
            if let Some(v) = name {
                body["name"] = json!(v)
            }
            if let Some(v) = proxy {
                body["proxy"] = json!(v)
            }
            if let Some(v) = pool {
                body["pool"] = json!(v)
            }
            if let Some(v) = color_scheme {
                body["color_scheme"] = json!(format!("{v:?}").to_lowercase())
            }
            if clear_tabs {
                body["tabs"] = json!([])
            } else if !tabs.is_empty() {
                body["tabs"] = json!(tabs)
            }
            if let Some(v) = record {
                body["record"] = v.json()
            }
            if let Some(v) = record_audio {
                body["record_audio"] = v.json()
            }
            if clear_labels {
                body["labels"] = json!([])
            } else if !labels.is_empty() {
                body["labels"] = json!(labels)
            }
            if !add_labels.is_empty() {
                body["add_labels"] = json!(add_labels)
            }
            if !remove_labels.is_empty() {
                body["remove_labels"] = json!(remove_labels)
            }
            if icon_given && body.as_object().is_some_and(|o| o.is_empty()) {
                return Ok(());
            }
            let path = c.api(&p.node_name, &format!("/profiles/{}", enc(&p.profile.name)));
            let v = c.call(c.req(Method::PATCH, &path).json(&body)).await?;
            done(&c, v, "updated");
        }
        ProfileCmd::Clone {
            profile,
            new_name,
            node,
        } => {
            let p = c.profile(&profile, node.as_deref())?;
            let path = c.api(
                &p.node_name,
                &format!("/profiles/{}/clone", enc(&p.profile.name)),
            );
            let v = c
                .call(
                    c.slow(Method::POST, &path)
                        .json(&json!({ "target_name": new_name })),
                )
                .await?;
            done(&c, v, "cloned");
        }
        ProfileCmd::Delete {
            profile,
            node,
            force,
            yes,
        } => {
            let p = c.profile(&profile, node.as_deref())?;
            confirm(
                &format!(
                    "Delete profile {} on {}? Cookies and logins are wiped.",
                    p.profile.name, p.node_name
                ),
                yes,
            )?;
            let path = c.api(
                &p.node_name,
                &format!("/profiles/{}?force={force}", enc(&p.profile.name)),
            );
            let v = c.call(c.slow(Method::DELETE, &path)).await?;
            done(&c, v, "deleted");
        }
        ProfileCmd::Clear {
            profile,
            node,
            force,
            no_backup,
            yes,
        } => {
            let p = c.profile(&profile, node.as_deref())?;
            confirm(
                &format!(
                    "Wipe the data of profile {} on {}?",
                    p.profile.name, p.node_name
                ),
                yes,
            )?;
            let path = c.api(
                &p.node_name,
                &format!(
                    "/profiles/{}/clear?force={force}&backup={}",
                    enc(&p.profile.name),
                    !no_backup
                ),
            );
            let v = c.call(c.slow(Method::POST, &path)).await?;
            done(&c, v, "cleared");
        }
        ProfileCmd::Backup(cmd) => backup(&c, cmd).await?,
        ProfileCmd::Export {
            profile,
            node,
            output,
            force,
        } => {
            let p = c.profile(&profile, node.as_deref())?;
            let path = c.api(
                &p.node_name,
                &format!("/profiles/{}/export", enc(&p.profile.name)),
            );
            let file = output.unwrap_or_else(|| {
                PathBuf::from(format!("{}.tar.gz", safe_filename(&p.profile.name)))
            });
            export_to(&c, &path, &file, force).await?;
        }
        ProfileCmd::Import {
            name,
            file,
            node,
            overwrite,
            yes,
        } => {
            let node = c.node_or_local(node.as_deref())?;
            if overwrite {
                confirm(
                    &format!(
                        "Replace any profile named {name} on {node} with {}?",
                        file.display()
                    ),
                    yes,
                )?;
            }
            let data = std::fs::read(&file)?;
            let path = c.api(
                &node,
                &format!("/profiles/{}/import?overwrite={overwrite}", enc(&name)),
            );
            let v = c
                .call(c.req(Method::POST, &path).timeout(SLOW).body(data))
                .await?;
            done(&c, v, &format!("imported {name} on {node}"));
        }
        ProfileCmd::Transfer {
            profile,
            to,
            node,
            name,
            move_,
            overwrite,
            yes,
        } => {
            c.check_node(&to)?;
            let p = c.profile(&profile, node.as_deref())?;
            if move_ || overwrite {
                let target = name.as_deref().unwrap_or(&p.profile.name);
                let mut what = Vec::new();
                if move_ {
                    what.push(format!(
                        "delete {} on {} once copied",
                        p.profile.name, p.node_name
                    ));
                }
                if overwrite {
                    what.push(format!("replace any profile named {target} on {to}"));
                }
                confirm(&format!("This will {}. Continue?", what.join(" and ")), yes)?;
            }
            let mut body =
                json!({ "target_node": to, "delete_source": move_, "overwrite": overwrite });
            if let Some(n) = name {
                body["target_name"] = json!(n);
            }
            let path = c.api(
                &p.node_name,
                &format!("/profiles/{}/transfer", enc(&p.profile.name)),
            );
            let v = c
                .call(c.req(Method::POST, &path).timeout(SLOW).json(&body))
                .await?;
            done(&c, v, "transferred");
        }
    }
    Ok(())
}

async fn backup(c: &Client, cmd: BackupCmd) -> R<()> {
    match cmd {
        BackupCmd::Show {
            profile,
            backup,
            node,
        } => {
            let p = c.profile(&profile, node.as_deref())?;
            let path = c.api(
                &p.node_name,
                &format!("/profiles/{}/backups", enc(&p.profile.name)),
            );
            let v = c.call(c.req(Method::GET, &path)).await?;
            let hits: Vec<&Value> = v
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| b["id"].as_str().is_some_and(|id| id.starts_with(&backup)))
                .collect();
            match hits.as_slice() {
                [one] => c.print_json(one),
                [] => return fail(EXIT_NOT_FOUND, format!("no backup {backup} of {profile}")),
                _ => {
                    return fail(
                        EXIT_USAGE,
                        format!("{backup} matches several backups of {profile}"),
                    )
                }
            }
        }
        BackupCmd::List { profile, node } => {
            let p = c.profile(&profile, node.as_deref())?;
            let path = c.api(
                &p.node_name,
                &format!("/profiles/{}/backups", enc(&p.profile.name)),
            );
            let v = c.call(c.req(Method::GET, &path)).await?;
            if c.json {
                c.print_json(&v);
                return Ok(());
            }
            let rows: Vec<Vec<String>> = v
                .as_array()
                .into_iter()
                .flatten()
                .map(|b| {
                    vec![
                        b["id"].as_str().unwrap_or("").to_string(),
                        ago(b["created_at_secs"].as_u64().unwrap_or(0)),
                        bytes(b["size_bytes"].as_u64().unwrap_or(0)),
                        if b["automatic"].as_bool().unwrap_or(false) {
                            "auto"
                        } else {
                            "manual"
                        }
                        .to_string(),
                        b["label"].as_str().unwrap_or("").to_string(),
                    ]
                })
                .collect();
            table(&["ID", "CREATED", "SIZE", "KIND", "LABEL"], &rows);
        }
        BackupCmd::Create {
            profile,
            label,
            node,
        } => {
            let p = c.profile(&profile, node.as_deref())?;
            let path = c.api(
                &p.node_name,
                &format!("/profiles/{}/backups", enc(&p.profile.name)),
            );
            let v = c
                .call(c.slow(Method::POST, &path).json(&json!({ "label": label })))
                .await?;
            if c.json {
                c.print_json(&v);
            } else {
                println!("{}", v["id"].as_str().unwrap_or("created"));
            }
        }
        BackupCmd::Restore {
            profile,
            backup,
            node,
            yes,
        } => {
            let p = c.profile(&profile, node.as_deref())?;
            confirm(
                &format!(
                    "Replace the data of {} on {} with backup {backup}?",
                    p.profile.name, p.node_name
                ),
                yes,
            )?;
            let path = c.api(
                &p.node_name,
                &format!(
                    "/profiles/{}/backups/{}/restore",
                    enc(&p.profile.name),
                    enc(&backup)
                ),
            );
            let v = c.call(c.req(Method::POST, &path).timeout(SLOW)).await?;
            done(c, v, "restored");
        }
        BackupCmd::Delete {
            profile,
            backup,
            node,
            yes,
        } => {
            let p = c.profile(&profile, node.as_deref())?;
            confirm(
                &format!(
                    "Delete backup {backup} of {} on {}?",
                    p.profile.name, p.node_name
                ),
                yes,
            )?;
            let path = c.api(
                &p.node_name,
                &format!(
                    "/profiles/{}/backups/{}",
                    enc(&p.profile.name),
                    enc(&backup)
                ),
            );
            let v = c.call(c.req(Method::DELETE, &path)).await?;
            done(c, v, "deleted");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- recordings

pub async fn recording(args: RecordingArgs) -> R<()> {
    let c = Client::connect(&args.conn).await?;
    match args.cmd {
        RecordingCmd::List { node } => {
            if let Some(ref n) = node {
                c.check_node(n)?;
            }
            let recs: Vec<&MeshRecording> =
                c.ov.recordings
                    .iter()
                    .filter(|r| node.as_deref().is_none_or(|n| r.node_name == n))
                    .collect();
            if c.json {
                c.print_json(&serde_json::to_value(&recs)?);
                return Ok(());
            }
            let rows: Vec<Vec<String>> = recs
                .iter()
                .map(|r| {
                    let x = &r.recording;
                    vec![
                        short(x.id),
                        r.node_name.clone(),
                        ago(x.started_at_secs),
                        duration(x.duration_seconds),
                        x.frame_count.to_string(),
                        bytes(x.size_bytes),
                        x.status.clone(),
                        if x.keep { "★" } else { "" }.to_string(),
                        x.title
                            .clone()
                            .or_else(|| x.final_url.clone())
                            .unwrap_or_default(),
                    ]
                })
                .collect();
            table(
                &[
                    "ID", "NODE", "STARTED", "LENGTH", "FRAMES", "SIZE", "STATUS", "FAV", "TITLE",
                ],
                &rows,
            );
        }
        RecordingCmd::Show { recording } => {
            c.print_json(&serde_json::to_value(c.recording(&recording)?)?);
        }
        RecordingCmd::Share { recording, expires } => {
            let r = c.recording(&recording)?;
            share(
                &c,
                &r.node_name,
                ShareKind::Recording,
                r.recording.id,
                expires,
                None,
            )
            .await?;
        }
        RecordingCmd::Note { recording, text } => {
            let r = c.recording(&recording)?;
            note(
                &c,
                &r.node_name,
                "recordings",
                &r.recording.id.to_string(),
                text,
            )
            .await?;
        }
        RecordingCmd::Unshare { recording } => {
            let r = c.recording(&recording)?;
            unshare(&c, &r.node_name, r.share.as_ref()).await?;
        }
        RecordingCmd::Keep { recordings } => keep_recordings(&c, &recordings, true).await?,
        RecordingCmd::Unkeep { recordings } => keep_recordings(&c, &recordings, false).await?,
        RecordingCmd::Delete { recordings, yes } => {
            let mut tally = Tally::new(recordings.len());
            let mut targets = Vec::new();
            for key in &recordings {
                match c.recording(key) {
                    Ok(r) => targets.push(r),
                    Err(e) => tally.fail(key, e.as_ref()),
                }
            }
            if targets.is_empty() {
                return tally.finish("deleted");
            }
            let kept = targets.iter().filter(|r| r.recording.keep).count();
            confirm(
                &format!(
                    "Delete {} recording{}{}?",
                    targets.len(),
                    if targets.len() == 1 { "" } else { "s" },
                    if kept > 0 {
                        format!(" ({kept} of them favorites)")
                    } else {
                        String::new()
                    }
                ),
                yes,
            )?;
            for r in targets {
                let path = c.api(&r.node_name, &format!("/recordings/{}", r.recording.id));
                match c.call(c.req(Method::DELETE, &path)).await {
                    Ok(_) => c.say(
                        json!({ "deleted": r.recording.id, "node": r.node_name }),
                        format!("deleted {}", short(r.recording.id)),
                    ),
                    Err(e) => tally.fail(&short(r.recording.id), e.as_ref()),
                }
            }
            tally.finish("deleted")?;
        }
        RecordingCmd::Merge {
            recordings,
            delete,
            yes,
        } => {
            let mut targets = Vec::new();
            for key in &recordings {
                targets.push(c.recording(key)?);
            }
            let node = targets[0].node_name.clone();
            if targets.iter().any(|r| r.node_name != node) {
                return Err(
                    "Merging works within one node: pick recordings of the same node".into(),
                );
            }
            if delete {
                let kept = targets.iter().filter(|r| r.recording.keep).count();
                confirm(
                    &format!(
                        "Merge {} recordings and delete them{}?",
                        targets.len(),
                        if kept > 0 {
                            format!(" ({kept} of them favorites)")
                        } else {
                            String::new()
                        }
                    ),
                    yes,
                )?;
            }
            let ids: Vec<_> = targets.iter().map(|r| r.recording.id).collect();
            let body = json!({ "ids": ids, "delete": delete });
            let path = c.api(&node, "/recordings/merge");
            let v = c
                .call(
                    c.req(Method::POST, &path)
                        .timeout(Duration::from_secs(1800))
                        .json(&body),
                )
                .await?;
            let text = format!(
                "merged into {}",
                v["id"]
                    .as_str()
                    .map_or_else(String::new, |id| id.chars().take(8).collect())
            );
            c.say(v, text);
        }
        RecordingCmd::Export {
            recording,
            output,
            webm,
            concise,
            force,
        } => {
            let r = c.recording(&recording)?;
            let what = if webm || concise {
                if concise {
                    "export.webm?mode=concise"
                } else {
                    "export.webm"
                }
            } else {
                "frames"
            };
            let path = c.api(
                &r.node_name,
                &format!("/recordings/{}/{what}", r.recording.id),
            );
            let ext = if webm || concise { "webm" } else { "jsonl" };
            let default_name = if (webm || concise) && concise {
                format!("{}-concise.webm", r.recording.id)
            } else {
                format!("{}.{ext}", r.recording.id)
            };
            let file = output.unwrap_or_else(|| PathBuf::from(default_name));
            export_to(&c, &path, &file, force).await?;
        }
        RecordingCmd::Vacuum { node } => {
            let node = c.node_or_local(node.as_deref())?;
            let v = c
                .call(c.slow(Method::POST, &c.api(&node, "/recordings/vacuum")))
                .await?;
            c.print_json(&v);
        }
    }
    Ok(())
}

/// File name made of the characters that are safe everywhere.
pub fn safe_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches('.');
    if cleaned.is_empty() {
        "export".to_string()
    } else {
        cleaned.chars().take(100).collect()
    }
}

/// What the API said was wrong with a failed download.
pub async fn download_error(res: reqwest::Response) -> String {
    let status = res.status();
    let why = res
        .json::<Value>()
        .await
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_string));
    format!(
        "export failed: {}",
        why.unwrap_or_else(|| format!("HTTP {status}"))
    )
}

/// Stream a successful download to `file` through a temporary file next to it,
/// which replaces `file` only once complete. An existing file is kept unless `force`.
pub async fn save_stream(res: reqwest::Response, file: &std::path::Path, force: bool) -> R<u64> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    if !force && file.exists() {
        return fail(
            1,
            format!("{} exists (use --force to replace it)", file.display()),
        );
    }
    let dir = match file.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => std::path::Path::new("."),
    };
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    let mut out = tokio::fs::File::from_std(tmp.as_file().try_clone()?);
    let mut stream = res.bytes_stream();
    let mut size = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        size += chunk.len() as u64;
        out.write_all(&chunk).await?;
    }
    out.flush().await?;
    drop(out);
    if force {
        tmp.persist(file).map_err(|e| e.error)?;
    } else {
        tmp.persist_noclobber(file).map_err(|e| e.error)?;
    }
    Ok(size)
}

async fn export_to(c: &Client, path: &str, file: &std::path::Path, force: bool) -> R<()> {
    let res = c
        .req(Method::GET, path)
        .timeout(SLOW)
        .send()
        .await
        .map_err(|e| format!("{}: {e}", c.base))?;
    if !res.status().is_success() {
        return fail(1, download_error(res).await);
    }
    let size = save_stream(res, file, force).await?;
    c.say(
        json!({ "file": file, "bytes": size }),
        format!("{} ({})", file.display(), bytes(size)),
    );
    Ok(())
}

/// `30m`, `12h`, `7d`, `2w` (or plain seconds) as seconds; `never` is 0.
fn parse_expiry(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("never") {
        return Ok(0);
    }
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n
        .parse()
        .map_err(|_| format!("'{s}' is not a duration like 30m, 12h or 7d"))?;
    let mult = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 7 * 86_400,
        _ => return Err(format!("unknown unit in '{s}' (s, m, h, d or w)")),
    };
    match n.checked_mul(mult) {
        Some(0) | None => Err(format!("'{s}' is not a usable duration")),
        Some(secs) => Ok(secs),
    }
}

/// Share a recording or session publicly; prints the link.
async fn share(
    c: &Client,
    node: &str,
    kind: ShareKind,
    id: Uuid,
    expires: u64,
    control: Option<bool>,
) -> R<()> {
    let path = c.api(node, "/shares");
    let v = c
        .call(c.req(Method::POST, &path).json(&json!({
            "kind": kind,
            "id": id,
            "expires_in_secs": (expires > 0).then_some(expires),
            "control": control,
        })))
        .await?;
    let url = v
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    c.say(v, url);
    Ok(())
}

/// Add a note to a session, profile or recording, or list its notes.
async fn note(c: &Client, node: &str, kind: &str, key: &str, text: Option<String>) -> R<()> {
    let path = c.api(node, &format!("/notes/{kind}/{}", enc(key)));
    let Some(mut text) = text else {
        let v = c.call(c.req(Method::GET, &path)).await?;
        if c.json {
            c.print_json(&v);
            return Ok(());
        }
        let notes = v.as_array().cloned().unwrap_or_default();
        if notes.is_empty() {
            println!("no notes");
        }
        for n in notes {
            println!(
                "{}  {}\n{}\n",
                short(n["id"].as_str().unwrap_or_default()),
                ago(n["created_at"].as_u64().unwrap_or_default()),
                n["text"].as_str().unwrap_or_default()
            );
        }
        return Ok(());
    };
    if text == "-" {
        text = std::io::read_to_string(std::io::stdin())?;
    }
    let v = c
        .call(c.req(Method::POST, &path).json(&json!({ "text": text })))
        .await?;
    done(c, v, "noted");
    Ok(())
}

/// Remove a public link.
async fn unshare(c: &Client, node: &str, share: Option<&ShareView>) -> R<()> {
    let Some(share) = share else {
        return fail(3, "It is not shared");
    };
    let path = c.api(node, &format!("/shares/{}", share.share.id));
    let v = c.call(c.req(Method::DELETE, &path)).await?;
    done(c, v, "unshared");
    Ok(())
}

/// Mark recordings to be kept, or not.
async fn keep_recordings(c: &Client, recordings: &[String], keep: bool) -> R<()> {
    let mut tally = Tally::new(recordings.len());
    for key in recordings {
        let r = match c.recording(key) {
            Ok(r) => r,
            Err(e) => {
                tally.fail(key, e.as_ref());
                continue;
            }
        };
        let path = c.api(
            &r.node_name,
            &format!("/recordings/{}/keep", r.recording.id),
        );
        match c
            .call(c.req(Method::POST, &path).json(&json!({ "keep": keep })))
            .await
        {
            Ok(_) => c.say(
                json!({ "id": r.recording.id, "node": r.node_name, "keep": keep }),
                format!(
                    "{} {}",
                    if keep {
                        "favorite"
                    } else {
                        "no longer a favorite"
                    },
                    short(r.recording.id)
                ),
            ),
            Err(e) => tally.fail(key, e.as_ref()),
        }
    }
    tally.finish(if keep { "starred" } else { "unstarred" })
}

// --------------------------------------------------------------------- nodes

/// A browser node: one of this machine's browsers (local tab API), a browser
/// paired with the daemon, or both under the same name.
#[derive(serde::Serialize, Debug, Clone, PartialEq)]
pub(crate) struct BrowserNode {
    pub name: String,
    pub browser: String,
    pub online: bool,
    /// `local`, `shared` or both.
    pub sources: Vec<&'static str>,
    /// The browser-daemon extension's version.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    pub tabs: usize,
}

/// Merge the local API's clients and the daemon's paired browsers by name.
pub(crate) fn browser_nodes(local: &Value, paired: &Value) -> Vec<BrowserNode> {
    let mut out: Vec<BrowserNode> = Vec::new();
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    for c in local.as_array().into_iter().flatten() {
        out.push(BrowserNode {
            name: text(c, "name"),
            browser: text(c, "browser"),
            online: true,
            sources: vec!["local"],
            // The extension's version, like a paired browser's (empty before
            // 0.23.1), not the browser's.
            version: text(c, "extension"),
            tabs: c.get("tabs").and_then(Value::as_u64).unwrap_or(0) as usize,
        });
    }
    for n in paired["nodes"].as_array().into_iter().flatten() {
        let name = text(n, "name");
        let online = n.get("online").and_then(Value::as_bool).unwrap_or(false);
        let tabs = n["tabs"].as_array().map_or(0, Vec::len);
        match out.iter_mut().find(|b| b.name == name) {
            Some(b) => {
                b.sources.push("shared");
                if b.version.is_empty() {
                    b.version = text(n, "version");
                }
            }
            None => out.push(BrowserNode {
                name,
                browser: text(n, "browser"),
                online,
                sources: vec!["shared"],
                version: text(n, "version"),
                tabs,
            }),
        }
    }
    out
}

/// One browser node by name, with the paired browser's details when the daemon
/// knows it; `None` when no browser has that name.
async fn browser_node(conn: &Conn, name: &str, local_only: bool) -> R<Option<Value>> {
    let local = tokio::task::block_in_place(crate::local::local_clients)
        .unwrap_or(Value::Array(Vec::new()));
    let paired = if local_only {
        Value::Null
    } else {
        match Client::connect(conn).await {
            Ok(c) => c
                .call(c.req(Method::GET, "/api/extension/nodes"))
                .await
                .unwrap_or(Value::Null),
            Err(_) => Value::Null,
        }
    };
    let Some(node) = browser_nodes(&local, &paired)
        .into_iter()
        .find(|b| b.name == name)
    else {
        return Ok(None);
    };
    let mut out = serde_json::to_value(&node)?;
    if let Some(p) = paired["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|n| n["name"].as_str() == Some(name))
    {
        out["paired"] = p.clone();
    }
    Ok(Some(out))
}

/// `node list`: the mesh's daemons and the browser nodes. With `local`, only
/// this machine's browsers (no daemon); otherwise an unreachable daemon still
/// shows them, with a note.
async fn node_list(conn: &Conn, local_only: bool) -> R<()> {
    let local = tokio::task::block_in_place(crate::local::local_clients);
    let local = match local {
        Ok(v) => v,
        Err(e) if local_only => return Err(e),
        Err(_) => Value::Array(Vec::new()),
    };
    let remote = if local_only {
        None
    } else {
        match Client::connect(conn).await {
            Ok(c) => {
                let paired = c.call(c.req(Method::GET, "/api/extension/nodes")).await?;
                Some((c, paired))
            }
            Err(e) if local.as_array().is_some_and(|a| !a.is_empty()) => {
                eprintln!("note: skipping the mesh ({}): {e}", conn.endpoint.url);
                None
            }
            Err(e) => return Err(e),
        }
    };
    let paired = remote.as_ref().map_or(Value::Null, |(_, p)| p.clone());
    let browsers = browser_nodes(&local, &paired);
    if conn.json {
        let mut out = json!({ "browsers": browsers });
        if let Some((c, _)) = &remote {
            out["local"] = serde_json::to_value(&c.ov.local_node)?;
            out["peers"] = serde_json::to_value(&c.ov.peers)?;
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let mut rows = Vec::new();
    if let Some((c, _)) = &remote {
        let tabs_on = |node: &str| {
            c.ov.targets
                .iter()
                .filter(|t| t.node_name == node && t.target.target_type == "page")
                .count()
                .to_string()
        };
        let l = &c.ov.local_node;
        rows.push(vec![
            l.name.clone(),
            "daemon".into(),
            "online (asked)".to_string(),
            format!("{}/{}", l.active_sessions, l.max_sessions),
            tabs_on(&l.name),
            l.profiles_count.to_string(),
            "-".to_string(),
            l.version.clone(),
            duration(l.uptime_seconds),
        ]);
        for p in &c.ov.peers {
            rows.push(vec![
                p.name.clone(),
                "daemon".into(),
                p.error
                    .clone()
                    .map_or_else(|| p.status.clone(), |e| format!("{} ({e})", p.status)),
                format!("{}/{}", p.active_sessions, p.max_sessions),
                tabs_on(&p.name),
                p.profiles_count.to_string(),
                p.latency_ms.map_or("-".into(), |ms| format!("{ms} ms")),
                p.version.clone().unwrap_or_default(),
                duration(p.uptime_seconds),
            ]);
        }
        for n in l
            .ephemeral_nodes
            .iter()
            .chain(c.ov.peers.iter().flat_map(|p| &p.ephemeral_nodes))
        {
            rows.push(vec![
                n.name.clone(),
                "ephemeral".into(),
                n.status.clone(),
                format!("{}/1", usize::from(n.session_id.is_some())),
                tabs_on(&n.name),
                "-".into(),
                "-".into(),
                "-".into(),
                duration(crate::clients::now_secs().saturating_sub(n.created_at)),
            ]);
        }
    }
    for b in &browsers {
        rows.push(vec![
            b.name.clone(),
            "browser".into(),
            format!(
                "{} ({})",
                if b.online { "online" } else { "offline" },
                b.sources.join(", ")
            ),
            "-".into(),
            b.tabs.to_string(),
            "-".into(),
            "-".into(),
            if b.version.is_empty() {
                "-".into()
            } else {
                b.version.clone()
            },
            "-".into(),
        ]);
    }
    table(
        &[
            "NODE", "KIND", "STATUS", "SESSIONS", "TABS", "PROFILES", "LATENCY", "VERSION", "UP",
        ],
        &rows,
    );
    Ok(())
}

pub async fn node(args: NodeArgs) -> R<()> {
    let cmd = match args.cmd {
        None => return node_list(&args.conn, false).await,
        Some(NodeCmd::List { local }) => return node_list(&args.conn, local).await,
        Some(NodeCmd::Show {
            node: Some(name),
            local,
        }) => {
            // A browser node (`gk4-firefox`)? Asked before the mesh, so a local
            // browser shows without a daemon.
            if let Some(found) = browser_node(&args.conn, &name, local).await? {
                println!("{}", serde_json::to_string_pretty(&found)?);
                return Ok(());
            }
            if local {
                return fail(EXIT_NOT_FOUND, format!("no local browser {name}"));
            }
            NodeCmd::Show {
                node: Some(name),
                local,
            }
        }
        Some(cmd) => cmd,
    };
    let c = Client::connect(&args.conn).await?;
    match cmd {
        NodeCmd::List { .. } => unreachable!("handled before connecting"),
        NodeCmd::Show { node, .. } => {
            let node = c.node_or_local(node.as_deref())?;
            if node == c.ov.local_node.name {
                c.print_json(&serde_json::to_value(&c.ov.local_node)?);
            } else {
                let p = c.ov.peers.iter().find(|p| p.name == node);
                c.print_json(&serde_json::to_value(p)?);
            }
        }
        NodeCmd::Set {
            node,
            default_proxy,
            vault,
            reset_vault,
            engine,
            adblock,
            color_scheme,
            show_touches,
        } => {
            let node = c.node_or_local(node.as_deref())?;
            let path = c.api(&node, "/settings");
            // The overview carries every node's settings (a peer's route only takes PATCH).
            let mut settings = if node == c.ov.local_node.name {
                serde_json::to_value(&c.ov.local_node.settings)?
            } else {
                let peer = c.ov.peers.iter().find(|p| p.name == node);
                serde_json::to_value(peer.and_then(|p| p.settings.as_ref()))?
            };
            let mut body = json!({});
            if let Some(p) = default_proxy {
                body["default_proxy"] = json!(if p == "none" { String::new() } else { p });
            }
            if let Some(v) = vault {
                body["vault"] = json!(v);
            }
            if reset_vault {
                body["reset_vault"] = json!(true);
            }
            if adblock.is_some() || color_scheme.is_some() || show_touches.is_some() {
                let engine = engine.ok_or("--engine says which engine's defaults to change")?;
                let key = format!("{engine:?}").to_lowercase();
                let mut engines = settings["engines"].take();
                if !engines.is_object() {
                    return Err(format!("{node}'s engine settings are unknown (peer unreachable?); not changing them blind").into());
                }
                if !engines[&key].is_object() {
                    engines[&key] = json!({});
                }
                if let Some(v) = adblock {
                    engines[&key]["adblock"] = json!(v)
                }
                if let Some(v) = color_scheme {
                    engines[&key]["color_scheme"] = json!(format!("{v:?}").to_lowercase())
                }
                if let Some(v) = show_touches {
                    engines[&key]["show_touches"] = json!(v)
                }
                body["engines"] = engines;
            }
            if body.as_object().is_some_and(|o| o.is_empty()) {
                return Err("Nothing to change (see --help)".into());
            }
            let v = c.call(c.req(Method::PATCH, &path).json(&body)).await?;
            c.print_json(&v);
        }
        NodeCmd::Add { peer, name } => {
            let v = c
                .call(
                    c.req(Method::POST, "/api/peers")
                        .json(&json!({ "url": peer, "name": name })),
                )
                .await?;
            done(&c, v, "added");
        }
        NodeCmd::Remove { node } => {
            let v = c
                .call(c.req(Method::DELETE, &format!("/api/peers/{}", enc(&node))))
                .await?;
            done(&c, v, "removed");
        }
    }
    Ok(())
}

/// `browser-daemon completions <shell>`: a completion script on stdout.
/// The shell's completion script. Bash, zsh and fish get clap's dynamic
/// registration: the shell asks `browser-daemon` itself (`COMPLETE=<shell>`),
/// which can also offer live values such as tab ids. Other shells get the
/// static script.
pub fn completions(shell: clap_complete::Shell) {
    use clap::CommandFactory;
    use clap_complete::env::EnvCompleter;
    use clap_complete::Shell;
    let name = "browser-daemon";
    let mut out = std::io::stdout();
    let dynamic: Option<&dyn EnvCompleter> = match shell {
        Shell::Bash => Some(&clap_complete::env::Bash),
        Shell::Zsh => Some(&clap_complete::env::Zsh),
        Shell::Fish => Some(&clap_complete::env::Fish),
        _ => None,
    };
    match dynamic {
        Some(completer) => {
            if let Err(e) = completer.write_registration("COMPLETE", name, name, name, &mut out) {
                eprintln!("error: {e}");
            }
        }
        None => {
            let mut cmd = crate::Cli::command();
            clap_complete::generate(shell, &mut cmd, name, &mut out);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_expiry_is_ahead_or_past() {
        assert_eq!(super::until(1_090, 1_000), "in 1m30s");
        assert_eq!(super::until(1_000, 1_000), "expired");
        assert_eq!(super::until(900, 1_000), "expired");
    }

    #[test]
    fn a_download_is_found_by_id_name_or_id_start() {
        let list = vec![
            serde_json::json!({"id": "aaaa1111", "name": "a.txt"}),
            serde_json::json!({"id": "aaaa2222", "name": "a.txt"}),
            serde_json::json!({"id": "bbbb3333", "name": "b.txt"}),
        ];
        assert_eq!(
            super::pick_download(&list, "a.txt").unwrap()["id"],
            "aaaa1111",
            "newest of the name"
        );
        assert_eq!(
            super::pick_download(&list, "bbbb").unwrap()["name"],
            "b.txt"
        );
        assert!(
            super::pick_download(&list, "aaaa").is_err(),
            "an ambiguous id start"
        );
        assert!(super::pick_download(&list, "bb").is_err(), "too short");
    }

    use super::*;

    #[test]
    fn url_files_skip_comments_and_blank_lines() {
        assert_eq!(
            url_from("# the mesh\n\n  https://browser.example  \n").as_deref(),
            Some("https://browser.example")
        );
        assert_eq!(url_from("# nothing\n"), None);
    }

    #[test]
    fn link_expiry_durations() {
        assert_eq!(parse_expiry("1h"), Ok(3600));
        assert_eq!(parse_expiry("30m"), Ok(1800));
        assert_eq!(parse_expiry("7d"), Ok(7 * 86_400));
        assert_eq!(parse_expiry("never"), Ok(0));
        assert!(parse_expiry("0").is_err());
        assert!(parse_expiry("1y").is_err());
        assert!(parse_expiry("soon").is_err());
    }
    use clap::CommandFactory;

    #[test]
    fn command_line_is_consistent() {
        // Catches clashing option names (e.g. a positional `url` against the global --url).
        crate::Cli::command().debug_assert();
    }

    #[test]
    fn browser_nodes_merge_local_and_shared_by_name() {
        let local = serde_json::json!([
            {"name": "gk4-firefox", "browser": "firefox", "version": "150", "tabs": 3},
        ]);
        let paired = serde_json::json!({"nodes": [
            {"name": "gk4-firefox", "browser": "firefox", "online": true, "version": "0.22.1", "tabs": [{}]},
            {"name": "ge2-firefox", "browser": "firefox", "online": false, "version": "0.22.0", "tabs": []},
        ]});
        let nodes = super::browser_nodes(&local, &paired);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].name, "gk4-firefox");
        assert_eq!(nodes[0].sources, ["local", "shared"]);
        assert_eq!(nodes[0].tabs, 3);
        // The extension's version: the local one sent none (before 0.23.1),
        // so the paired browser's.
        assert_eq!(nodes[0].version, "0.22.1");
        assert!(!nodes[1].online);
        assert_eq!(nodes[1].sources, ["shared"]);
        assert!(
            super::browser_nodes(&serde_json::Value::Null, &serde_json::Value::Null).is_empty()
        );
    }

    #[test]
    fn durations_and_sizes_read_well() {
        assert_eq!(duration(5), "5s");
        assert_eq!(duration(125), "2m05s");
        assert_eq!(duration(7500), "2h05m");
        assert_eq!(duration(200_000), "2d7h");
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.5 KB");
    }

    #[derive(Debug)]
    struct Item(&'static str, &'static str);

    fn find<'a>(items: &'a [Item], key: &str) -> R<&'a Item> {
        resolve(
            items.iter().collect(),
            key,
            "thing",
            |i| Some(i.0.to_string()),
            |i| Some(i.1.to_string()),
            |i| format!("{} {}", i.0, i.1),
        )
    }

    #[test]
    fn exact_id_beats_name_beats_prefix() {
        let items = [
            Item("abcd1111", "web"),
            Item("abcd2222", "abcd1111"),
            Item("web99999", "x"),
        ];
        // An exact id wins over another item named like it.
        assert_eq!(find(&items, "abcd1111").unwrap().1, "web");
        // An exact name wins over an id prefix.
        assert_eq!(find(&items, "web").unwrap().0, "abcd1111");
        // A prefix works when unambiguous.
        assert_eq!(find(&items, "web9").unwrap().0, "web99999");
    }

    #[test]
    fn ambiguity_and_misses_are_explained() {
        let items = [Item("abcd1111", "a"), Item("abcd2222", "b")];
        let err = find(&items, "abcd").unwrap_err().to_string();
        assert!(
            err.contains("abcd1111") && err.contains("abcd2222"),
            "{err}"
        );
        let err = find(&items, "ab").unwrap_err();
        assert!(err.to_string().contains("at least 4"), "{err}");
        assert_eq!(exit_code(err.as_ref()), EXIT_NOT_FOUND);
        assert_eq!(
            exit_code(find(&items, "zzzzzz").unwrap_err().as_ref()),
            EXIT_NOT_FOUND
        );
    }

    #[test]
    fn filenames_are_made_safe() {
        assert_eq!(safe_filename("work/../x y"), "work_.._x_y");
        assert_eq!(safe_filename("..hidden"), "hidden");
        assert_eq!(safe_filename("///"), "___");
        assert_eq!(safe_filename(""), "export");
        assert_eq!(safe_filename("..."), "export");
    }

    #[test]
    fn agents_show_name_and_topic() {
        let client = |agent_name: Option<&str>, topic: Option<&str>, agent: bool| {
            crate::clients::ClientInfo {
                kind: "Playwright".into(),
                agent,
                from: "n".into(),
                addr: None,
                user_agent: None,
                since: 0,
                agent_name: agent_name.map(str::to_string),
                conversation: None,
                cwd: None,
                machine: None,
                integration: None,
                topic: topic.map(str::to_string),
            }
        };
        assert_eq!(agents(&[]), "-");
        assert_eq!(agents(&[client(None, None, false)]), "-");
        assert_eq!(agents(&[client(None, None, true)]), "Playwright");
        assert_eq!(
            agents(&[
                client(Some("claude"), Some("netbox"), true),
                client(Some("claude"), Some("netbox"), true)
            ]),
            "claude: netbox"
        );
        let looks = crate::looks::Looks::builtin();
        let two = [
            client(Some("claude-code 2.1.3"), Some("netbox"), true),
            client(Some("mine"), None, true),
        ];
        assert_eq!(
            painted_agents(&two, &looks).unwrap(),
            "\x1b[38;2;217;119;87mclaude-code 2.1.3: netbox\x1b[0m; mine"
        );
        assert_eq!(
            agent_spans(&two, &looks, true).to_string(),
            "\u{ec82} claude-code 2.1.3: netbox; mine"
        );
        // Icons off, looks off, or an agent nobody knows: only the text
        let plain = agents(&two);
        assert_eq!(agent_spans(&two, &looks, false).to_string(), plain);
        let off = crate::looks::Looks::off();
        assert_eq!(agent_spans(&two, &off, true).to_string(), plain);
        assert_eq!(painted_agents(&two, &off), None);
        assert_eq!(painted_agents(&two[1..], &looks), None);
    }
}
