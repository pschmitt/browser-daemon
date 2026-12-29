//! Native OpenID Connect sign-in for the pages that hand out the `bd_auth`
//! cookie (`/` and `/handoff/`, see `auth`).
//!
//! Authorization code flow with PKCE (S256), `state` and `nonce`, against the
//! issuer's discovery document. The ID token is verified (signature against the
//! provider's JWKS, `iss`, `aud`, `exp`, `nonce`) by the `openidconnect` crate;
//! the optional group check reads the `groups` claim of the verified token.
//!
//! Everything a login needs between the redirect and the callback (nonce, PKCE
//! verifier, return path, redirect URI) stays in the daemon's memory under the
//! random `state`, bound to the browser by the short-lived `bd_oidc` cookie, so
//! nothing a client sends can change it. A login in flight is lost when the
//! daemon restarts; the user just signs in again.
//!
//! The redirect URI is never taken from an unvalidated `Host` header: the
//! `Host` must already be one the node answers to (`HostPolicy`), and the
//! scheme is the public URL's for its own host or `X-Forwarded-Proto`.
//!
//! The callback answers with a page that navigates on (a meta refresh) instead
//! of a redirect. The `bd_auth` cookie is `SameSite=Strict`, and a browser
//! withholds such a cookie from a redirect chain that started on the provider's
//! site; a navigation started by our own page is same-site.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use base64::Engine;
use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreIdToken, CoreProviderMetadata};
use openidconnect::reqwest;
use openidconnect::{
    AuthorizationCode, ClaimsVerificationError, ClientId, ClientSecret, CsrfToken, IssuerUrl,
    Nonce, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
};
use tracing::{info, warn};

use crate::auth::{self, Auth, Credential, HostPolicy};

pub const LOGIN_PATH: &str = "/auth/oidc/login";
pub const CALLBACK_PATH: &str = "/auth/oidc/callback";
pub const LOGOUT_PATH: &str = "/auth/oidc/logout";
/// Binds a login in flight to the browser that started it.
const BINDING_COOKIE: &str = "bd_oidc";
/// How long the user has to finish signing in at the provider.
const PENDING_TTL: Duration = Duration::from_secs(600);
/// Logins in flight at most (the oldest of whoever started the most give way).
const MAX_PENDING: usize = 1000;
/// How long a discovery document and its keys are reused.
const PROVIDER_TTL: Duration = Duration::from_secs(600);

#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer_url: String,
    pub client_id: String,
    pub client_secret: String,
    /// Group names (short or SPN form) of which one is required; empty: any user.
    pub allowed_groups: Vec<String>,
}

struct Provider {
    metadata: CoreProviderMetadata,
    end_session_endpoint: Option<String>,
    fetched: Instant,
}

struct Pending {
    nonce: Nonce,
    verifier: PkceCodeVerifier,
    return_to: String,
    redirect_uri: String,
    binding: String,
    /// Who started it (`source_of`).
    source: Option<IpAddr>,
    started: Instant,
}

/// Why an ID token was not accepted.
enum Rejected {
    /// Its signature does not match the keys known: they may have rotated.
    Signature(String),
    Other(String),
}

pub struct Oidc {
    cfg: OidcConfig,
    auth: Arc<Auth>,
    public_url: String,
    http: reqwest::Client,
    provider: Mutex<Option<Arc<Provider>>>,
    /// Held while the provider is asked, one at a time; with the last failure.
    refresh: tokio::sync::Mutex<Option<(Instant, String)>>,
    pending: Mutex<HashMap<String, Pending>>,
}

/// Builds a typed client for one request; the type states of `CoreClient`
/// are not worth naming.
macro_rules! client {
    ($self:expr, $provider:expr, $redirect:expr) => {
        CoreClient::from_provider_metadata(
            $provider.metadata.clone(),
            ClientId::new($self.cfg.client_id.clone()),
            Some(ClientSecret::new($self.cfg.client_secret.clone())),
        )
        .set_redirect_uri(RedirectUrl::new($redirect.to_string()).map_err(|e| e.to_string())?)
    };
}

