//! Run tokens (`--run-tokens`): a credential for a client that needs one job done
//! in browsers of its own, such as fetching bank statements, and must not hold the
//! cluster secret.
//!
//! A token names the profiles it may use, the scripts it may run (by SHA-256), the
//! sites those may open and, if wanted, the proxy its browsers must go through.
//! Everything else is refused, in one place: `auth::layer` lets a request with such a
//! token through only when `route` knows it, and `admit` then checks the profile or
//! session it is about and replaces its body with one made of the fields allowed
//! here. A handler never sees anything else, so a field added to a request elsewhere
//! is not open to these tokens until it is added here.
//!
//! Why scripts are pinned: a script runs on the node and drives the browser over CDP.
//! With one of its own choice the holder could open `file:///` (other profiles'
//! cookies) or connect to the other browsers' debugging ports. What a pinned script is
//! told to open still comes from the request, so the CDP connection of such a run is
//! guarded as well (`Guard`), and its token is good for that one session only.
//! See docs/access-control.md for the threat model.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, HeaderValue, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::Refusal;

/// The largest request body taken with a run token (the script is part of it).
const MAX_BODY: usize = 1024 * 1024;
/// Shorter tokens could be guessed; `openssl rand -hex 32` gives 64 characters.
const MIN_TOKEN: usize = 32;
/// A browser opened with a run token closes itself after at most this long unused.
const MAX_IDLE_MINUTES: u64 = 60;

const NOT_FOUND: Refusal = Refusal::new(StatusCode::NOT_FOUND, "Not found for this token");
const BAD_BODY: Refusal = Refusal::new(
    StatusCode::BAD_REQUEST,
    "This token does not allow such a request body",
);

/// One entry of the `--run-tokens` file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    /// The token's SHA-256 (hex), or a file with the token itself.
    sha256: Option<String>,
    token_file: Option<PathBuf>,
    profiles: Vec<String>,
    proxy: Option<String>,
    scripts: Vec<String>,
    sites: Vec<String>,
}

/// What one run token may do.
#[derive(Debug, Clone)]
pub struct Scope {
    pub name: String,
    digest: [u8; 32],
    profiles: Vec<String>,
    proxy: Option<String>,
    scripts: HashSet<String>,
    sites: Vec<Site>,
}

/// Reads the `--run-tokens` file. A relative `token_file` is looked up in
/// `credentials` (systemd's $CREDENTIALS_DIRECTORY) or next to the file.
pub fn load(
    path: &Path,
    credentials: Option<&Path>,
    cluster_secret: Option<&str>,
    knows_proxy: impl Fn(&str) -> bool,
) -> Result<Vec<Scope>, String> {
    let secret = cluster_secret.ok_or("run tokens need a cluster secret on the node")?;
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let entries: Vec<Entry> =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let base = credentials.or(path.parent()).unwrap_or(Path::new("."));
    let mut scopes: Vec<Scope> = Vec::new();
    for entry in entries {
        let name = entry.name.clone();
        let scope = Scope::new(entry, base).map_err(|e| format!("run token '{name}': {e}"))?;
        if scope.digest == digest(secret) {
            return Err(format!("run token '{name}' is the cluster secret"));
        }
        if let Some(proxy) = scope.proxy().filter(|p| !knows_proxy(p)) {
            return Err(format!(
                "run token '{name}' names the unknown proxy '{proxy}'"
            ));
        }
        if scopes
            .iter()
            .any(|s| s.name == scope.name || s.digest == scope.digest)
        {
            return Err(format!("run token '{name}' is there twice"));
        }
        scopes.push(scope);
    }
    Ok(scopes)
}

