//! Who may talk to the daemon, for every route at once (see `layer`).
//!
//! Three checks run before a handler does, WebSocket upgrades included:
//! the `Host` must be one this node answers to (DNS rebinding), an `Origin`
//! must be the node itself (cross-site WebSocket hijacking), and the request
//! must carry the cluster secret or a token derived from it. The routes that
//! hand out the cookie (`/`, `/handoff/`) and the static assets stay public.
//! With OIDC configured (`oidc.rs`) those two pages first send a browser
//! without a valid cookie through the provider's sign-in.
//!
//! A token is `<expiry>.<HMAC-SHA256 of the expiry>`, keyed from the cluster
//! secret, so it survives restarts and is the same on every node of the mesh.
//! It travels as the `bd_auth` cookie (the dashboard), as `Bearer <token>`, or
//! as `?auth=<token>` (CDP endpoints given to tools that cannot set headers).
//! The secret itself still works as a Bearer or `X-Browser-Cluster-Secret`
//! (peers, the CLI, the secret agent) and is never put in a URL or a page.
//! Without a cluster secret the daemon is open as before, but the Host and
//! Origin checks still apply.
//!
//! Run tokens (scoped.rs) are weaker than both: a few routes, for the profiles they
//! name. They count in a header only, never as a cookie or in an address.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::scoped::{self, Scope};
use crate::AppState;

type HmacSha256 = Hmac<Sha256>;

/// The secret of the ephemeral node of `lease`, derived from the cluster secret.
/// The node is provisioned with it instead of the cluster secret, so it can
/// only authenticate to itself: the coordinator, the mesh and every other node
/// know nothing it could present, and nothing it saw (a client's request, its
/// own files) works anywhere else. Deterministic, so a restarted coordinator
/// still has it.
pub fn ephemeral_node_secret(cluster_secret: &str, lease: uuid::Uuid) -> String {
    let mut mac = HmacSha256::new_from_slice(cluster_secret.as_bytes()).expect("any key length");
    mac.update(b"browser-daemon ephemeral node secret v1 ");
    mac.update(lease.as_bytes());
    hex(&mac.finalize().into_bytes())
}

/// A token for a node whose secret is `secret` (see `Auth::issue`).
pub fn token_for_secret(secret: &str, now: u64) -> Option<(String, u64)> {
    Auth::new(
        Some(secret.to_string()),
        HostPolicy::new("http://localhost", &[], 0),
    )
    .issue(now)
}

pub const COOKIE: &str = "bd_auth";
/// How long a token (and its cookie) stays valid.
pub const TOKEN_TTL_SECS: u64 = 30 * 24 * 3600;

/// What a request proved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credential {
    /// The daemon has no cluster secret.
    Open,
    /// A token (cookie, Bearer or `?auth=`): a viewer.
    Token,
    /// The cluster secret itself: a peer, the CLI or the secret agent.
    Secret,
    /// A run token, by its place in the configuration (see scoped.rs).
    Scoped(usize),
    /// The token of one run that was started with a run token: the CDP connection to
    /// this session.
    Run { scope: usize, session: Uuid },
}

impl Credential {
    /// Whether it opens the dashboard and what a viewer may do.
    pub fn is_viewer(self) -> bool {
        matches!(self, Self::Open | Self::Token | Self::Secret)
    }
}

/// A run connects to its browser right away; its token is of no use after that.
const RUN_TOKEN_TTL_SECS: u64 = 120;

pub struct Auth {
    secret: Option<String>,
    /// HMAC key for tokens, derived from the secret.
    key: Option<Vec<u8>>,
    hosts: HostPolicy,
    scopes: Vec<Scope>,
}

impl Auth {
    pub fn new(secret: Option<String>, hosts: HostPolicy) -> Self {
        let key = secret.as_deref().map(|s| {
            let mut mac = HmacSha256::new_from_slice(s.as_bytes()).expect("any key length");
            mac.update(b"browser-daemon auth token v1");
            mac.finalize().into_bytes().to_vec()
        });
        Self {
            secret,
            key,
            hosts,
            scopes: Vec::new(),
        }
    }

    /// Also takes these run tokens.
    pub fn with_run_tokens(mut self, scopes: Vec<Scope>) -> Self {
        self.scopes = scopes;
        self
    }

    pub fn scope(&self, index: usize) -> Option<&Scope> {
        self.scopes.get(index)
    }

    /// Whether the profile is one that a run token works in.
    pub fn is_run_token_profile(&self, name: &str) -> bool {
        self.scopes.iter().any(|s| s.has_profile(name))
    }

    fn run_mac(&self, scope: usize, session: Uuid, expires: u64) -> Option<HmacSha256> {
        let id = self.scopes.get(scope)?.id();
        self.mac(&format!("run token v1 {id} {session} {expires}"))
    }

    /// The token of a run in `session` that a run token started.
    pub fn issue_run(&self, scope: usize, session: Uuid, now: u64) -> Option<String> {
        let expires = now + RUN_TOKEN_TTL_SECS;
        let tag = self.run_mac(scope, session, expires)?.finalize();
        let tag = hex(&tag.into_bytes());
        Some(format!("run.{scope}.{session}.{expires}.{tag}"))
    }

    fn verify_run(&self, token: &str, now: u64) -> Option<Credential> {
        let mut parts = token.strip_prefix("run.")?.split('.');
        let scope = parts.next()?.parse().ok()?;
        let session = Uuid::parse_str(parts.next()?).ok()?;
        let expires = parts.next()?.parse().ok()?;
        let tag = unhex(parts.next()?)?;
        let ok = parts.next().is_none()
            && expires > now
            && self
                .run_mac(scope, session, expires)?
                .verify_slice(&tag)
                .is_ok();
        ok.then_some(Credential::Run { scope, session })
    }

    #[allow(dead_code)]
    pub fn enabled(&self) -> bool {
        self.secret.is_some()
    }

    #[allow(dead_code)]
    pub fn hosts(&self) -> &HostPolicy {
        &self.hosts
    }

    fn mac(&self, message: &str) -> Option<HmacSha256> {
        let mut mac = HmacSha256::new_from_slice(self.key.as_ref()?).ok()?;
        mac.update(message.as_bytes());
        Some(mac)
    }

    /// A token valid until `now + TOKEN_TTL_SECS`: (token, expiry).
    pub fn issue(&self, now: u64) -> Option<(String, u64)> {
        let expires = now + TOKEN_TTL_SECS;
        let tag = self.mac(&expires.to_string())?.finalize().into_bytes();
        Some((format!("{expires}.{}", hex(&tag)), expires))
    }