impl Oidc {
    pub fn new(cfg: OidcConfig, auth: Arc<Auth>, public_url: String) -> Result<Self, String> {
        if cfg.client_id.trim().is_empty() {
            return Err("the OIDC client id is empty".into());
        }
        if cfg.client_secret.trim().is_empty() {
            return Err("the OIDC client secret is empty".into());
        }
        if !auth.enabled() {
            return Err("OIDC sign-in needs a cluster secret: it signs the cookie".into());
        }
        let issuer = url::Url::parse(&cfg.issuer_url)
            .map_err(|e| format!("the OIDC issuer URL is invalid: {e}"))?;
        let loopback = matches!(
            issuer.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
        );
        if issuer.scheme() != "https" && !(loopback && issuer.scheme() == "http") {
            return Err("the OIDC issuer URL must be https".into());
        }
        // No redirects: discovery and token endpoints must answer themselves.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            cfg,
            auth,
            public_url,
            http,
            provider: Mutex::new(None),
            refresh: tokio::sync::Mutex::default(),
            pending: Mutex::new(HashMap::new()),
        })
    }

    pub fn router<S: Clone + Send + Sync + 'static>(self: &Arc<Self>) -> Router<S> {
        Router::new()
            .route(LOGIN_PATH, get(login))
            .route(CALLBACK_PATH, get(callback))
            .route(LOGOUT_PATH, get(logout))
            .with_state(self.clone())
    }

    /// The redirect that sends an unauthenticated browser to sign in and back to `path_and_query`.
    pub fn login_redirect(&self, path_and_query: &str) -> Response {
        let target = format!(
            "{LOGIN_PATH}?return={}",
            percent_encoding::utf8_percent_encode(
                path_and_query,
                percent_encoding::NON_ALPHANUMERIC
            )
        );
        redirect(StatusCode::SEE_OTHER, &target, [])
    }

    /// The redirect URI for a request: login, callback and logout all use this,
    /// so the callback matches what login sent.
    fn uri_for(&self, headers: &HeaderMap) -> Option<String> {
        let host = request_host(self.auth.hosts(), headers);
        redirect_uri(
            &self.public_url,
            self.auth.hosts(),
            host,
            forwarded_https(headers),
        )
    }

    /// The provider's metadata and keys, rediscovered when older than `PROVIDER_TTL`
    /// (or when `force` and older than 30 s, after a failed verification: key rotation).
    /// While one request asks a slow provider, the others use what is known, if
    /// anything, or share its result.
    async fn provider(&self, force: bool) -> Result<Arc<Provider>, String> {
        let asked = Instant::now();
        let known = || self.provider.lock().ok().and_then(|p| p.clone());
        let current = |p: &Arc<Provider>| {
            let age = p.fetched.elapsed();
            age < PROVIDER_TTL && !(force && age > Duration::from_secs(30))
        };
        let old = known();
        if let Some(p) = old.as_ref().filter(|p| current(p)) {
            return Ok(p.clone());
        }
        let mut failed = match (self.refresh.try_lock(), old) {
            (Ok(turn), _) => turn,
            (Err(_), Some(p)) if !force => return Ok(p),
            (Err(_), _) => self.refresh.lock().await,
        };
        // Somebody else may have asked while this one waited.
        if let Some(p) = known().filter(current) {
            return Ok(p);
        }
        if let Some((_, e)) = failed.as_ref().filter(|(at, _)| *at >= asked) {
            return Err(e.clone());
        }
        let result = self.discover().await;
        match &result {
            Ok(p) => *self.provider.lock().map_err(|e| e.to_string())? = Some(p.clone()),
            Err(e) => *failed = Some((Instant::now(), e.clone())),
        }
        result
    }

    async fn discover(&self) -> Result<Arc<Provider>, String> {
        let issuer = IssuerUrl::new(self.cfg.issuer_url.clone()).map_err(|e| e.to_string())?;
        let metadata = CoreProviderMetadata::discover_async(issuer, &self.http)
            .await
            .map_err(|e| format!("OIDC discovery failed: {e}"))?;
        let end_session_endpoint = self.end_session_endpoint().await;
        Ok(Arc::new(Provider {
            metadata,
            end_session_endpoint,
            fetched: Instant::now(),
        }))
    }

    /// `end_session_endpoint` of the discovery document, which the typed
    /// metadata does not carry. Best effort.
    async fn end_session_endpoint(&self) -> Option<String> {
        let url = format!(
            "{}/.well-known/openid-configuration",
            self.cfg.issuer_url.trim_end_matches('/')
        );
        let doc: serde_json::Value = self.http.get(url).send().await.ok()?.json().await.ok()?;
        let endpoint = doc.get("end_session_endpoint")?.as_str()?;
        let parsed = url::Url::parse(endpoint).ok()?;
        matches!(parsed.scheme(), "https" | "http").then(|| endpoint.to_string())
    }

    /// Starts a login: the provider URL to send the browser to and the binding cookie value.
    async fn begin(
        &self,
        redirect_uri: &str,
        return_to: String,
        source: Option<IpAddr>,
    ) -> Result<(String, String), String> {
        let provider = self.provider(false).await?;
        let client = client!(self, provider, redirect_uri);
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let mut request = client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .set_pkce_challenge(challenge)
            .add_scope(Scope::new("profile".into()))
            .add_scope(Scope::new("email".into()));
        if !self.cfg.allowed_groups.is_empty() {
            request = request.add_scope(Scope::new("groups_name".into()));
        }
        let (url, state, nonce) = request.url();
        let binding = CsrfToken::new_random().secret().clone();
        let mut pending = self.pending.lock().map_err(|e| e.to_string())?;
        pending.retain(|_, p| p.started.elapsed() < PENDING_TTL);
        if pending.len() >= MAX_PENDING {
            make_room(&mut pending);
        }
        pending.insert(
            state.secret().clone(),
            Pending {
                nonce,
                verifier,
                return_to,
                redirect_uri: redirect_uri.to_string(),
                binding: binding.clone(),
                source,
                started: Instant::now(),
            },
        );
        Ok((url.to_string(), binding))
    }

    fn take_pending(&self, state: &str) -> Option<Pending> {
        let mut pending = self.pending.lock().ok()?;
        let p = pending.remove(state)?;
        (p.started.elapsed() < PENDING_TTL).then_some(p)
    }

    /// Exchanges the code and verifies the ID token: the groups of the user.
    async fn finish(&self, pending: &Pending, code: &str) -> Result<(String, Vec<String>), String> {
        let provider = self.provider(false).await?;
        let id_token = self.exchange(&provider, pending, code).await?;
        match self.verify(&provider, pending, &id_token) {
            Ok(user) => Ok(user),
            Err(Rejected::Other(e)) => Err(e),
            // The keys may have rotated: look again once. The code is used up by now,
            // only the token is checked again.
            Err(Rejected::Signature(first)) => {
                let provider = self.provider(true).await.map_err(|e| {
                    warn!("OIDC keys could not be fetched again: {e}");
                    first
                })?;
                self.verify(&provider, pending, &id_token)
                    .map_err(|(Rejected::Signature(e) | Rejected::Other(e))| e)
            }
        }
    }

    /// The ID token for a code, which works once.
    async fn exchange(
        &self,
        provider: &Provider,
        pending: &Pending,
        code: &str,
    ) -> Result<CoreIdToken, String> {
        let client = client!(self, provider, pending.redirect_uri);
        let verifier = PkceCodeVerifier::new(pending.verifier.secret().clone());
        let response = client
            .exchange_code(AuthorizationCode::new(code.to_string()))
            .map_err(|e| e.to_string())?
            .set_pkce_verifier(verifier)
            .request_async(&self.http)
            .await
            .map_err(|e| format!("token request failed: {e}"))?;
        response
            .id_token()
            .cloned()
            .ok_or_else(|| "the provider sent no ID token".into())
    }

    /// The subject and groups of an ID token, once verified.
    fn verify(
        &self,
        provider: &Provider,
        pending: &Pending,
        id_token: &CoreIdToken,
    ) -> Result<(String, Vec<String>), Rejected> {
        let client = CoreClient::from_provider_metadata(
            provider.metadata.clone(),
            ClientId::new(self.cfg.client_id.clone()),
            Some(ClientSecret::new(self.cfg.client_secret.clone())),
        );
        let claims = id_token
            .claims(&client.id_token_verifier(), &pending.nonce)
            .map_err(|e| {
                let message = format!("ID token rejected: {e}");
                match e {
                    ClaimsVerificationError::SignatureVerification(_) => {
                        Rejected::Signature(message)
                    }
                    _ => Rejected::Other(message),
                }
            })?;
        let subject = claims.subject().as_str().to_string();
        // Verified above; the groups are an additional claim.
        let groups = serde_json::to_value(id_token)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .and_then(|jwt| groups_of_jwt(&jwt))
            .unwrap_or_default();
        Ok((subject, groups))
    }
}

// ----------------------------------------------------------------- handlers

async fn login(
    State(oidc): State<Arc<Oidc>>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let return_to = sanitize_return(query.get("return").map_or("/", String::as_str));
    // Already signed in: nothing to do at the provider.
    if matches!(
        oidc.auth.credential(&headers, None, auth::now()),
        Some(Credential::Token | Credential::Secret)
    ) {
        return redirect(StatusCode::SEE_OTHER, &return_to, []);
    }
    let Some(redirect_uri) = oidc.uri_for(&headers) else {
        return error_page(
            StatusCode::FORBIDDEN,
            "This host is not allowed to sign in.",
        );
    };
    match oidc
        .begin(&redirect_uri, return_to, source_of(&headers))
        .await
    {
        Ok((url, binding)) => {
            let cookie = format!(
                "{BINDING_COOKIE}={binding}; Max-Age={}; Path={CALLBACK_PATH}; HttpOnly; SameSite=Lax{}",
                PENDING_TTL.as_secs(),
                secure_attr(&headers, &redirect_uri)
            );
            redirect(StatusCode::SEE_OTHER, &url, [cookie])
        }
        Err(e) => {
            warn!("OIDC login could not start: {e}");
            error_page(
                StatusCode::BAD_GATEWAY,
                "The sign-in provider is not reachable. Try again in a moment.",
            )
        }
    }
}