impl Scope {
    fn new(entry: Entry, base: &Path) -> Result<Self, String> {
        if entry.name.trim().is_empty() {
            return Err("it needs a name".into());
        }
        let digest = match (&entry.sha256, &entry.token_file) {
            (Some(hash), None) => sha256_of(hash).ok_or("sha256 must be 64 hex digits")?,
            (None, Some(file)) => {
                let file = base.join(file);
                let token = std::fs::read_to_string(&file)
                    .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
                if token.trim().len() < MIN_TOKEN {
                    return Err(format!("the token is shorter than {MIN_TOKEN} characters"));
                }
                digest(token.trim())
            }
            _ => return Err("give either sha256 or token_file".into()),
        };
        // An empty list would read as "nothing" to one person and "anything" to another.
        if entry.profiles.is_empty() || entry.scripts.is_empty() || entry.sites.is_empty() {
            return Err("profiles, scripts and sites must each name at least one".into());
        }
        for p in &entry.profiles {
            if crate::profiles::clean_name(p).as_deref() != Some(p) || Uuid::parse_str(p).is_ok() {
                return Err(format!("'{p}' is not a profile name"));
            }
        }
        let scripts = entry
            .scripts
            .iter()
            .map(|s| {
                sha256_of(s)
                    .map(|_| s.to_ascii_lowercase())
                    .ok_or("scripts are SHA-256 sums (64 hex digits)".to_string())
            })
            .collect::<Result<_, _>>()?;
        let sites = entry
            .sites
            .iter()
            .map(|s| Site::parse(s).ok_or(format!("'{s}' is not a site")))
            .collect::<Result<_, _>>()?;
        if entry.proxy.as_deref().is_some_and(|p| p.trim().is_empty()) {
            return Err("proxy is empty".into());
        }
        Ok(Self {
            name: entry.name,
            digest,
            profiles: entry.profiles,
            proxy: entry.proxy,
            scripts,
            sites,
        })
    }

    pub fn proxy(&self) -> Option<&str> {
        self.proxy.as_deref()
    }

    pub fn has_profile(&self, name: &str) -> bool {
        self.profiles.iter().any(|p| p == name)
    }

    /// Whether `candidate` is this token.
    pub fn is(&self, candidate: &str) -> bool {
        // Of the digests every byte is looked at, whatever the first ones say.
        let given = digest(candidate);
        self.digest
            .iter()
            .zip(given)
            .fold(0, |acc, (a, b)| acc | (a ^ b))
            == 0
    }

    /// Names this token in the token of one of its runs.
    pub fn id(&self) -> String {
        hex(&self.digest)
    }

    pub fn guard(&self) -> Guard {
        Guard {
            sites: self.sites.clone(),
        }
    }

    fn profile(&self, name: &str) -> Result<(), Refusal> {
        if self.has_profile(name) {
            Ok(())
        } else {
            Err(Refusal::new(
                StatusCode::FORBIDDEN,
                "This token is not for that profile",
            ))
        }
    }

    /// The proxy to use: the pinned one, which a request may repeat but not change.
    fn route_through(&self, asked: Option<String>) -> Result<Option<String>, Refusal> {
        match (&self.proxy, asked) {
            (Some(pinned), Some(asked)) if *pinned != asked => Err(Refusal::new(
                StatusCode::FORBIDDEN,
                "This token is not for that proxy",
            )),
            (Some(pinned), _) => Ok(Some(pinned.clone())),
            (None, asked) => Ok(asked),
        }
    }

    /// The session is one of this token's profiles (and, for a run, goes through its
    /// proxy: it may have been opened by somebody else, or been changed since).
    fn session(&self, session: Option<&SessionView>, run: bool) -> Result<(), Refusal> {
        // Another's session looks like one that does not exist.
        let session = session
            .filter(|s| s.profile.as_ref().is_some_and(|p| self.has_profile(p)))
            .ok_or(NOT_FOUND)?;
        if run && self.proxy.is_some() && session.proxy != self.proxy {
            return Err(Refusal::new(
                StatusCode::CONFLICT,
                "The session does not use this token's proxy",
            ));
        }
        Ok(())
    }