    pub fn verify_token(&self, token: &str, now: u64) -> bool {
        let Some((expires, tag)) = token.split_once('.') else {
            return false;
        };
        let (Ok(expires_at), Some(tag)) = (expires.parse::<u64>(), unhex(tag)) else {
            return false;
        };
        let Some(mac) = self.mac(expires) else {
            return false;
        };
        // verify_slice compares in constant time.
        mac.verify_slice(&tag).is_ok() && expires_at > now
    }

    /// Dashboard pairing requires its HTTPS origin and a browser-controlled
    /// same-origin fetch with a valid sign-in cookie. Bearer/viewer tokens on
    /// their own cannot mint extension codes. CLI pairing uses the secret.
    pub fn can_pair(&self, headers: &HeaderMap, now: u64) -> bool {
        if self.credential(headers, None, now) == Some(Credential::Secret) {
            return true;
        }
        let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
        let same_origin =
            headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) == Some("same-origin");
        let trusted_origin =
            origin.is_some_and(|o| o.starts_with("https://") && self.hosts.allows_origin(o));
        same_origin
            && trusted_origin
            && headers.get_all(header::COOKIE).iter().any(|cookie| {
                cookie.to_str().is_ok_and(|value| {
                    value.split(';').any(|part| {
                        part.trim().split_once('=').is_some_and(|(name, value)| {
                            name == COOKIE && self.verify_token(value, now)
                        })
                    })
                })
            })
    }

    /// Whether `candidate` is the cluster secret, in constant time.
    pub fn is_secret(&self, candidate: &str) -> bool {
        let (Some(secret), Some(key)) = (self.secret.as_deref(), self.key.as_deref()) else {
            return false;
        };
        let tag = |s: &str| {
            let mut m = HmacSha256::new_from_slice(key).expect("any key length");
            m.update(s.as_bytes());
            m
        };
        tag(candidate)
            .verify_slice(&tag(secret).finalize().into_bytes())
            .is_ok()
    }

    /// The strongest credential among the request's headers and `?auth=`.
    pub fn credential(
        &self,
        headers: &HeaderMap,
        query_auth: Option<&str>,
        now: u64,
    ) -> Option<Credential> {
        if self.secret.is_none() {
            return Some(Credential::Open);
        }
        let mut best = None;
        for candidate in candidates(headers, query_auth) {
            if self.is_secret(&candidate) {
                return Some(Credential::Secret);
            }
            if self.verify_token(&candidate, now) {
                best = Some(Credential::Token);
            }
        }
        best.or_else(|| {
            header_candidates(headers).iter().find_map(|c| {
                self.scopes
                    .iter()
                    .position(|s| s.is(c))
                    .map(Credential::Scoped)
                    .or_else(|| self.verify_run(c, now))
            })
        })
    }

    /// The `Set-Cookie` value that logs a browser in.
    pub fn cookie(&self, secure: bool, now: u64) -> Option<String> {
        let (token, _) = self.issue(now)?;
        Some(format!(
            "{COOKIE}={token}; Max-Age={TOKEN_TTL_SECS}; Path=/; HttpOnly; SameSite=Strict{}",
            if secure { "; Secure" } else { "" }
        ))
    }

    /// The `Set-Cookie` value that logs a browser out again (the token itself
    /// stays valid until it expires: it is stateless).
    pub fn clear_cookie(secure: bool) -> String {
        format!(
            "{COOKIE}=; Max-Age=0; Path=/; HttpOnly; SameSite=Strict{}",
            if secure { "; Secure" } else { "" }
        )
    }

    /// Every check for one request: the credential it proved, or why it is refused.
    pub fn decide(&self, req: &RequestInfo<'_>, now: u64) -> Result<Credential, Refusal> {
        if req.path != "/health" && !self.hosts.allows(req.host) {
            return Err(Refusal::new(
                StatusCode::FORBIDDEN,
                "Host not allowed (see --allowed-host)",
            ));
        }
        // This single endpoint authenticates the first WebSocket message with
        // a single-use code bound to this exact extension origin. It never
        // accepts a cookie, viewer token or cluster secret as registration.
        if req.method == Method::GET && req.path == "/api/extension/connect" {
            return if req.origin.is_some_and(crate::extension::extension_origin) {
                Ok(Credential::Open)
            } else {
                Err(Refusal::new(
                    StatusCode::FORBIDDEN,
                    "Extension origin required",
                ))
            };
        }
        // A live-view extension's frame is sandboxed, an opaque origin: what it
        // loads comes cross-site, modules with `Origin: null`. Static files only.
        if is_view_extension_file(req.method, req.path) {
            return Ok(Credential::Open);
        }
        if req.method == Method::GET && req.path == "/api/extension/config" {
            return if req.origin.is_none_or(crate::extension::extension_origin) {
                Ok(Credential::Open)
            } else {
                Err(Refusal::new(
                    StatusCode::FORBIDDEN,
                    "Extension origin required",
                ))
            };
        }
        if let Some(origin) = req.origin {
            if !origin_matches_host(origin, req.host) && !self.hosts.allows_origin(origin) {
                return Err(Refusal::new(StatusCode::FORBIDDEN, "Cross-origin request"));
            }
        }
        let public = is_public(req.method, req.path);
        // Browsers say what a request is: a page on another site that makes
        // the browser fetch or embed us is refused, only a click through to
        // the dashboard or handoff is fine.
        if matches!(req.sec_fetch_site, Some("cross-site" | "same-site"))
            && !(public && req.sec_fetch_mode == Some("navigate"))
        {
            return Err(Refusal::new(StatusCode::FORBIDDEN, "Cross-site request"));
        }
        if public {
            return match self.credential(req.headers, req.query_auth, now) {
                // Not even the pages that sign a browser in; `/health` says nothing.
                Some(c) if !c.is_viewer() && req.path != "/health" => Err(scoped::REFUSED),
                Some(c) if c.is_viewer() => Ok(c),
                _ => Ok(Credential::Open),
            };
        }
        let Some(cred) = self.credential(req.headers, req.query_auth, now) else {
            return Err(Refusal::new(
                StatusCode::UNAUTHORIZED,
                "Unauthorized: invalid or missing credentials",
            ));
        };
        match cred {
            // `layer` looks closer: at the profile, the session and the body.
            Credential::Scoped(_) => {
                return scoped::route(req.method, req.path)
                    .map(|_| cred)
                    .ok_or(scoped::REFUSED)
            }
            Credential::Run { .. } => {
                return (req.path == "/chromium")
                    .then_some(cred)
                    .ok_or(scoped::REFUSED)
            }
            _ => {}
        }
        let dashboard_pair = req.method == Method::POST
            && req.path == "/api/extension/pair"
            && self.can_pair(req.headers, now);
        let dashboard_ephemeral =
            ephemeral_admin(req.method, req.path) && self.can_pair(req.headers, now);
        if cred == Credential::Token
            && secret_only(req.method, req.path)
            && !dashboard_pair
            && !dashboard_ephemeral
        {
            return Err(Refusal::new(
                StatusCode::FORBIDDEN,
                "This needs the cluster secret, not a viewer token",
            ));
        }
        Ok(cred)
    }
}