async fn callback(
    State(oidc): State<Arc<Oidc>>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let invalid = || {
        error_page(
            StatusCode::BAD_REQUEST,
            "The sign-in expired or is not valid. Start again.",
        )
    };
    let Some(pending) = query.get("state").and_then(|s| oidc.take_pending(s)) else {
        return invalid();
    };
    let bound = cookie_value(&headers, BINDING_COOKIE)
        .is_some_and(|b| constant_eq(b.as_bytes(), pending.binding.as_bytes()));
    if !bound || oidc.uri_for(&headers).as_deref() != Some(pending.redirect_uri.as_str()) {
        return invalid();
    }
    let clear_binding = format!(
        "{BINDING_COOKIE}=; Max-Age=0; Path={CALLBACK_PATH}; HttpOnly; SameSite=Lax{}",
        secure_attr(&headers, &pending.redirect_uri)
    );
    if let Some(e) = query.get("error") {
        warn!(error = %e, "OIDC provider refused the sign-in");
        return error_page(StatusCode::FORBIDDEN, "The provider refused the sign-in.");
    }
    let Some(code) = query.get("code") else {
        return invalid();
    };
    let (subject, groups) = match oidc.finish(&pending, code).await {
        Ok(ok) => ok,
        Err(e) => {
            warn!("OIDC sign-in failed: {e}");
            return error_page(StatusCode::FORBIDDEN, "The sign-in could not be verified.");
        }
    };
    if !group_allowed(&oidc.cfg.allowed_groups, &groups) {
        info!(subject = %subject, "OIDC sign-in refused: not in an allowed group");
        return error_page(
            StatusCode::FORBIDDEN,
            "Your account is not in a group that may use this daemon.",
        );
    }
    let secure = pending.redirect_uri.starts_with("https://");
    let Some(cookie) = oidc.auth.cookie(secure, auth::now()) else {
        return error_page(
            StatusCode::INTERNAL_SERVER_ERROR,
            "No cookie could be issued.",
        );
    };
    info!(subject = %subject, "Signed in with OIDC");
    let target = html_escape(&pending.return_to);
    let body = format!(
        "<!doctype html><meta charset=utf-8><meta http-equiv=refresh content=\"0;url={target}\">\
         <title>Signed in</title><p>Signed in. <a href=\"{target}\">Continue</a></p>"
    );
    let mut res = (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        body,
    )
        .into_response();
    for c in [cookie, clear_binding] {
        if let Ok(v) = HeaderValue::from_str(&c) {
            res.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    res
}

async fn logout(State(oidc): State<Arc<Oidc>>, headers: HeaderMap) -> Response {
    let secure = forwarded_https(&headers)
        || oidc
            .uri_for(&headers)
            .is_some_and(|u| u.starts_with("https://"));
    let cookie = Auth::clear_cookie(secure);
    let end_session = match oidc.provider(false).await {
        Ok(p) => p.end_session_endpoint.clone(),
        Err(_) => None,
    };
    if let Some(mut url) = end_session.and_then(|e| url::Url::parse(&e).ok()) {
        url.query_pairs_mut()
            .append_pair("client_id", &oidc.cfg.client_id);
        return redirect(StatusCode::SEE_OTHER, url.as_str(), [cookie]);
    }
    let mut res = (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        format!("<!doctype html><meta charset=utf-8><title>Signed out</title><p>Signed out. <a href=\"{LOGIN_PATH}\">Sign in again</a></p>"),
    )
        .into_response();
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        res.headers_mut().append(header::SET_COOKIE, v);
    }
    res
}

// ------------------------------------------------------------------ helpers

/// Where a login comes from: the client's address, for IPv6 its /64 (one client
/// has all of it).
fn source_of(headers: &HeaderMap) -> Option<IpAddr> {
    crate::clients::remote_addr(headers).map(|ip| match ip.to_canonical() {
        IpAddr::V6(v6) => Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX)).into(),
        v4 => v4,
    })
}

/// Drops the oldest login of whoever has the most in flight, so nobody can push
/// other people's logins out by starting many.
fn make_room(pending: &mut HashMap<String, Pending>) {
    let mut started: HashMap<Option<IpAddr>, usize> = HashMap::new();
    for p in pending.values() {
        *started.entry(p.source).or_default() += 1;
    }
    let victim = pending
        .iter()
        .max_by_key(|(_, p)| (started[&p.source], std::cmp::Reverse(p.started)))
        .map(|(state, _)| state.clone());
    if let Some(state) = victim {
        pending.remove(&state);
    }
}

fn redirect<const N: usize>(status: StatusCode, to: &str, cookies: [String; N]) -> Response {
    let mut res = (
        status,
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
    )
        .into_response();
    if let Ok(v) = HeaderValue::from_str(to) {
        res.headers_mut().insert(header::LOCATION, v);
    }
    for c in cookies {
        if let Ok(v) = HeaderValue::from_str(&c) {
            res.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    res
}

fn error_page(status: StatusCode, message: &str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        format!(
            "<!doctype html><meta charset=utf-8><title>Sign-in</title><p>{}</p><p><a href=\"{LOGIN_PATH}\">Try again</a></p>",
            html_escape(message)
        ),
    )
        .into_response()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn secure_attr(headers: &HeaderMap, redirect_uri: &str) -> &'static str {
    if forwarded_https(headers) || redirect_uri.starts_with("https://") {
        "; Secure"
    } else {
        ""
    }
}

/// Whether the first `X-Forwarded-Proto` value (the proxy in front) is `https`.
pub fn forwarded_https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .next()
                .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
        })
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|part| {
            part.trim()
                .split_once('=')
                .filter(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
        })
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A path to return to after signing in: only a same-origin relative path
/// (`/…`, no `//` or `/\`, no control characters), and not the sign-in
/// routes themselves; `/` for anything else.
pub fn sanitize_return(path: &str) -> String {
    let ok = path.starts_with('/')
        && !path.starts_with("//")
        && !path.starts_with("/\\")
        && path.len() <= 2048
        && !path.chars().any(|c| c.is_control() || c == '\\')
        && !path.starts_with("/auth/oidc");
    if ok {
        path.to_string()
    } else {
        "/".to_string()
    }
}