    /// The body to hand on instead of the one that came, and the session it names.
    fn body(&self, route: &Route, body: &[u8]) -> Result<(Value, Option<Uuid>), Refusal> {
        fn read<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, Refusal> {
            serde_json::from_slice(body).map_err(|_| BAD_BODY)
        }
        match route {
            Route::CreateProfile => {
                let b: ProfileBody = read(body)?;
                self.profile(&b.name)?;
                if b.engine.is_some_and(|e| e != "chromium") {
                    return Err(BAD_BODY);
                }
                let mut out = json!({ "name": b.name, "engine": "chromium", "record": false });
                if let Some(proxy) = self.route_through(b.proxy)? {
                    out["proxy"] = proxy.into();
                }
                Ok((out, None))
            }
            Route::UpdateProfile(_) => {
                let b: RouteBody = read(body)?;
                let proxy = self.route_through(Some(b.proxy))?;
                Ok((json!({ "proxy": proxy }), None))
            }
            Route::CreateSession => {
                let b: SessionBody = read(body)?;
                self.profile(&b.profile)?;
                if b.engine.is_some_and(|e| e != "chromium") {
                    return Err(BAD_BODY);
                }
                let idle = match b.idle_timeout_minutes {
                    None | Some(0) => MAX_IDLE_MINUTES,
                    Some(m) => m.min(MAX_IDLE_MINUTES),
                };
                let mut out = json!({
                    "profile": b.profile,
                    "engine": "chromium",
                    "name": b.name.unwrap_or_else(|| self.name.clone()),
                    "persistent": b.persistent.unwrap_or(true),
                    "idle_timeout_minutes": idle,
                    "record": false,
                    "default_tabs": false,
                    "vault": false,
                });
                if let Some(proxy) = self.route_through(b.proxy)? {
                    out["proxy"] = proxy.into();
                }
                Ok((out, None))
            }
            Route::Run => {
                let mut b: RunBody = read(body)?;
                if !self.scripts.contains(&hex(&digest(&b.script))) {
                    return Err(Refusal::new(
                        StatusCode::FORBIDDEN,
                        "This token does not allow that script",
                    ));
                }
                b.screenshot_on_error = false;
                let session = b.session_id;
                let out = serde_json::to_value(&b).map_err(|_| BAD_BODY)?;
                Ok((out, Some(session)))
            }
            _ => Err(BAD_BODY),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileBody {
    name: String,
    engine: Option<String>,
    #[serde(rename = "record")]
    _record: Option<bool>,
    proxy: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteBody {
    proxy: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionBody {
    profile: String,
    name: Option<String>,
    engine: Option<String>,
    persistent: Option<bool>,
    #[serde(rename = "record")]
    _record: Option<bool>,
    #[serde(rename = "default_tabs")]
    _default_tabs: Option<bool>,
    idle_timeout_minutes: Option<u64>,
    proxy: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RunBody {
    session_id: Uuid,
    script: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tab: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    args: Option<Value>,
    #[serde(default)]
    keep_open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    action_timeout_seconds: Option<u64>,
    #[serde(default)]
    screenshot_on_error: bool,
}

/// A request a run token may make, as far as the method and the path say.
#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    ReadProfile(String),
    CreateProfile,
    UpdateProfile(String),
    CreateSession,
    /// Look at the session, close it, or list, fetch and delete its downloads.
    Session(Uuid),
    Run,
}

/// The route of a request, or None for the many a run token does not have.
pub fn route(method: &Method, path: &str) -> Option<Route> {
    let parts: Vec<&str> = path.strip_prefix("/api/")?.split('/').collect();
    let (get, post, delete) = (
        *method == Method::GET,
        *method == Method::POST,
        *method == Method::DELETE,
    );
    let id = |s: &str| Uuid::parse_str(s).ok();
    match parts.as_slice() {
        ["run"] if post => Some(Route::Run),
        ["profiles"] if post => Some(Route::CreateProfile),
        ["profiles", name] if get || *method == Method::PATCH => {
            let name = percent_encoding::percent_decode_str(name)
                .decode_utf8()
                .ok()?
                .into_owned();
            Some(if get {
                Route::ReadProfile(name)
            } else {
                Route::UpdateProfile(name)
            })
        }
        ["sessions"] if post => Some(Route::CreateSession),
        ["sessions", s] if get || delete => id(s).map(Route::Session),
        ["sessions", s, "downloads"] if get => id(s).map(Route::Session),
        ["sessions", s, "downloads", dl] if (get || delete) && !dl.is_empty() => {
            id(s).map(Route::Session)
        }
        _ => None,
    }
}

/// What `admit` has to know of a session.
pub struct SessionView {
    pub profile: Option<String>,
    pub proxy: Option<String>,
}

/// Checks a request made with the token and returns the one to hand on.
/// `session` looks a session of this node up.
pub async fn admit<F, Fut>(scope: &Scope, req: Request, session: F) -> Result<Request, Refusal>
where
    F: Fn(Uuid) -> Fut,
    Fut: std::future::Future<Output = Option<SessionView>>,
{
    let route = route(req.method(), req.uri().path()).ok_or(REFUSED)?;
    match &route {
        Route::ReadProfile(name) => scope.profile(name)?,
        Route::UpdateProfile(name) => scope.profile(name)?,
        Route::Session(id) => scope.session(session(*id).await.as_ref(), false)?,
        Route::CreateProfile | Route::CreateSession | Route::Run => {}
    }
    if matches!(route, Route::ReadProfile(_) | Route::Session(_)) {
        return Ok(req);
    }
    let (mut parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| Refusal::new(StatusCode::PAYLOAD_TOO_LARGE, "The request body is too big"))?;
    let (body, about) = scope.body(&route, &bytes)?;
    if let Some(id) = about {
        scope.session(session(id).await.as_ref(), true)?;
    }
    let body = serde_json::to_vec(&body).map_err(|_| BAD_BODY)?;
    parts.headers.remove(header::TRANSFER_ENCODING);
    parts
        .headers
        .insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(Request::from_parts(parts, Body::from(body)))
}

pub const REFUSED: Refusal = Refusal::new(
    StatusCode::FORBIDDEN,
    "This needs the cluster secret, not a run token",
);

/// Whether a run's token fits the request: the CDP endpoint, with its own session.
pub fn is_run_connection(method: &Method, path: &str, query: Option<&str>, session: Uuid) -> bool {
    let named: Vec<String> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .filter(|(k, _)| k == "session_id")
        .map(|(_, v)| v.into_owned())
        .collect();
    *method == Method::GET
        && path == "/chromium"
        && matches!(named.as_slice(), [one] if Uuid::parse_str(one).ok() == Some(session))
}

/// Where a run may go: `example.org` is https on that host and those below it, and
/// `http://host:port` or `https://host:port` is that origin alone.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Site {
    Domain(String),
    Origin(url::Origin),
}

impl Site {
    fn parse(text: &str) -> Option<Self> {
        if text.contains("://") {
            let url = url::Url::parse(text).ok()?;
            let bare = url.path() == "/" && url.query().is_none() && url.fragment().is_none();
            let web = matches!(url.scheme(), "http" | "https") && url.username().is_empty();
            return (bare && web).then(|| Self::Origin(url.origin()));
        }
        // The same parser as for the addresses, so both sides are written alike.
        let url = url::Url::parse(&format!("https://{text}/")).ok()?;
        let host = url.domain()?.to_string();
        (host.contains('.') && host.eq_ignore_ascii_case(text)).then_some(Self::Domain(host))
    }

    fn has(&self, url: &url::Url) -> bool {
        match self {
            Self::Origin(origin) => url.origin() == *origin,
            Self::Domain(domain) => {
                url.scheme() == "https"
                    && url.port_or_known_default() == Some(443)
                    && url.domain().is_some_and(|h| {
                        h.strip_suffix(domain.as_str())
                            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
                    })
            }
        }
    }
}

/// Watches the CDP messages of a run started with a run token. The script is a
/// known one, but where it goes is up to the request.
#[derive(Debug, Clone)]
pub struct Guard {
    sites: Vec<Site>,
}

impl Guard {
    /// The answer to a message that must not reach the browser.
    pub fn refuse(&self, text: &str) -> Option<String> {
        let msg: Value = serde_json::from_str(text).unwrap_or_default();
        let ok = match msg["method"].as_str() {
            None => false,
            // Page.navigate and Target.createTarget are the ways to an address; from a
            // web page the browser itself lets nobody through to file: or chrome:.
            Some("Page.navigate" | "Target.createTarget") => {
                let url = msg["params"]["url"].as_str().unwrap_or("");
                matches!(url, "" | "about:blank")
                    || url::Url::parse(url).is_ok_and(|u| self.sites.iter().any(|s| s.has(&u)))
            }
            // Files of the node, and ways to wrap a message in another.
            Some(
                "DOM.setFileInputFiles"
                | "Target.sendMessageToTarget"
                | "Target.exposeDevToolsProtocol",
            ) => false,
            Some(_) => true,
        };
        if ok {
            return None;
        }
        let mut out = json!({
            "id": msg["id"],
            "error": { "code": -32000, "message": "Not allowed for this run" },
        });
        if msg["sessionId"].is_string() {
            out["sessionId"] = msg["sessionId"].clone();
        }
        Some(out.to_string())
    }
}

fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_of(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const SCRIPT: &str = "async ({ page, args }) => page.goto(args.start)";

    fn entry() -> Value {
        json!({
            "name": "statements",
            "sha256": hex(&digest(TOKEN)),
            "profiles": ["bank", "bank two"],
            "proxy": "home",
            "scripts": [hex(&digest(SCRIPT))],
            "sites": ["bank.example", "http://10.0.0.9:8080"],
        })
    }

    fn scope_of(entry: Value) -> Result<Scope, String> {
        Scope::new(serde_json::from_value(entry).unwrap(), Path::new("/"))
    }

    pub(crate) fn scope() -> Scope {
        scope_of(entry()).unwrap()
    }

    fn without_proxy() -> Scope {
        let mut e = entry();
        e["proxy"] = Value::Null;
        scope_of(e).unwrap()
    }

    /// Sessions: 1 is the token's own, 2 goes another way, 3 is another profile's, 4 has none.
    async fn sessions(id: Uuid) -> Option<SessionView> {
        let (profile, proxy) = match id.as_u128() {
            1 => (Some("bank"), Some("home")),
            2 => (Some("bank"), None),
            3 => (Some("work"), Some("home")),
            4 => (None, Some("home")),
            _ => return None,
        };
        Some(SessionView {
            profile: profile.map(Into::into),
            proxy: proxy.map(Into::into),
        })
    }

    fn sid(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// The body the handler gets, or the status of the refusal.
    async fn send(scope: &Scope, method: &str, path: &str, body: Value) -> Result<Value, u16> {
        let body = if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        };
        let req = Request::builder()
            .method(method)
            .uri(path)
            .body(body)
            .unwrap();
        let req = admit(scope, req, sessions)
            .await
            .map_err(|r| r.status.as_u16())?;
        let bytes = axum::body::to_bytes(req.into_body(), MAX_BODY)
            .await
            .unwrap();
        Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn its_own_profile_and_session_are_open() {
        let s = scope();
        let one = sid(1);
        for (method, path) in [
            ("GET", "/api/profiles/bank".to_string()),
            ("GET", "/api/profiles/bank%20two".to_string()),
            ("GET", format!("/api/sessions/{one}")),
            ("DELETE", format!("/api/sessions/{one}")),
            ("GET", format!("/api/sessions/{one}/downloads")),
            ("GET", format!("/api/sessions/{one}/downloads/d1")),
            ("DELETE", format!("/api/sessions/{one}/downloads/d1")),
        ] {
            assert!(
                send(&s, method, &path, Value::Null).await.is_ok(),
                "{method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn other_profiles_and_sessions_are_not() {
        let s = scope();
        for (method, path, status) in [
            ("GET", "/api/profiles/work".to_string(), 403),
            ("GET", "/api/profiles/Bank".to_string(), 403),
            ("GET", format!("/api/profiles/{}", sid(1)), 403),
            ("PATCH", "/api/profiles/work".to_string(), 403),
        ] {
            let body = if method == "PATCH" {
                json!({ "proxy": "home" })
            } else {
                Value::Null
            };
            assert_eq!(
                send(&s, method, &path, body).await,
                Err(status),
                "{method} {path}"
            );
        }
        // Another's session, one without a profile and none at all look the same.
        for n in [3, 4, 5] {
            for (method, rest) in [
                ("GET", ""),
                ("DELETE", ""),
                ("GET", "/downloads"),
                ("GET", "/downloads/d1"),
                ("DELETE", "/downloads/d1"),
            ] {
                let path = format!("/api/sessions/{}{rest}", sid(n));
                assert_eq!(
                    send(&s, method, &path, Value::Null).await,
                    Err(404),
                    "{method} {path}"
                );
            }
            let run = json!({ "session_id": sid(n), "script": SCRIPT });
            assert_eq!(send(&s, "POST", "/api/run", run).await, Err(404));
        }
        for path in ["/api/profiles", "/api/sessions"] {
            let key = if path.ends_with('s') && path.contains("profiles") {
                "name"
            } else {
                "profile"
            };
            assert_eq!(
                send(&s, "POST", path, json!({ key: "work" })).await,
                Err(403)
            );
        }
    }

    #[test]
    fn every_other_route_is_refused() {
        let id = sid(1);
        let one = |rest: &str| format!("/api/sessions/{id}{rest}");
        let mut paths: Vec<String> = [
            "/",
            "/dashboard",
            "/handoff/",
            "/health",
            "/api/auth/token",
            "/api/mesh/overview",
            "/api/mesh/node",
            "/api/ws/overview",
            "/api/sessions",
            "/api/profiles",
            "/api/peers",
            "/api/peers/far",
            "/api/peers/far/run",
            "/api/peers/far/sessions",
            "/api/peers/far/profiles/bank",
            "/api/settings",
            "/api/shares",
            "/api/recordings",
            "/api/secret-agent/next",
            "/api/extension/pair",
            "/api/extension/nodes",
            "/api/ephemeral/sessions",
            "/api/ephemeral/nodes",
            "/api/labels",
            "/api/run/",
            "/api//run",
            "/api/run/x",
            "/chromium",
            "/firefox",
            "/json/list",
            "/json/new",
            "/devtools/page/ABC",
            "/api/pages/ABC/autofill",
            "/api/pages/ABC/auth",
            "/api/pages/ABC/save",
            "/api/profiles/bank/clone",
            "/api/profiles/bank/export",
            "/api/profiles/bank/import",
            "/api/profiles/bank/clear",
            "/api/profiles/bank/backups",
            "/api/profiles/bank/transfer",
            "/api/profiles/bank/handoff",
            "/api/profiles/bank/icon",
            "/api/profiles/bank/",
            "/share/node/token",
            "/api/agent-topic",
        ]
        .map(String::from)
        .to_vec();
        paths.extend(
            [
                "/",
                "/proxy",
                "/vault",
                "/login",
                "/autofill",
                "/passkey",
                "/agent-passkey",
                "/agent",
                "/screenshot",
                "/save-as-profile",
                "/history",
                "/popups",
                "/x-input",
                "/record",
                "/files",
                "/name",
                "/idle-timeout",
                "/flight-recorder",
                "/expire-unattached",
                "/downloads/",
                "/downloads/d1/x",
            ]
            .map(one),
        );
        paths.push("/api/sessions/none".into());
        for path in &paths {
            for m in [
                Method::GET,
                Method::HEAD,
                Method::POST,
                Method::PUT,
                Method::PATCH,
                Method::DELETE,
                Method::OPTIONS,
            ] {
                let open = matches!(
                    (m.as_str(), path.as_str()),
                    ("POST", "/api/sessions" | "/api/profiles")
                );
                assert_eq!(route(&m, path).is_some(), open, "{m} {path}");
            }
        }
        // The open paths take only the methods named.
        for (m, path) in [
            (Method::GET, "/api/run".to_string()),
            (Method::DELETE, "/api/profiles/bank".into()),
            (Method::PUT, "/api/profiles/bank".into()),
            (Method::POST, one("")),
            (Method::PATCH, one("")),
            (Method::POST, one("/downloads")),
            (Method::DELETE, one("/downloads")),
        ] {
            assert!(route(&m, &path).is_none(), "{m} {path}");
        }
    }

    #[tokio::test]
    async fn sessions_and_profiles_get_only_the_fields_allowed() {
        let s = scope();
        let got = send(
            &s,
            "POST",
            "/api/sessions",
            json!({ "profile": "bank", "name": "Fuffies", "persistent": true, "record": true,
                    "default_tabs": true, "idle_timeout_minutes": 0 }),
        )
        .await
        .unwrap();
        assert_eq!(
            got,
            json!({ "profile": "bank", "engine": "chromium", "name": "Fuffies", "persistent": true,
                    "idle_timeout_minutes": 60, "record": false, "default_tabs": false,
                    "vault": false, "proxy": "home" })
        );
        for (field, value) in [
            ("vault", json!(true)),
            ("labels", json!(["x"])),
            ("ephemeral_ttl_seconds", json!(60)),
            ("max_memory_mb", json!(1)),
            ("adblock", json!(false)),
            ("engine", json!("firefox")),
        ] {
            let mut body = json!({ "profile": "bank" });
            body[field] = value;
            let got = send(&s, "POST", "/api/sessions", body).await;
            assert_eq!(got, Err(400), "{field}");
        }
        // A throwaway browser has no profile to check.
        assert_eq!(send(&s, "POST", "/api/sessions", json!({})).await, Err(400));
        let got = send(&s, "POST", "/api/profiles", json!({ "name": "bank" })).await;
        assert_eq!(
            got.unwrap(),
            json!({ "name": "bank", "engine": "chromium", "record": false, "proxy": "home" })
        );
        for body in [
            json!({ "name": "bank", "clone_from": "work" }),
            json!({ "name": "bank", "tabs": ["https://bank.example"] }),
        ] {
            assert_eq!(send(&s, "POST", "/api/profiles", body).await, Err(400));
        }
        for body in [
            json!({ "name": "other", "proxy": "home" }),
            json!({ "pool": "all", "proxy": "home" }),
            json!({}),
        ] {
            assert_eq!(
                send(&s, "PATCH", "/api/profiles/bank", body).await,
                Err(400)
            );
        }
    }

    #[tokio::test]
    async fn the_proxy_cannot_be_left_out_or_changed() {
        let s = scope();
        for proxy in ["none", "direct", "", "other"] {
            for (method, path, mut body) in [
                ("POST", "/api/sessions", json!({ "profile": "bank" })),
                ("POST", "/api/profiles", json!({ "name": "bank" })),
                ("PATCH", "/api/profiles/bank", json!({})),
            ] {
                body["proxy"] = proxy.into();
                assert_eq!(
                    send(&s, method, path, body).await,
                    Err(403),
                    "{method} {path} {proxy:?}"
                );
            }
        }
        // A browser that is open already but goes another way takes no run.
        let run = |n| json!({ "session_id": sid(n), "script": SCRIPT });
        assert!(send(&s, "POST", "/api/run", run(1)).await.is_ok());
        assert_eq!(send(&s, "POST", "/api/run", run(2)).await, Err(409));
        // Without a pinned proxy the client chooses.
        let free = without_proxy();
        assert!(send(&free, "POST", "/api/run", run(2)).await.is_ok());
        let body = json!({ "profile": "bank", "proxy": "other" });
        let got = send(&free, "POST", "/api/sessions", body).await.unwrap();
        assert_eq!(got["proxy"], "other");
    }

    #[tokio::test]
    async fn only_its_scripts_run() {
        let s = scope();
        let run = json!({ "session_id": sid(1), "script": SCRIPT, "tab": "T1", "keep_open": true,
                          "client": "Fuffies", "args": { "start": "x" }, "timeout_seconds": 5,
                          "action_timeout_seconds": 6, "screenshot_on_error": true });
        let got = send(&s, "POST", "/api/run", run.clone()).await.unwrap();
        let mut want = run.clone();
        want["screenshot_on_error"] = false.into();
        assert_eq!(got, want);
        let mut other = run.clone();
        other["script"] = format!("{SCRIPT} ").into();
        assert_eq!(send(&s, "POST", "/api/run", other).await, Err(403));
        for (field, value) in [
            ("steps", json!([{ "action": "url" }])),
            ("profile", json!("bank")),
            ("url", json!("https://bank.example")),
            ("persistent", json!(true)),
        ] {
            let mut body = run.clone();
            body[field] = value;
            assert_eq!(
                send(&s, "POST", "/api/run", body).await,
                Err(400),
                "{field}"
            );
        }
        let steps = json!({ "session_id": sid(1), "steps": [{ "action": "url" }] });
        assert_eq!(send(&s, "POST", "/api/run", steps).await, Err(400));
        let big = json!({ "session_id": sid(1), "script": "x".repeat(MAX_BODY) });
        assert_eq!(send(&s, "POST", "/api/run", big).await, Err(413));
    }

    #[test]
    fn a_run_connects_to_its_own_session_only() {
        let (own, other) = (sid(1), sid(3));
        let ok = |m: Method, path: &str, q: String| is_run_connection(&m, path, Some(&q), own);
        assert!(ok(
            Method::GET,
            "/chromium",
            format!("session_id={own}&persistent=true")
        ));
        for q in [
            String::new(),
            format!("session_id={other}"),
            format!("session_id={own}&session_id={other}"),
            format!("session_id={other}&session_id={own}"),
            "profile=work".into(),
        ] {
            assert!(!ok(Method::GET, "/chromium", q.clone()), "{q}");
        }
        for path in [
            "/firefox",
            "/devtools/page/A",
            "/json/list",
            "/api/run",
            "/",
        ] {
            assert!(
                !ok(Method::GET, path, format!("session_id={own}")),
                "{path}"
            );
        }
        assert!(!is_run_connection(&Method::GET, "/chromium", None, own));
    }

    #[test]
    fn the_guard_keeps_a_run_on_its_sites() {
        let g = scope().guard();
        let go = |method: &str, url: &str| {
            g.refuse(
                &json!({ "id": 7, "sessionId": "S", "method": method, "params": { "url": url } })
                    .to_string(),
            )
        };
        for url in [
            "about:blank",
            "",
            "https://bank.example/x",
            "https://www.bank.example",
            "http://10.0.0.9:8080/exports",
        ] {
            assert!(go("Page.navigate", url).is_none(), "{url}");
            assert!(go("Target.createTarget", url).is_none(), "{url}");
        }
        for url in [
            "file:///etc/passwd",
            "FILE:///etc/passwd",
            "view-source:https://bank.example",
            "chrome://version",
            "devtools://devtools/bundled/inspector.html",
            "javascript:alert(1)",
            "data:text/html,x",
            "blob:https://bank.example/1",
            "http://bank.example",
            "https://bank.example:8443",
            "https://evilbank.example",
            "https://bank.example.evil.test",
            "https://bank.example@evil.test",
            "http://10.0.0.9",
            "http://127.0.0.1:3001/",
            "not a url",
        ] {
            assert!(go("Page.navigate", url).is_some(), "{url}");
            assert!(go("Target.createTarget", url).is_some(), "{url}");
        }
        let said: Value = serde_json::from_str(&go("Page.navigate", "file:///x").unwrap()).unwrap();
        assert_eq!((&said["id"], &said["sessionId"]), (&json!(7), &json!("S")));
        assert!(said["error"]["message"].is_string());
        for method in ["DOM.setFileInputFiles", "Target.sendMessageToTarget"] {
            assert!(go(method, "").is_some());
        }
        assert!(g.refuse("no json").is_some());
        assert!(g
            .refuse(r#"{"id":1,"method":"Runtime.evaluate","params":{}}"#)
            .is_none());
    }

    #[test]
    fn a_wrong_configuration_is_no_token() {
        for (field, value) in [
            ("name", json!(" ")),
            ("sha256", json!("abc")),
            ("sha256", Value::Null),
            ("token_file", json!("/x")),
            ("profiles", json!([])),
            ("profiles", json!([" bank"])),
            ("profiles", json!([sid(1)])),
            ("scripts", json!([])),
            ("scripts", json!(["*"])),
            ("sites", json!([])),
            ("sites", json!(["*"])),
            ("sites", json!(["com"])),
            ("sites", json!(["bank.example/path"])),
            ("sites", json!(["file:///"])),
            ("proxy", json!("")),
        ] {
            let mut e = entry();
            e[field] = value.clone();
            assert!(scope_of(e).is_err(), "{field} {value}");
        }
    }

    #[test]
    fn tokens_come_from_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tokens.json");
        let mut e = entry();
        e["sha256"] = Value::Null;
        e["token_file"] = "one".into();
        let write = |v: Value| std::fs::write(&file, v.to_string()).unwrap();
        write(json!([e]));
        std::fs::write(dir.path().join("one"), format!("{TOKEN}\n")).unwrap();
        let scopes = load(&file, None, Some("s3cret"), |_| true).unwrap();
        assert!(scopes[0].is(TOKEN) && !scopes[0].is("") && !scopes[0].is("s3cret"));
        // Without a cluster secret the node is open: a limit would limit nothing.
        assert!(load(&file, None, None, |_| true).is_err());
        assert!(load(&file, None, Some("s3cret"), |p| p == "home").is_ok());
        assert!(load(&file, None, Some("s3cret"), |_| false).is_err());
        assert!(load(&file, None, Some(TOKEN), |_| true).is_err());
        write(json!([e, e]));
        assert!(load(&file, None, Some("s3cret"), |_| true).is_err());
        write(json!([e]));
        std::fs::write(dir.path().join("one"), "short").unwrap();
        assert!(load(&file, None, Some("s3cret"), |_| true).is_err());
        write(json!([{ "name": "x", "everything": true }]));
        assert!(load(&file, None, Some("s3cret"), |_| true).is_err());
    }
}