#[derive(Debug)]
pub struct Refusal {
    pub status: StatusCode,
    pub message: &'static str,
}

impl Refusal {
    pub const fn new(status: StatusCode, message: &'static str) -> Self {
        Self { status, message }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (
            self.status,
            axum::Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

/// The parts of a request the decision looks at.
pub struct RequestInfo<'a> {
    pub method: &'a Method,
    pub path: &'a str,
    pub headers: &'a HeaderMap,
    pub host: Option<&'a str>,
    pub origin: Option<&'a str>,
    pub sec_fetch_site: Option<&'a str>,
    pub sec_fetch_mode: Option<&'a str>,
    pub query_auth: Option<&'a str>,
}

/// Routes anyone who can reach the node may use: static assets, the pages that
/// hand out the cookie, and what tools probe before they have one.
pub fn is_public(method: &Method, path: &str) -> bool {
    if method == Method::POST && path == "/api/agent-topic" {
        return true;
    }
    // A controlling viewer's input; the handler checks the link allows it.
    if method == Method::POST && is_share(path) && path.ends_with("/input") {
        return true;
    }
    if method != Method::GET && method != Method::HEAD {
        return false;
    }
    matches!(
        path,
        "/" | "/dashboard"
            | "/handoff"
            | "/handoff/"
            | "/health"
            | "/json/version"
            | "/favicon.ico"
            | "/favicon.svg"
            | "/handoff/favicon.ico"
            | "/handoff/favicon.svg"
            | "/manifest.webmanifest"
            | "/manifest.json"
            | "/site.webmanifest"
            | "/sw.js"
            | "/icon-192.png"
            | "/icon-512.png"
            | "/icon-maskable-512.png"
            | "/download-worker.js"
            | "/api/extension/config"
            | "/handoff/extensions"
            | "/auth/oidc/login"
            | "/auth/oidc/callback"
            | "/auth/oidc/logout"
    ) || path.starts_with("/assets/")
        || is_share(path)
}

/// A file of a live-view extension (view_extensions.rs), read-only.
pub fn is_view_extension_file(method: &Method, path: &str) -> bool {
    (method == Method::GET || method == Method::HEAD) && path.starts_with("/handoff/ext/")
}

/// A public link's page or what it loads: `/share/<node>/<token>[/<what>]`. The
/// handlers check the token; nothing else answers below `/share/`.
pub fn is_share(path: &str) -> bool {
    path.strip_prefix("/share/").is_some_and(|rest| {
        let parts: Vec<&str> = rest.split('/').collect();
        (2..=3).contains(&parts.len())
            && parts.iter().all(|p| {
                !p.is_empty()
                    && p.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                    && *p != "."
                    && *p != ".."
            })
    })
}

/// Routes that move the vault's secrets or hand the cluster secret to a third
/// party: a viewer's token (which a page in a session can obtain) is not enough.
fn ephemeral_admin(method: &Method, path: &str) -> bool {
    (*method == Method::POST && matches!(path, "/api/ephemeral/sessions" | "/api/ephemeral/nodes"))
        || (*method == Method::DELETE
            && ((path.starts_with("/api/ephemeral/") && path.matches('/').count() == 3)
                || (path.starts_with("/api/peers/")
                    && path.contains("/ephemeral/")
                    && path.matches('/').count() == 5)))
}

pub fn secret_only(method: &Method, path: &str) -> bool {
    if ephemeral_admin(method, path)
        || (method == Method::POST
            && path.starts_with("/api/sessions/")
            && path.ends_with("/expire-unattached"))
    {
        return true;
    }
    if method == Method::POST && path == "/api/extension/pair" {
        return true;
    }
    if path.starts_with("/api/secret-agent/") {
        return true;
    }
    if method == Method::POST && path.starts_with("/api/pages/") && path.ends_with("/autofill") {
        return true;
    }
    // Runs execute code on the node (directly or on a peer).
    if method == Method::POST
        && (path == "/api/run"
            || (path.starts_with("/api/peers/")
                && path.ends_with("/run")
                && path.matches('/').count() == 4))
    {
        return true;
    }
    // Every request to a peer carries the cluster secret.
    (path == "/api/peers" && method == Method::POST)
        || (method == Method::DELETE
            && path.starts_with("/api/peers/")
            && path.matches('/').count() == 3)
}

fn header_candidates(headers: &HeaderMap) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(h) = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
    {
        if let Some(t) = h
            .strip_prefix("Bearer ")
            .or_else(|| h.strip_prefix("bearer "))
        {
            out.push(t.trim().to_string());
        }
    }
    if let Some(h) = headers
        .get("x-browser-cluster-secret")
        .and_then(|h| h.to_str().ok())
    {
        out.push(h.trim().to_string());
    }
    out
}

fn candidates(headers: &HeaderMap, query_auth: Option<&str>) -> Vec<String> {
    let mut out = header_candidates(headers);
    if let Some(q) = query_auth {
        out.push(q.to_string());
    }
    for cookie in headers.get_all(header::COOKIE) {
        let Ok(cookie) = cookie.to_str() else {
            continue;
        };
        for pair in cookie.split(';') {
            if let Some(("bd_auth", v)) = pair.trim().split_once('=') {
                out.push(v.to_string());
            }
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

// ---------------------------------------------------------------- hosts

/// The `Host` values this node answers to.
#[derive(Debug, Clone)]
pub struct HostPolicy {
    /// (host, port): a rule without a port takes any port.
    rules: Vec<(String, Option<u16>)>,
}

/// `host[:port]` of a `Host` header or `--allowed-host` value; IPv6 in brackets.
pub fn split_host_port(s: &str) -> Option<(String, Option<u16>)> {
    let s = s.trim();
    if s.is_empty() || s.contains(['/', '@', ' ']) {
        return None;
    }
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (h, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p.parse().ok()?),
            None if after.is_empty() => None,
            None => return None,
        };
        (h, port)
    } else {
        match s.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h, Some(p.parse().ok()?)),
            Some(_) => return None,
            None => (s, None),
        }
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some((host, port))
}

impl HostPolicy {
    /// The public URL's host, the loopback names on the bind port, and `extra`
    /// (`--allowed-host` values).
    pub fn new(public_url: &str, extra: &[String], bind_port: u16) -> Self {
        let mut rules = Vec::new();
        if let Some(host) = url::Url::parse(public_url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.trim_matches(['[', ']']).to_string()))
        {
            rules.push((host.to_ascii_lowercase(), None));
        }
        for h in ["127.0.0.1", "localhost", "::1"] {
            rules.push((h.to_string(), Some(bind_port)));
        }
        rules.extend(extra.iter().filter_map(|e| split_host_port(e)));
        Self { rules }
    }