/// The host the browser used: the first `X-Forwarded-Host` value when the node
/// answers to it (`HostPolicy`), else the `Host` header. A proxy in front often
/// rewrites `Host` to the node's own name; a forwarded host the policy rejects is
/// ignored, never trusted.
pub fn request_host<'a>(hosts: &HostPolicy, headers: &'a HeaderMap) -> Option<&'a str> {
    let forwarded = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|h| hosts.allows(Some(h)));
    forwarded.or_else(|| headers.get(header::HOST).and_then(|v| v.to_str().ok()))
}

/// The redirect URI to register and use for a request that came in on `host`:
/// `None` unless the node answers to that `Host`. The scheme is `https` behind
/// a proxy that says so, the public URL's for its own host, `http` otherwise.
pub fn redirect_uri(
    public_url: &str,
    hosts: &HostPolicy,
    host: Option<&str>,
    https_forwarded: bool,
) -> Option<String> {
    if !hosts.allows(host) {
        return None;
    }
    let (name, port) = auth::split_host_port(host?)?;
    let public = url::Url::parse(public_url).ok();
    let public_host = public
        .as_ref()
        .and_then(|u| u.host_str())
        .map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase());
    let scheme = if https_forwarded {
        "https"
    } else if public_host.as_deref() == Some(name.as_str()) {
        public.as_ref().map_or("http", |u| u.scheme())
    } else {
        "http"
    };
    let name = if name.contains(':') {
        format!("[{name}]")
    } else {
        name
    };
    Some(match port {
        Some(p) => format!("{scheme}://{name}:{p}{CALLBACK_PATH}"),
        None => format!("{scheme}://{name}{CALLBACK_PATH}"),
    })
}

/// The `groups` claim of a (verified) JWT.
fn groups_of_jwt(jwt: &str) -> Option<Vec<String>> {
    let payload = jwt.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    match claims.get("groups")? {
        serde_json::Value::Array(a) => Some(
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
        ),
        serde_json::Value::String(s) => Some(vec![s.clone()]),
        _ => None,
    }
}