    pub fn allows(&self, host_header: Option<&str>) -> bool {
        let Some((host, port)) = host_header.and_then(split_host_port) else {
            return false;
        };
        self.rules
            .iter()
            .any(|(h, p)| *h == host && p.is_none_or(|p| Some(p) == port))
    }

    /// Whether an `Origin` is one of this node's own names. A proxy in front
    /// (the public vhost on another host) may rewrite `Host` to the node's
    /// name while the browser's `Origin` still names the public one.
    pub fn allows_origin(&self, origin: &str) -> bool {
        let Ok(url) = url::Url::parse(origin) else {
            return false;
        };
        let Some(host) = url.host_str() else {
            return false;
        };
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };
        self.allows(Some(&authority))
    }

    /// Names of the hosts the mesh reaches this node under, for the relay.
    pub fn names(&self) -> Vec<String> {
        self.rules.iter().map(|(h, _)| h.clone()).collect()
    }
}

/// Whether an `Origin` header names the node the request went to.
pub fn origin_matches_host(origin: &str, host: Option<&str>) -> bool {
    let Some(host) = host else { return false };
    let Ok(origin) = url::Url::parse(origin) else {
        return false; // "null" and garbage
    };
    let (Some(o_host), Some((h_host, h_port))) = (
        origin
            .host_str()
            .map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase()),
        split_host_port(host),
    ) else {
        return false;
    };
    // A Host header without a port means the scheme's default.
    let default = match origin.scheme() {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    };
    o_host == h_host && origin.port_or_known_default() == h_port.or(default)
}

// ----------------------------------------------------------- middleware

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The `?auth=` value of a query string.
fn query_auth(query: Option<&str>) -> Option<String> {
    url::form_urlencoded::parse(query?.as_bytes())
        .find_map(|(k, v)| (k == "auth").then(|| v.into_owned()))
}

/// Runs before every handler; see the module docs.
pub async fn layer(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let auth = state.auth.clone();
    let headers = req.headers();
    let header_str = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let host = header_str("host").or_else(|| req.uri().authority().map(|a| a.to_string()));
    let origin = header_str("origin");
    let site = header_str("sec-fetch-site");
    let mode = header_str("sec-fetch-mode");
    let q = query_auth(req.uri().query());
    let info = RequestInfo {
        method: req.method(),
        path: req.uri().path(),
        headers,
        host: host.as_deref(),
        origin: origin.as_deref(),
        sec_fetch_site: site.as_deref(),
        sec_fetch_mode: mode.as_deref(),
        query_auth: q.as_deref(),
    };
    let decided = auth.decide(&info, now());
    match decided {
        Ok(Credential::Scoped(index)) => {
            let Some(scope) = auth.scope(index) else {
                return scoped::REFUSED.into_response();
            };
            let (method, path) = (req.method().clone(), req.uri().path().to_string());
            let sessions = state.sessions.clone();
            let look = |id| {
                let sessions = sessions.clone();
                async move {
                    let guard = sessions.read().await;
                    guard.get(&id).map(|s| scoped::SessionView {
                        profile: s.profile.clone(),
                        proxy: s.relay.current(),
                    })
                }
            };
            match scoped::admit(scope, req, look).await {
                Ok(req) => {
                    debug!(token = %scope.name, %method, %path, "Run token used");
                    next.run(req).await
                }
                Err(refusal) => {
                    warn!(token = %scope.name, %method, %path, reason = refusal.message, "Run token refused");
                    refusal.into_response()
                }
            }
        }
        Ok(Credential::Run { session, .. }) => {
            if !scoped::is_run_connection(
                req.method(),
                req.uri().path(),
                req.uri().query(),
                session,
            ) {
                return scoped::REFUSED.into_response();
            }
            next.run(req).await
        }
        Ok(cred) => {
            // Handlers still run `check_auth`: hand them the credential as a header.
            if let (Some(q), true) = (q.as_deref(), cred != Credential::Open) {
                if let Ok(v) = HeaderValue::from_str(&format!("Bearer {q}")) {
                    req.headers_mut().insert(header::AUTHORIZATION, v);
                }
            }
            next.run(req).await
        }
        Err(refusal) => refusal.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth(secret: Option<&str>) -> Auth {
        Auth::new(
            secret.map(str::to_string),
            HostPolicy::new(
                "https://browser.fnuc.test",
                &["extra.test:8443".to_string()],
                3001,
            ),
        )
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    struct Req<'a> {
        method: Method,
        path: &'a str,
        host: Option<&'a str>,
        origin: Option<&'a str>,
        site: Option<&'a str>,
        mode: Option<&'a str>,
        query: Option<&'a str>,
        headers: HeaderMap,
    }

    fn req<'a>(path: &'a str) -> Req<'a> {
        Req {
            method: Method::GET,
            path,
            host: Some("browser.fnuc.test"),
            origin: None,
            site: None,
            mode: None,
            query: None,
            headers: HeaderMap::new(),
        }
    }

    fn decide(a: &Auth, r: &Req) -> Result<Credential, StatusCode> {
        a.decide(
            &RequestInfo {
                method: &r.method,
                path: r.path,
                headers: &r.headers,
                host: r.host,
                origin: r.origin,
                sec_fetch_site: r.site,
                sec_fetch_mode: r.mode,
                query_auth: r.query,
            },
            1_000,
        )
        .map_err(|r| r.status)
    }

    #[test]
    fn tokens_verify_expire_and_reject_forgeries() {
        let a = auth(Some("s3cret"));
        let (t, exp) = a.issue(1_000).unwrap();
        assert_eq!(exp, 1_000 + TOKEN_TTL_SECS);
        assert!(a.verify_token(&t, 1_001));
        assert!(!a.verify_token(&t, exp));
        // Same secret, same token: nodes of a mesh and restarts agree.
        assert_eq!(auth(Some("s3cret")).issue(1_000).unwrap().0, t);
        assert!(!auth(Some("other")).verify_token(&t, 1_001));
        let (_, tag) = t.split_once('.').unwrap();
        assert!(!a.verify_token(&format!("{}.{tag}", exp + 1), 1_001));
        for bad in ["", ".", "x.y", "12.zz", "12.", "s3cret"] {
            assert!(!a.verify_token(bad, 1));
        }
        assert!(!auth(None).verify_token(&t, 1_001));
    }

    #[test]
    fn ephemeral_provisioning_requires_secret_or_same_origin_dashboard_cookie() {
        let a = auth(Some("s3cret"));
        let (token, _) = a.issue(1_000).unwrap();
        let mut r = req("/api/ephemeral/sessions");
        r.method = Method::POST;
        r.origin = Some("https://browser.fnuc.test");
        r.site = Some("same-origin");
        r.headers = headers(&[
            ("cookie", &format!("bd_auth={token}")),
            ("origin", "https://browser.fnuc.test"),
            ("sec-fetch-site", "same-origin"),
        ]);
        assert_eq!(decide(&a, &r), Ok(Credential::Token));
        r.headers = headers(&[
            ("authorization", &format!("Bearer {token}")),
            ("origin", "https://browser.fnuc.test"),
            ("sec-fetch-site", "same-origin"),
        ]);
        assert_eq!(decide(&a, &r), Err(StatusCode::FORBIDDEN));
        for (method, path) in [
            (Method::POST, "/api/ephemeral/nodes"),
            (Method::DELETE, "/api/ephemeral/abc"),
            (Method::DELETE, "/api/peers/provider/ephemeral/abc"),
        ] {
            let mut r = req(path);
            r.method = method;
            r.origin = Some("https://browser.fnuc.test");
            r.site = Some("same-origin");
            r.headers = headers(&[("authorization", &format!("Bearer {token}"))]);
            assert_eq!(decide(&a, &r), Err(StatusCode::FORBIDDEN));
            r.headers = headers(&[
                ("cookie", &format!("bd_auth={token}")),
                ("origin", "https://browser.fnuc.test"),
                ("sec-fetch-site", "same-origin"),
            ]);
            assert_eq!(decide(&a, &r), Ok(Credential::Token));
        }
    }

    fn with_run_token() -> Auth {
        auth(Some("s3cret")).with_run_tokens(vec![crate::scoped::tests::scope()])
    }

    /// Requests of the dashboard, the CLI, peers, the MCP server, integrations and the
    /// extension: with and without run tokens on the node they fare the same.
    #[test]
    fn run_tokens_change_nothing_for_others() {
        let (plain, with) = (auth(Some("s3cret")), with_run_token());
        let token = plain.issue(1_000).unwrap().0;
        assert_eq!(with.issue(1_000).unwrap().0, token);
        assert_eq!(with.cookie(true, 1_000), plain.cookie(true, 1_000));
        let credentials = [
            None,
            Some(("authorization", format!("Bearer {token}"))),
            Some(("cookie", format!("bd_auth={token}"))),
            Some(("authorization", "Bearer s3cret".to_string())),
            Some(("x-browser-cluster-secret", "s3cret".to_string())),
            Some(("x-browser-cluster-secret", "wrong".to_string())),
        ];
        let id = Uuid::from_u128(1);
        let paths = [
            "/",
            "/handoff/",
            "/health",
            "/json/version",
            "/json/list",
            "/chromium",
            "/firefox",
            "/api/auth/token",
            "/api/run",
            "/api/peers/far/run",
            "/api/peers",
            "/api/peers/far",
            "/api/mesh/overview",
            "/api/sessions",
            "/api/profiles",
            "/api/profiles/bank",
            "/api/profiles/bank/export",
            "/api/secret-agent/next",
            "/api/extension/pair",
            "/api/extension/config",
            "/api/extension/connect",
            "/api/extension/nodes",
            "/api/agent-topic",
            "/api/pages/ABC/autofill",
            "/devtools/page/ABC",
            "/share/node/token",
            "/auth/oidc/login",
        ]
        .map(String::from)
        .into_iter()
        .chain([
            format!("/api/sessions/{id}"),
            format!("/api/sessions/{id}/login"),
            format!("/api/sessions/{id}/downloads"),
            format!("/api/sessions/{id}/expire-unattached"),
        ])
        .collect::<Vec<_>>();
        for credential in &credentials {
            for path in &paths {
                for method in [Method::GET, Method::POST, Method::PATCH, Method::DELETE] {
                    for query in [None, Some(token.as_str())] {
                        let mut r = req(path);
                        r.method = method.clone();
                        r.query = query;
                        if let Some((k, v)) = credential {
                            r.headers = headers(&[(k, v)]);
                        }
                        let got = decide(&with, &r);
                        assert_eq!(got, decide(&plain, &r), "{method} {path} {credential:?}");
                        assert!(got.is_err() || got.unwrap().is_viewer());
                    }
                }
            }
        }
        // An open node stays open.
        assert_eq!(
            decide(&auth(None), &req("/api/sessions")),
            Ok(Credential::Open)
        );
    }

    #[test]
    fn a_run_token_opens_its_routes_only() {
        use crate::scoped::tests::TOKEN;
        let a = with_run_token();
        let bearer = format!("Bearer {TOKEN}");
        for (name, value) in [
            ("authorization", bearer.as_str()),
            ("x-browser-cluster-secret", TOKEN),
        ] {
            let ask = |method: Method, path: &str| {
                let mut r = req(path);
                r.method = method;
                r.headers = headers(&[(name, value)]);
                decide(&a, &r)
            };
            assert_eq!(ask(Method::POST, "/api/run"), Ok(Credential::Scoped(0)));
            assert_eq!(
                ask(Method::POST, "/api/sessions"),
                Ok(Credential::Scoped(0))
            );
            assert_eq!(ask(Method::GET, "/health"), Ok(Credential::Open));
            for path in [
                "/",
                "/handoff/",
                "/dashboard",
                "/auth/oidc/login",
                "/api/auth/token",
                "/api/mesh/overview",
                "/api/sessions",
                "/api/profiles",
                "/chromium",
                "/api/peers/far/sessions",
                "/api/secret-agent/next",
                "/api/settings",
            ] {
                assert_eq!(ask(Method::GET, path), Err(StatusCode::FORBIDDEN), "{path}");
            }
            assert!(!a.can_pair(&headers(&[(name, value)]), 1_000));
        }
        // Not as a cookie, not in an address, and not once it is out of the configuration.
        let mut r = req("/api/run");
        r.method = Method::POST;
        r.headers = headers(&[("cookie", &format!("bd_auth={TOKEN}"))]);
        assert_eq!(decide(&a, &r), Err(StatusCode::UNAUTHORIZED));
        r.headers = HeaderMap::new();
        r.query = Some(TOKEN);
        assert_eq!(decide(&a, &r), Err(StatusCode::UNAUTHORIZED));
        r.query = None;
        r.headers = headers(&[("authorization", &bearer)]);
        assert_eq!(
            decide(&auth(Some("s3cret")), &r),
            Err(StatusCode::UNAUTHORIZED)
        );
    }

    #[test]
    fn the_token_of_a_run_connects_to_its_browser_and_nothing_else() {
        let a = with_run_token();
        let session = Uuid::from_u128(1);
        let token = a.issue_run(0, session, 1_000).unwrap();
        let ask = |a: &Auth, token: &str, path: &str| {
            let mut r = req(path);
            r.headers = headers(&[("authorization", &format!("Bearer {token}"))]);
            decide(a, &r)
        };
        let run = Credential::Run { scope: 0, session };
        assert_eq!(ask(&a, &token, "/chromium"), Ok(run));
        for path in [
            "/",
            "/handoff/",
            "/api/sessions",
            "/api/auth/token",
            "/firefox",
            "/json/list",
            "/devtools/page/ABC",
            "/api/mesh/overview",
        ] {
            assert_eq!(ask(&a, &token, path), Err(StatusCode::FORBIDDEN), "{path}");
        }
        // It ends soon, is bound to its session, and goes with the run token.
        assert!(a.verify_run(&token, 1_000 + RUN_TOKEN_TTL_SECS).is_none());
        assert!(!a.verify_token(&token, 1_000));
        let other = Uuid::from_u128(2).to_string();
        let forged = token.replace(&session.to_string(), &other);
        assert_eq!(ask(&a, &forged, "/chromium"), Err(StatusCode::UNAUTHORIZED));
        assert_eq!(
            ask(&auth(Some("s3cret")), &token, "/chromium"),
            Err(StatusCode::UNAUTHORIZED)
        );
        assert!(a.issue_run(1, session, 1_000).is_none());
    }

    #[test]
    fn the_secret_compares_exactly() {
        let a = auth(Some("s3cret"));
        assert!(a.is_secret("s3cret"));
        assert!(!a.is_secret("s3cre"));
        assert!(!a.is_secret("s3cret "));
        assert!(!a.is_secret(""));
        assert!(!auth(None).is_secret(""));
    }

    #[test]
    fn an_ephemeral_node_has_a_secret_that_works_nowhere_else() {
        let lease = uuid::Uuid::new_v4();
        let node = ephemeral_node_secret("cluster-secret", lease);
        assert_eq!(node, ephemeral_node_secret("cluster-secret", lease));
        assert_ne!(node, "cluster-secret");
        assert_ne!(
            node,
            ephemeral_node_secret("cluster-secret", uuid::Uuid::new_v4())
        );
        assert_ne!(node, ephemeral_node_secret("other-secret", lease));
        let hosts = || HostPolicy::new("http://localhost", &[], 3001);
        let on_node = Auth::new(Some(node.clone()), hosts());
        let cluster = Auth::new(Some("cluster-secret".into()), hosts());
        assert!(on_node.is_secret(&node));
        assert!(!on_node.is_secret("cluster-secret"));
        assert!(!cluster.is_secret(&node));
        // A token for the node is no token anywhere else, the mesh included.
        let (token, _) = token_for_secret(&node, 1000).unwrap();
        assert!(on_node.verify_token(&token, 1001));
        assert!(!cluster.verify_token(&token, 1001));
        let (mesh_token, _) = cluster.issue(1000).unwrap();
        assert!(!on_node.verify_token(&mesh_token, 1001));
    }

    #[test]
    fn credentials_from_cookie_bearer_header_and_query() {
        let a = auth(Some("s3cret"));
        let (t, _) = a.issue(1_000).unwrap();
        let cred = |h: &[(&str, &str)], q| a.credential(&headers(h), q, 1_001);
        assert_eq!(cred(&[], None), None);
        assert_eq!(
            cred(&[("authorization", "Bearer s3cret")], None),
            Some(Credential::Secret)
        );
        assert_eq!(
            cred(&[("x-browser-cluster-secret", "s3cret")], None),
            Some(Credential::Secret)
        );
        assert_eq!(
            cred(&[("authorization", &format!("Bearer {t}"))], None),
            Some(Credential::Token)
        );
        assert_eq!(
            cred(&[("cookie", &format!("a=b; bd_auth={t}; c=d"))], None),
            Some(Credential::Token)
        );
        assert_eq!(cred(&[], Some(&t)), Some(Credential::Token));
        assert_eq!(cred(&[("cookie", "bd_auth=garbage")], None), None);
        assert_eq!(cred(&[("authorization", "Basic s3cret")], None), None);
        // A wrong cookie does not hide a right header.
        assert_eq!(
            cred(
                &[
                    ("cookie", "bd_auth=garbage"),
                    ("authorization", "Bearer s3cret")
                ],
                None
            ),
            Some(Credential::Secret)
        );
        assert_eq!(
            auth(None).credential(&headers(&[]), None, 1),
            Some(Credential::Open)
        );
    }

    #[test]
    fn protected_routes_need_a_credential() {
        let a = auth(Some("s3cret"));
        let (t, _) = a.issue(1_000).unwrap();
        for path in [
            "/chromium",
            "/json/list",
            "/json/new",
            "/devtools/page/x",
            "/video",
            "/api/sessions",
            "/api/auth/token",
        ] {
            assert_eq!(
                decide(&a, &req(path)),
                Err(StatusCode::UNAUTHORIZED),
                "{path}"
            );
            let mut ok = req(path);
            ok.headers = headers(&[("cookie", &format!("bd_auth={t}"))]);
            assert_eq!(decide(&a, &ok), Ok(Credential::Token), "{path}");
        }
        // Open mode lets everything through.
        assert_eq!(decide(&auth(None), &req("/chromium")), Ok(Credential::Open));
    }

    #[test]
    fn view_extension_files_load_in_sandboxed_frames() {
        let a = auth(Some("s3cret"));
        let mut r = req("/handoff/ext/rbw/popup.js");
        r.site = Some("cross-site");
        r.mode = Some("cors");
        r.origin = Some("null");
        assert_eq!(decide(&a, &r), Ok(Credential::Open));
        assert!(decide(&a, &req("/handoff/extensions")).is_ok());
        // Reading only, and nothing next to it.
        r.method = Method::POST;
        assert!(decide(&a, &r).is_err());
        let mut other = req("/handoff/extra");
        other.site = Some("cross-site");
        assert!(decide(&a, &other).is_err());
    }

    #[test]
    fn public_routes_need_none() {
        // The sign-in routes are reachable without a cookie (they 404 without OIDC).
        for p in [
            "/auth/oidc/login",
            "/auth/oidc/callback",
            "/auth/oidc/logout",
        ] {
            assert!(is_public(&Method::GET, p), "{p}");
            assert!(!is_public(&Method::POST, p), "{p}");
        }
        let a = auth(Some("s3cret"));
        for path in [
            "/",
            "/handoff/",
            "/health",
            "/json/version",
            "/sw.js",
            "/favicon.svg",
            "/icon-192.png",
            "/icon-maskable-512.png",
            "/assets/common.js",
        ] {
            assert!(decide(&a, &req(path)).is_ok(), "{path}");
        }
        let mut topic = req("/api/agent-topic");
        topic.method = Method::POST;
        assert!(decide(&a, &topic).is_ok());
        // Only what is listed, and only for reading.
        assert_eq!(
            decide(&a, &req("/api/agent-topic")),
            Err(StatusCode::UNAUTHORIZED)
        );
        let mut post = req("/");
        post.method = Method::POST;
        assert_eq!(decide(&a, &post), Err(StatusCode::UNAUTHORIZED));
        assert_eq!(decide(&a, &req("/json")), Err(StatusCode::UNAUTHORIZED));
    }

    #[test]
    fn share_links_need_no_sign_in_but_nothing_else_does() {
        let a = auth(Some("s3cret"));
        let token = "A".repeat(86);
        for path in [
            format!("/share/fnuc/{token}"),
            format!("/share/rofl-13/{token}/frames"),
            format!("/share/fnuc/{token}/info"),
        ] {
            assert_eq!(decide(&a, &req(&path)), Ok(Credential::Open), "{path}");
            // A click from another site opens the page ...
            let mut nav = req(&path);
            nav.site = Some("cross-site");
            nav.mode = Some("navigate");
            assert!(decide(&a, &nav).is_ok(), "{path}");
            // ... but another site cannot embed or fetch it.
            let mut sub = req(&path);
            sub.site = Some("cross-site");
            sub.mode = Some("no-cors");
            assert_eq!(decide(&a, &sub), Err(StatusCode::FORBIDDEN), "{path}");
            let mut post = req(&path);
            post.method = Method::POST;
            assert_eq!(decide(&a, &post), Err(StatusCode::UNAUTHORIZED), "{path}");
            let input = format!("/share/fnuc/{token}/input");
            let mut post = req(&input);
            post.method = Method::POST;
            assert_eq!(decide(&a, &post), Ok(Credential::Open));
            // Not from another site.
            post.site = Some("cross-site");
            post.mode = Some("cors");
            assert_eq!(decide(&a, &post), Err(StatusCode::FORBIDDEN));
        }
        for path in [
            "/share/",
            "/share/fnuc",
            "/share/fnuc/",
            "/share/fnuc/x/frames/more",
            "/share/fnuc/../api/sessions",
            "/share/fnuc/x/..",
            "/share//x",
            "/api/shares",
        ] {
            assert!(!is_share(path), "{path}");
            assert_eq!(
                decide(&a, &req(path)),
                Err(StatusCode::UNAUTHORIZED),
                "{path}"
            );
        }
    }

    #[test]
    fn viewers_cannot_reach_the_agent_or_peer_routes() {
        let a = auth(Some("s3cret"));
        let (t, _) = a.issue(1_000).unwrap();
        for (m, path) in [
            (Method::POST, "/api/extension/pair"),
            (Method::GET, "/api/secret-agent/next"),
            (
                Method::POST,
                "/api/secret-agent/00000000-0000-0000-0000-000000000000",
            ),
            (Method::POST, "/api/pages/abc/autofill"),
            (Method::POST, "/api/ephemeral/sessions"),
            (Method::POST, "/api/sessions/example/expire-unattached"),
            (Method::POST, "/api/peers"),
            (Method::DELETE, "/api/peers/rofl-13"),
        ] {
            let mut viewer = req(path);
            viewer.method = m.clone();
            viewer.headers = headers(&[("authorization", &format!("Bearer {t}"))]);
            assert_eq!(decide(&a, &viewer), Err(StatusCode::FORBIDDEN), "{path}");
            let mut agent = req(path);
            agent.method = m;
            agent.headers = headers(&[("x-browser-cluster-secret", "s3cret")]);
            assert_eq!(decide(&a, &agent), Ok(Credential::Secret), "{path}");
        }
        // Reading the peer list and the peer proxy stay open to viewers.
        assert!(!secret_only(&Method::GET, "/api/peers"));
        assert!(!secret_only(&Method::DELETE, "/api/peers/rofl-13/sessions"));
        assert!(!secret_only(&Method::POST, "/api/peers/rofl-13/sessions"));
        assert!(secret_only(&Method::POST, "/api/run"));
        assert!(secret_only(&Method::POST, "/api/peers/rofl-13/run"));
        assert!(!secret_only(
            &Method::GET,
            "/api/peers/rofl-13/sessions/x/run"
        ));
    }

    #[test]
    fn extension_origin_exception_is_limited_to_the_upgrade_endpoint() {
        let a = auth(Some("s3cret"));
        let mut r = req("/api/extension/connect");
        r.origin = Some("chrome-extension://abcdefghijklmnop");
        r.site = Some("cross-site");
        assert_eq!(decide(&a, &r), Ok(Credential::Open));
        r.host = Some("rebound.evil");
        assert_eq!(decide(&a, &r), Err(StatusCode::FORBIDDEN));
        r.host = Some("browser.fnuc.test");
        for path in [
            "/api/extension/nodes",
            "/api/extension/pair",
            "/api/sessions",
        ] {
            r.path = path;
            assert_eq!(decide(&a, &r), Err(StatusCode::FORBIDDEN));
        }
        r.path = "/api/extension/connect";
        for origin in [
            None,
            Some("null"),
            Some("https://evil.test"),
            Some("chrome-extension://abc/path"),
        ] {
            r.origin = origin;
            assert_eq!(decide(&a, &r), Err(StatusCode::FORBIDDEN));
        }
    }

    #[test]
    fn the_host_must_be_one_of_ours() {
        let a = auth(Some("s3cret"));
        let host = |h: Option<&str>| {
            let mut r = req("/");
            r.host = h;
            decide(&a, &r)
        };
        assert!(host(Some("browser.fnuc.test")).is_ok());
        assert!(host(Some("Browser.FNUC.test:443")).is_ok());
        assert!(host(Some("127.0.0.1:3001")).is_ok());
        assert!(host(Some("localhost:3001")).is_ok());
        assert!(host(Some("[::1]:3001")).is_ok());
        assert!(host(Some("extra.test:8443")).is_ok());
        assert_eq!(host(Some("evil.test")), Err(StatusCode::FORBIDDEN));
        assert_eq!(
            host(Some("rebind.evil.test:3001")),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(host(Some("127.0.0.1")), Err(StatusCode::FORBIDDEN));
        assert_eq!(host(Some("127.0.0.1:8080")), Err(StatusCode::FORBIDDEN));
        assert_eq!(host(Some("extra.test")), Err(StatusCode::FORBIDDEN));
        assert_eq!(
            host(Some("browser.fnuc.test.evil.test")),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(host(None), Err(StatusCode::FORBIDDEN));
        // Also without a cluster secret, and with one the wrong host loses.
        let mut open = req("/chromium");
        open.host = Some("evil.test");
        assert_eq!(decide(&auth(None), &open), Err(StatusCode::FORBIDDEN));
        let mut h = req("/health");
        h.host = Some("anything");
        assert!(decide(&a, &h).is_ok());
    }

    #[test]
    fn an_origin_must_be_the_node_itself() {
        let a = auth(None);
        let origin = |o: &'static str, host: &'static str| {
            let mut r = req("/chromium");
            r.host = Some(host);
            r.origin = Some(o);
            decide(&a, &r)
        };
        assert!(origin("https://browser.fnuc.test", "browser.fnuc.test").is_ok());
        // Behind a proxy that rewrites Host: the Origin is another allowed name.
        let hosts = HostPolicy::new("https://browser.fnuc.test", &["browser.test".into()], 3001);
        assert!(hosts.allows_origin("https://browser.test"));
        assert!(hosts.allows_origin("https://browser.fnuc.test:8443"));
        assert!(!hosts.allows_origin("https://evil.test"));
        assert!(!hosts.allows_origin("http://127.0.0.1"));
        assert!(!hosts.allows_origin("null"));
        assert!(origin("https://browser.fnuc.test:443", "browser.fnuc.test").is_ok());
        assert!(origin("http://127.0.0.1:3001", "127.0.0.1:3001").is_ok());
        assert_eq!(
            origin("https://evil.test", "browser.fnuc.test"),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            origin("null", "browser.fnuc.test"),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            origin("http://127.0.0.1:3002", "127.0.0.1:3001"),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            origin("https://browser.fnuc.test.evil.test", "browser.fnuc.test"),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            origin("https://sibling.fnuc.test", "browser.fnuc.test"),
            Err(StatusCode::FORBIDDEN)
        );
    }

    #[test]
    fn cross_site_fetches_are_refused_but_navigation_to_the_pages_is_not() {
        let a = auth(Some("s3cret"));
        let (t, _) = a.issue(1_000).unwrap();
        let mut img = req("/json/new");
        img.site = Some("cross-site");
        img.headers = headers(&[("cookie", &format!("bd_auth={t}"))]);
        assert_eq!(decide(&a, &img), Err(StatusCode::FORBIDDEN));
        img.site = Some("same-site");
        assert_eq!(decide(&a, &img), Err(StatusCode::FORBIDDEN));
        img.site = Some("same-origin");
        assert!(decide(&a, &img).is_ok());
        img.site = None; // not a browser
        assert!(decide(&a, &img).is_ok());
        let mut nav = req("/handoff/");
        nav.site = Some("cross-site");
        nav.mode = Some("navigate");
        assert!(decide(&a, &nav).is_ok());
        let mut sub = req("/handoff/");
        sub.site = Some("cross-site");
        sub.mode = Some("no-cors");
        assert_eq!(decide(&a, &sub), Err(StatusCode::FORBIDDEN));
        let mut nav_api = req("/api/profiles/x/export");
        nav_api.site = Some("cross-site");
        nav_api.mode = Some("navigate");
        nav_api.headers = img.headers.clone();
        assert_eq!(decide(&a, &nav_api), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn the_cookie_is_locked_down() {
        let a = auth(Some("s3cret"));
        let plain = a.cookie(false, 1_000).unwrap();
        assert!(plain.starts_with("bd_auth="));
        for attr in ["HttpOnly", "SameSite=Strict", "Path=/", "Max-Age=2592000"] {
            assert!(plain.contains(attr), "{attr}");
        }
        assert!(!plain.contains("Secure"));
        assert!(a.cookie(true, 1_000).unwrap().ends_with("; Secure"));
        assert!(!plain.contains("s3cret"));
        assert_eq!(auth(None).cookie(true, 1), None);
    }

    #[test]
    fn host_values_parse() {
        assert_eq!(
            split_host_port("a.test:81"),
            Some(("a.test".into(), Some(81)))
        );
        assert_eq!(
            split_host_port("[::1]:3001"),
            Some(("::1".into(), Some(3001)))
        );
        assert_eq!(split_host_port("[::1]"), Some(("::1".into(), None)));
        assert_eq!(split_host_port("A.Test."), Some(("a.test".into(), None)));
        for bad in ["", "a.test:x", "a/b", "u@a.test", "::1", "a b"] {
            assert_eq!(split_host_port(bad), None, "{bad}");
        }
    }
}