/// Whether one of the user's `groups` is allowed. Names compare
/// case-insensitively, and a short name (`admins`) matches the SPN of the
/// same group (`admins@id.example.com`) in either direction; two SPNs must be equal.
pub fn group_allowed(allowed: &[String], groups: &[String]) -> bool {
    if allowed.is_empty() {
        return true;
    }
    let short = |g: &str| g.split('@').next().unwrap_or(g).to_ascii_lowercase();
    allowed.iter().any(|a| {
        let a = a.trim();
        !a.is_empty()
            && groups.iter().any(|g| {
                let g = g.trim();
                if a.eq_ignore_ascii_case(g) {
                    return true;
                }
                // At most one side carries a domain.
                (!a.contains('@') || !g.contains('@')) && short(a) == short(g)
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts() -> HostPolicy {
        HostPolicy::new(
            "https://bd.example.com",
            &["alt.example.com".to_string()],
            3001,
        )
    }

    #[test]
    fn return_paths_stay_on_this_origin() {
        assert_eq!(
            sanitize_return("/handoff/?sessions=1"),
            "/handoff/?sessions=1"
        );
        assert_eq!(sanitize_return("/"), "/");
        for bad in [
            "https://evil.example",
            "//evil.example",
            "/\\evil.example",
            "/a\\b",
            "evil",
            "",
            "/a\r\nSet-Cookie: x=y",
            "/auth/oidc/logout",
            "/auth/oidc/login?return=/",
        ] {
            assert_eq!(sanitize_return(bad), "/", "{bad:?}");
        }
        assert_eq!(sanitize_return(&format!("/{}", "a".repeat(3000))), "/");
    }

    #[test]
    fn redirect_uris_come_from_allowed_hosts_only() {
        let h = hosts();
        let uri =
            |host: Option<&str>, https| redirect_uri("https://bd.example.com", &h, host, https);
        // Public host: the public URL's scheme, even without a forwarded header.
        assert_eq!(
            uri(Some("bd.example.com"), false).as_deref(),
            Some("https://bd.example.com/auth/oidc/callback")
        );
        assert_eq!(
            uri(Some("BD.example.com."), false).as_deref(),
            Some("https://bd.example.com/auth/oidc/callback")
        );
        // Another allowed name: the proxy says https, else http.
        assert_eq!(
            uri(Some("alt.example.com"), true).as_deref(),
            Some("https://alt.example.com/auth/oidc/callback")
        );
        assert_eq!(
            uri(Some("alt.example.com"), false).as_deref(),
            Some("http://alt.example.com/auth/oidc/callback")
        );
        assert_eq!(
            uri(Some("localhost:3001"), false).as_deref(),
            Some("http://localhost:3001/auth/oidc/callback")
        );
        // Anything else, or nothing: no URI.
        assert_eq!(uri(Some("evil.example.com"), true), None);
        assert_eq!(uri(Some("localhost:9999"), false), None);
        assert_eq!(uri(Some("bd.example.com/x"), false), None);
        assert_eq!(uri(None, true), None);
    }

    #[test]
    fn a_forwarded_host_is_used_only_when_allowed() {
        let h = hosts();
        let headers = |pairs: &[(&str, &str)]| {
            let mut m = HeaderMap::new();
            for (k, v) in pairs {
                m.append(
                    axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    HeaderValue::from_str(v).unwrap(),
                );
            }
            m
        };
        // The proxy rewrote Host to a mesh name; the browser's name is allowed: used.
        let m = headers(&[
            ("host", "localhost:3001"),
            ("x-forwarded-host", "bd.example.com"),
        ]);
        assert_eq!(request_host(&h, &m), Some("bd.example.com"));
        // Only the first value counts.
        let m = headers(&[
            ("host", "localhost:3001"),
            ("x-forwarded-host", "alt.example.com, evil.example.com"),
        ]);
        assert_eq!(request_host(&h, &m), Some("alt.example.com"));
        // Not allowed: ignored, Host stays.
        let m = headers(&[
            ("host", "bd.example.com"),
            ("x-forwarded-host", "evil.example.com"),
        ]);
        assert_eq!(request_host(&h, &m), Some("bd.example.com"));
        let m = headers(&[
            ("host", "bd.example.com"),
            ("x-forwarded-host", "evil.example.com, bd.example.com"),
        ]);
        assert_eq!(request_host(&h, &m), Some("bd.example.com"));
        // Absent: Host.
        let m = headers(&[("host", "alt.example.com")]);
        assert_eq!(request_host(&h, &m), Some("alt.example.com"));
        assert_eq!(request_host(&h, &HeaderMap::new()), None);
    }

    #[test]
    fn groups_match_short_names_and_spns() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // No restriction.
        assert!(group_allowed(&[], &[]));
        // Short name configured, SPN claimed and the other way round.
        assert!(group_allowed(
            &s(&["admins"]),
            &s(&["admins@id.example.com"])
        ));
        assert!(group_allowed(
            &s(&["admins@id.example.com"]),
            &s(&["admins"])
        ));
        assert!(group_allowed(&s(&["Admins"]), &s(&["other", "admins"])));
        assert!(group_allowed(
            &s(&["admins@id.example.com"]),
            &s(&["admins@id.example.com"])
        ));
        // Another domain, another group, a prefix, nothing.
        assert!(!group_allowed(
            &s(&["admins@id.example.com"]),
            &s(&["admins@evil.example.org"])
        ));
        assert!(!group_allowed(&s(&["admins"]), &s(&["administrators"])));
        assert!(!group_allowed(
            &s(&["admins"]),
            &s(&["xadmins@id.example.com"])
        ));
        assert!(!group_allowed(&s(&["admins"]), &[]));
        assert!(!group_allowed(&s(&[""]), &s(&[""])));
    }

    #[test]
    fn the_groups_claim_is_read_from_the_payload() {
        let enc = |v: serde_json::Value| {
            format!(
                "e30.{}.sig",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
            )
        };
        assert_eq!(
            groups_of_jwt(&enc(serde_json::json!({"groups": ["a", "b@x"]}))),
            Some(vec!["a".into(), "b@x".into()])
        );
        assert_eq!(
            groups_of_jwt(&enc(serde_json::json!({"groups": "a"}))),
            Some(vec!["a".into()])
        );
        assert_eq!(groups_of_jwt(&enc(serde_json::json!({}))), None);
        assert_eq!(groups_of_jwt("garbage"), None);
    }

    #[test]
    fn the_binding_cookie_compares_exactly() {
        let mut h = HeaderMap::new();
        h.append(header::COOKIE, HeaderValue::from_static("a=1; bd_oidc=xyz"));
        assert_eq!(cookie_value(&h, BINDING_COOKIE).as_deref(), Some("xyz"));
        assert_eq!(cookie_value(&h, "bd"), None);
        assert!(constant_eq(b"abc", b"abc"));
        assert!(!constant_eq(b"abc", b"abd"));
        assert!(!constant_eq(b"abc", b"ab"));
    }

    #[test]
    fn many_logins_from_one_place_do_not_push_out_others() {
        let from = |addr: &str| {
            let mut h = HeaderMap::new();
            h.insert("x-real-ip", addr.parse().unwrap());
            source_of(&h)
        };
        assert_eq!(from("2001:db8::1"), from("2001:db8::ffff:0:0:1"));
        assert_ne!(from("2001:db8::1"), from("2001:db8:0:1::1"));
        assert_ne!(from("192.0.2.1"), from("192.0.2.2"));
        let t0 = Instant::now();
        let mut pending = HashMap::new();
        let mut add = |state: &str, source, at| {
            pending.insert(
                state.to_string(),
                Pending {
                    nonce: Nonce::new("n".into()),
                    verifier: PkceCodeVerifier::new("v".into()),
                    return_to: "/".into(),
                    redirect_uri: String::new(),
                    binding: String::new(),
                    source,
                    started: t0 + Duration::from_secs(at),
                },
            );
        };
        add("user", from("192.0.2.1"), 0);
        for i in 1..=3 {
            add(&format!("flood{i}"), from("192.0.2.2"), i);
        }
        let left = |pending: &HashMap<String, Pending>| {
            let mut left: Vec<_> = pending.keys().cloned().collect();
            left.sort();
            left.join(" ")
        };
        make_room(&mut pending);
        assert_eq!(left(&pending), "flood2 flood3 user");
        make_room(&mut pending);
        assert_eq!(left(&pending), "flood3 user");
        // Equal shares: the oldest.
        make_room(&mut pending);
        assert_eq!(left(&pending), "flood3");
    }

    #[test]
    fn config_is_validated() {
        let auth = |secret: Option<&str>| {
            Arc::new(Auth::new(
                secret.map(str::to_string),
                HostPolicy::new("https://bd.example.com", &[], 3001),
            ))
        };
        let cfg = |issuer: &str| OidcConfig {
            issuer_url: issuer.into(),
            client_id: "bd".into(),
            client_secret: "s".into(),
            allowed_groups: vec![],
        };
        let new = |c, a| Oidc::new(c, a, "https://bd.example.com".into()).map(|_| ());
        assert!(new(
            cfg("https://id.example.com/oauth2/openid/bd"),
            auth(Some("x"))
        )
        .is_ok());
        assert!(new(cfg("http://127.0.0.1:8080"), auth(Some("x"))).is_ok());
        assert!(new(cfg("http://id.example.com"), auth(Some("x"))).is_err());
        assert!(new(cfg("not a url"), auth(Some("x"))).is_err());
        assert!(new(cfg("https://id.example.com"), auth(None)).is_err());
        let mut empty = cfg("https://id.example.com");
        empty.client_secret = " ".into();
        assert!(new(empty, auth(Some("x"))).is_err());
    }
}

/// The flow against a fake provider on loopback (no real network): discovery,
/// JWKS, token endpoint and signed ID tokens, driven through the real routes.
#[cfg(test)]
mod flow {
    use super::*;
    use axum::extract::Form;
    use axum::routing::post;
    use axum::Json;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicU32, Ordering};

    const CLIENT_ID: &str = "bd";
    const CLIENT_SECRET: &str = "s3cret";
    const PUBLIC_HOST: &str = "bd.example.com";

    fn b64(bytes: impl AsRef<[u8]>) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Alg {
        Es256,
        Rs256,
    }

    enum Key {
        Es(p256::ecdsa::SigningKey),
        Rs(Box<rsa::pkcs1v15::SigningKey<rsa::sha2::Sha256>>),
    }

    /// What the provider puts in the token it issues for one login.
    #[derive(Clone)]
    struct Mode {
        groups: Vec<&'static str>,
        /// A nonce other than the one the daemon sent.
        wrong_nonce: bool,
        aud: &'static str,
        exp_offset: i64,
    }

    impl Mode {
        fn ok() -> Self {
            Self {
                groups: vec!["admins@id.example.com"],
                wrong_nonce: false,
                aud: CLIENT_ID,
                exp_offset: 300,
            }
        }
    }

    struct Issued {
        nonce: String,
        challenge: String,
        redirect_uri: String,
        mode: Mode,
    }

    struct Fake {
        issuer: String,
        alg: Alg,
        key: Mutex<Key>,
        codes: Mutex<HashMap<String, Issued>>,
        counter: AtomicU32,
    }

    impl Fake {
        fn sign(&self, input: &str) -> Vec<u8> {
            match &*self.key.lock().unwrap() {
                Key::Es(k) => {
                    use p256::ecdsa::signature::Signer;
                    let sig: p256::ecdsa::Signature = k.sign(input.as_bytes());
                    sig.to_bytes().to_vec()
                }
                Key::Rs(k) => {
                    use rsa::signature::SignatureEncoding;
                    use rsa::signature::Signer;
                    let sig: rsa::pkcs1v15::Signature = k.sign(input.as_bytes());
                    sig.to_bytes().to_vec()
                }
            }
        }

        fn jwt(&self, claims: &Value) -> String {
            let alg = match self.alg {
                Alg::Es256 => "ES256",
                Alg::Rs256 => "RS256",
            };
            let input = format!(
                "{}.{}",
                b64(json!({"alg": alg, "kid": "k1", "typ": "JWT"}).to_string()),
                b64(claims.to_string())
            );
            let sig = b64(self.sign(&input));
            format!("{input}.{sig}")
        }

        fn jwks(&self) -> Value {
            match &*self.key.lock().unwrap() {
                Key::Es(k) => {
                    let point = k.verifying_key().to_sec1_point(false);
                    let bytes = point.as_ref();
                    json!({"keys": [{
                        "kty": "EC", "crv": "P-256", "use": "sig", "alg": "ES256", "kid": "k1",
                        "x": b64(&bytes[1..33]), "y": b64(&bytes[33..65]),
                    }]})
                }
                Key::Rs(k) => {
                    use rsa::signature::Keypair;
                    use rsa::traits::PublicKeyParts;
                    let verifying = k.verifying_key();
                    let public: &rsa::PublicKey = verifying.as_ref();
                    json!({"keys": [{
                        "kty": "RSA", "use": "sig", "alg": "RS256", "kid": "k1",
                        "n": b64(public.n_bytes()), "e": b64(public.e_bytes()),
                    }]})
                }
            }
        }

        /// The user approves at the provider: the code and state to hand back to the daemon.
        fn approve(&self, authorize_url: &str, mode: Mode) -> (String, String) {
            let url = url::Url::parse(authorize_url).unwrap();
            assert!(authorize_url.starts_with(&format!("{}/authorize?", self.issuer)));
            let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
            assert_eq!(q["response_type"], "code");
            assert_eq!(q["client_id"], CLIENT_ID);
            assert_eq!(q["code_challenge_method"], "S256");
            let scopes: Vec<&str> = q["scope"].split(' ').collect();
            assert_eq!(scopes.iter().filter(|s| **s == "openid").count(), 1);
            assert!(scopes.contains(&"groups_name"));
            let code = format!("code-{}", self.counter.fetch_add(1, Ordering::Relaxed));
            self.codes.lock().unwrap().insert(
                code.clone(),
                Issued {
                    nonce: q["nonce"].clone(),
                    challenge: q["code_challenge"].clone(),
                    redirect_uri: q["redirect_uri"].clone(),
                    mode,
                },
            );
            (code, q["state"].clone())
        }
    }

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://127.0.0.1:{port}")
    }

    async fn fake_provider(alg: Alg) -> Arc<Fake> {
        use p256::elliptic_curve::Generate as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let key = match alg {
            Alg::Es256 => Key::Es(p256::ecdsa::SigningKey::generate()),
            Alg::Rs256 => Key::Rs(Box::new(
                rsa::pkcs1v15::SigningKey::<rsa::sha2::Sha256>::generate(),
            )),
        };
        let fake = Arc::new(Fake {
            issuer: issuer.clone(),
            alg,
            key: Mutex::new(key),
            codes: Mutex::new(HashMap::new()),
            counter: AtomicU32::new(0),
        });
        let alg_name = if alg == Alg::Es256 { "ES256" } else { "RS256" };
        let discovery = json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/jwks"),
            "end_session_endpoint": format!("{issuer}/logout"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": [alg_name],
        });
        let router = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(move || {
                    let d = discovery.clone();
                    async move { Json(d) }
                }),
            )
            .route(
                "/jwks",
                get({
                    let f = fake.clone();
                    move || {
                        let f = f.clone();
                        async move { Json(f.jwks()) }
                    }
                }),
            )
            .route(
                "/token",
                post({
                    let f = fake.clone();
                    move |headers: HeaderMap, Form(form): Form<HashMap<String, String>>| {
                        let f = f.clone();
                        async move { token(f, headers, form) }
                    }
                }),
            );
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        fake
    }

    fn token(f: Arc<Fake>, headers: HeaderMap, form: HashMap<String, String>) -> Response {
        use sha2::Digest;
        // Client authentication (confidential client, HTTP Basic).
        let basic = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Basic "))
            .and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        if basic.as_deref() != Some(&format!("{CLIENT_ID}:{CLIENT_SECRET}")) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "invalid_client"})),
            )
                .into_response();
        }
        let bad = || {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_grant"})),
            )
                .into_response()
        };
        let Some(issued) = form
            .get("code")
            .and_then(|c| f.codes.lock().unwrap().remove(c))
        else {
            return bad();
        };
        // PKCE: S256(verifier) is the challenge sent with the authorization request.
        let verifier = form.get("code_verifier").cloned().unwrap_or_default();
        let digest = sha2::Sha256::digest(verifier.as_bytes());
        if b64(digest) != issued.challenge || form.get("redirect_uri") != Some(&issued.redirect_uri)
        {
            return bad();
        }
        let now = auth::now() as i64;
        let m = &issued.mode;
        let id_token = f.jwt(&json!({
            "iss": f.issuer,
            "sub": "user-1",
            "aud": m.aud,
            "exp": now + m.exp_offset,
            "iat": now - 10,
            "nonce": if m.wrong_nonce { "not-the-nonce" } else { issued.nonce.as_str() },
            "groups": m.groups,
            "email": "user@example.com",
        }));
        Json(json!({
            "access_token": "at", "token_type": "Bearer", "expires_in": 300, "id_token": id_token,
        }))
        .into_response()
    }

    struct Harness {
        fake: Arc<Fake>,
        app: String,
        auth: Arc<Auth>,
        oidc: Arc<Oidc>,
        http: reqwest::Client,
    }

    struct Reply {
        status: StatusCode,
        headers: HeaderMap,
        body: String,
    }

    impl Reply {
        fn set_cookie(&self, name: &str) -> Option<String> {
            self.headers
                .get_all(header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .find(|c| c.starts_with(&format!("{name}=")))
                .map(str::to_string)
        }

        fn location(&self) -> String {
            self.headers[header::LOCATION].to_str().unwrap().to_string()
        }
    }

    async fn harness(alg: Alg, allowed: &[&str]) -> Harness {
        let fake = fake_provider(alg).await;
        let auth = Arc::new(Auth::new(
            Some("cluster-secret".into()),
            HostPolicy::new(&format!("https://{PUBLIC_HOST}"), &[], 3001),
        ));
        let oidc = Oidc::new(
            OidcConfig {
                issuer_url: fake.issuer.clone(),
                client_id: CLIENT_ID.into(),
                client_secret: CLIENT_SECRET.into(),
                allowed_groups: allowed.iter().map(|s| s.to_string()).collect(),
            },
            auth.clone(),
            format!("https://{PUBLIC_HOST}"),
        )
        .unwrap();
        let oidc = Arc::new(oidc);
        let app = serve(oidc.router()).await;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        Harness {
            fake,
            app,
            auth,
            oidc,
            http,
        }
    }

    impl Harness {
        /// As if the provider had been asked `age` ago.
        fn age_provider(&self, age: Duration) {
            let mut slot = self.oidc.provider.lock().unwrap();
            let p = slot.as_ref().expect("asked before");
            *slot = Some(Arc::new(Provider {
                metadata: p.metadata.clone(),
                end_session_endpoint: p.end_session_endpoint.clone(),
                fetched: Instant::now().checked_sub(age).unwrap(),
            }));
        }

        async fn get(&self, host: &str, path: &str, cookie: Option<&str>) -> Reply {
            let mut req = self
                .http
                .get(format!("{}{path}", self.app))
                .header(header::HOST, host);
            if let Some(c) = cookie {
                req = req.header(header::COOKIE, c);
            }
            let res = req.send().await.unwrap();
            Reply {
                status: res.status(),
                headers: res.headers().clone(),
                body: res.text().await.unwrap_or_default(),
            }
        }

        /// Starts a login: the provider URL and the binding cookie.
        async fn start(&self, return_to: &str) -> (String, String) {
            let enc = percent_encoding::utf8_percent_encode(
                return_to,
                percent_encoding::NON_ALPHANUMERIC,
            );
            let r = self
                .get(PUBLIC_HOST, &format!("{LOGIN_PATH}?return={enc}"), None)
                .await;
            assert_eq!(r.status, StatusCode::SEE_OTHER);
            let cookie = r.set_cookie(BINDING_COOKIE).unwrap();
            assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"));
            let value = cookie.split(';').next().unwrap().to_string();
            (r.location(), value)
        }

        async fn sign_in(&self, mode: Mode) -> Reply {
            let (authorize, binding) = self.start("/handoff/?sessions=1").await;
            let (code, state) = self.fake.approve(&authorize, mode);
            self.get(
                PUBLIC_HOST,
                &format!("{CALLBACK_PATH}?code={code}&state={state}"),
                Some(&binding),
            )
            .await
        }

        fn assert_signed_in(&self, r: &Reply) {
            assert_eq!(r.status, StatusCode::OK, "{}", r.body);
            let cookie = r.set_cookie(auth::COOKIE).expect("bd_auth cookie");
            let token = cookie.split(';').next().unwrap().split_once('=').unwrap().1;
            assert!(self.auth.verify_token(token, auth::now()));
            assert!(cookie.contains("Secure") && cookie.contains("SameSite=Strict"));
            assert!(r.set_cookie(BINDING_COOKIE).unwrap().contains("Max-Age=0"));
            // Back to the page that asked, by navigation (see the module docs).
            assert!(r.body.contains("url=/handoff/?sessions=1\""), "{}", r.body);
        }

        fn assert_refused(&self, r: &Reply) {
            assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
            assert!(r.set_cookie(auth::COOKIE).is_none());
        }
    }

    #[tokio::test]
    async fn sign_in_succeeds_with_es256_and_an_allowed_group() {
        let h = harness(Alg::Es256, &["admins"]).await;
        let r = h.sign_in(Mode::ok()).await;
        h.assert_signed_in(&r);
    }

    #[tokio::test]
    async fn the_first_sign_in_after_a_key_rotation_succeeds() {
        use p256::elliptic_curve::Generate as _;
        let h = harness(Alg::Es256, &["admins"]).await;
        h.assert_signed_in(&h.sign_in(Mode::ok()).await);
        *h.fake.key.lock().unwrap() = Key::Es(p256::ecdsa::SigningKey::generate());
        h.age_provider(Duration::from_secs(31));
        // The provider takes each code once (`token`).
        h.assert_signed_in(&h.sign_in(Mode::ok()).await);
    }

    #[tokio::test]
    async fn logins_do_not_queue_behind_a_slow_provider() {
        let h = harness(Alg::Es256, &["admins"]).await;
        h.start("/").await;
        h.age_provider(PROVIDER_TTL);
        // Somebody is asking the provider, which does not answer.
        let asking = h.oidc.refresh.lock().await;
        tokio::time::timeout(Duration::from_secs(5), h.start("/"))
            .await
            .expect("uses what is known");
        // Nothing known: they wait, and share the failure.
        *h.oidc.provider.lock().unwrap() = None;
        let waiting = {
            let oidc = h.oidc.clone();
            tokio::spawn(async move { oidc.provider(false).await.err() })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished());
        let mut asking = asking;
        *asking = Some((Instant::now(), "down".into()));
        drop(asking);
        assert_eq!(waiting.await.unwrap().as_deref(), Some("down"));
        // An old failure does not count.
        assert!(h.oidc.provider(false).await.is_ok());
    }

    #[tokio::test]
    async fn sign_in_succeeds_with_rs256() {
        let h = harness(Alg::Rs256, &["admins@id.example.com"]).await;
        let r = h.sign_in(Mode::ok()).await;
        h.assert_signed_in(&r);
    }

    #[tokio::test]
    async fn without_allowed_groups_any_user_signs_in() {
        let h = harness(Alg::Es256, &[]).await;
        let (authorize, binding) = h.start("/").await;
        // No groups_name scope is asked for, and no groups are needed.
        assert!(!authorize.contains("groups_name"));
        let url = url::Url::parse(&authorize).unwrap();
        let q: HashMap<_, _> = url.query_pairs().into_owned().collect();
        let code = "code-x".to_string();
        h.fake.codes.lock().unwrap().insert(
            code.clone(),
            Issued {
                nonce: q["nonce"].clone(),
                challenge: q["code_challenge"].clone(),
                redirect_uri: q["redirect_uri"].clone(),
                mode: Mode {
                    groups: vec![],
                    ..Mode::ok()
                },
            },
        );
        let r = h
            .get(
                PUBLIC_HOST,
                &format!("{CALLBACK_PATH}?code={code}&state={}", q["state"]),
                Some(&binding),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        assert!(r.set_cookie(auth::COOKIE).is_some());
    }

    #[tokio::test]
    async fn a_token_with_the_wrong_nonce_is_refused() {
        let h = harness(Alg::Es256, &["admins"]).await;
        let r = h
            .sign_in(Mode {
                wrong_nonce: true,
                ..Mode::ok()
            })
            .await;
        h.assert_refused(&r);
    }

    #[tokio::test]
    async fn a_token_for_another_audience_is_refused() {
        let h = harness(Alg::Es256, &["admins"]).await;
        let r = h
            .sign_in(Mode {
                aud: "someone-else",
                ..Mode::ok()
            })
            .await;
        h.assert_refused(&r);
    }

    #[tokio::test]
    async fn an_expired_token_is_refused() {
        let h = harness(Alg::Es256, &["admins"]).await;
        let r = h
            .sign_in(Mode {
                exp_offset: -3600,
                ..Mode::ok()
            })
            .await;
        h.assert_refused(&r);
    }

    #[tokio::test]
    async fn a_user_outside_the_allowed_groups_is_refused() {
        let h = harness(Alg::Es256, &["admins"]).await;
        let r = h
            .sign_in(Mode {
                groups: vec!["users@id.example.com", "administrators"],
                ..Mode::ok()
            })
            .await;
        h.assert_refused(&r);
        let r = h
            .sign_in(Mode {
                groups: vec![],
                ..Mode::ok()
            })
            .await;
        h.assert_refused(&r);
    }

    #[tokio::test]
    async fn a_login_cannot_be_replayed_or_finished_by_another_browser() {
        let h = harness(Alg::Es256, &["admins"]).await;
        // Without the binding cookie of the browser that started it.
        let (authorize, binding) = h.start("/").await;
        let (code, state) = h.fake.approve(&authorize, Mode::ok());
        let path = format!("{CALLBACK_PATH}?code={code}&state={state}");
        let r = h.get(PUBLIC_HOST, &path, Some("bd_oidc=guess")).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        // The state was used up by the failed attempt.
        let r = h.get(PUBLIC_HOST, &path, Some(&binding)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        // An unknown state, and no state at all.
        let r = h
            .get(
                PUBLIC_HOST,
                &format!("{CALLBACK_PATH}?code=x&state=nope"),
                Some(&binding),
            )
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        let r = h.get(PUBLIC_HOST, CALLBACK_PATH, None).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        // A used code is not accepted a second time.
        let (authorize, binding) = h.start("/").await;
        let (code, state) = h.fake.approve(&authorize, Mode::ok());
        let path = format!("{CALLBACK_PATH}?code={code}&state={state}");
        assert_eq!(
            h.get(PUBLIC_HOST, &path, Some(&binding)).await.status,
            StatusCode::OK
        );
        assert_eq!(
            h.get(PUBLIC_HOST, &path, Some(&binding)).await.status,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn the_provider_refusing_the_sign_in_gives_no_cookie() {
        let h = harness(Alg::Es256, &["admins"]).await;
        let (authorize, binding) = h.start("/").await;
        let state = url::Url::parse(&authorize)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        let r = h
            .get(
                PUBLIC_HOST,
                &format!("{CALLBACK_PATH}?error=access_denied&state={state}"),
                Some(&binding),
            )
            .await;
        h.assert_refused(&r);
    }

    #[tokio::test]
    async fn the_redirect_uri_follows_the_host_that_is_allowed() {
        let h = harness(Alg::Es256, &["admins"]).await;
        let (authorize, _) = h.start("/").await;
        let url = url::Url::parse(&authorize).unwrap();
        let q: HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(
            q["redirect_uri"],
            format!("https://{PUBLIC_HOST}{CALLBACK_PATH}")
        );
        // A host the node does not answer to cannot start a login.
        let r = h.get("evil.example.com", LOGIN_PATH, None).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        assert!(r.headers.get(header::LOCATION).is_none());
    }

    #[tokio::test]
    async fn a_proxy_that_rewrites_host_still_gets_the_public_redirect_uri() {
        let h = harness(Alg::Es256, &["admins"]).await;
        // Host is rewritten to a name the node answers to (loopback here),
        // the browser's name arrives in X-Forwarded-Host.
        let mesh = "localhost:3001".to_string();
        let res = h
            .http
            .get(format!("{}{LOGIN_PATH}", h.app))
            .header(header::HOST, &mesh)
            .header("x-forwarded-host", PUBLIC_HOST)
            .header("x-forwarded-proto", "https")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::SEE_OTHER);
        let binding = res.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let location = res.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .to_string();
        let q: HashMap<_, _> = url::Url::parse(&location)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        assert_eq!(
            q["redirect_uri"],
            format!("https://{PUBLIC_HOST}{CALLBACK_PATH}")
        );
        // The callback computes the same URI from the same headers.
        let (code, state) = h.fake.approve(&location, Mode::ok());
        let res = h
            .http
            .get(format!(
                "{}{CALLBACK_PATH}?code={code}&state={state}",
                h.app
            ))
            .header(header::HOST, &mesh)
            .header("x-forwarded-host", PUBLIC_HOST)
            .header("x-forwarded-proto", "https")
            .header(header::COOKIE, binding)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        // A forwarded host the node rejects is ignored: Host decides.
        let res = h
            .http
            .get(format!("{}{LOGIN_PATH}", h.app))
            .header(header::HOST, PUBLIC_HOST)
            .header("x-forwarded-host", "evil.example.com")
            .send()
            .await
            .unwrap();
        let q: HashMap<_, _> = url::Url::parse(res.headers()[header::LOCATION].to_str().unwrap())
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        assert_eq!(
            q["redirect_uri"],
            format!("https://{PUBLIC_HOST}{CALLBACK_PATH}")
        );
    }

    #[tokio::test]
    async fn an_open_redirect_in_the_return_path_is_ignored() {
        let h = harness(Alg::Es256, &["admins"]).await;
        let (authorize, binding) = h.start("https://evil.example/").await;
        let (code, state) = h.fake.approve(&authorize, Mode::ok());
        let r = h
            .get(
                PUBLIC_HOST,
                &format!("{CALLBACK_PATH}?code={code}&state={state}"),
                Some(&binding),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(r.body.contains("url=/\""), "{}", r.body);
        assert!(!r.body.contains("evil"));
    }

    #[tokio::test]
    async fn a_signed_in_browser_skips_the_provider_and_logout_clears_the_cookie() {
        let h = harness(Alg::Es256, &["admins"]).await;
        let (token, _) = h.auth.issue(auth::now()).unwrap();
        let cookie = format!("{}={token}", auth::COOKIE);
        let r = h
            .get(
                PUBLIC_HOST,
                &format!("{LOGIN_PATH}?return=%2Fhandoff%2F"),
                Some(&cookie),
            )
            .await;
        assert_eq!(
            (r.status, r.location().as_str()),
            (StatusCode::SEE_OTHER, "/handoff/")
        );
        let r = h.get(PUBLIC_HOST, LOGOUT_PATH, Some(&cookie)).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER);
        assert!(r
            .location()
            .starts_with(&format!("{}/logout?client_id={CLIENT_ID}", h.fake.issuer)));
        assert!(r.set_cookie(auth::COOKIE).unwrap().contains("Max-Age=0"));
    }

    #[test]
    fn the_login_redirect_carries_the_page_to_return_to() {
        let auth = Arc::new(Auth::new(
            Some("x".into()),
            HostPolicy::new("https://bd.example.com", &[], 3001),
        ));
        let oidc = Oidc::new(
            OidcConfig {
                issuer_url: "https://id.example.com".into(),
                client_id: "bd".into(),
                client_secret: "s".into(),
                allowed_groups: vec![],
            },
            auth,
            "https://bd.example.com".into(),
        )
        .unwrap();
        let r = oidc.login_redirect("/handoff/?sessions=1");
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            r.headers()[header::LOCATION],
            "/auth/oidc/login?return=%2Fhandoff%2F%3Fsessions%3D1"
        );
    }
}
