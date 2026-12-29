//! Passkey sign-ins for AI agents: `POST /api/sessions/{id}/agent-passkey`.
//!
//! The live view's passkey dialog needs a person. An agent (`browser-daemon
//! mcp`, tool `browser_passkey`) arms a Chromium session instead: for a while,
//! every `navigator.credentials.get()` of every page and frame of the session,
//! on one of the sites it was armed for, is signed by the secret agent
//! (`rbw passkey assert`, as for the live view) and answered in the page. Nothing
//! is armed on one page, so sign-ins that hop across origins or ask the moment a
//! page loads (Microsoft's `login.microsoft.com/common/bridge/fido`) work.
//!
//! The origin and site come from the browser's own target list, never from page
//! script; rbw refuses an origin outside the passkey's relying party as well.
//! Registration (`navigator.credentials.create()`) is a separate arming that names
//! one vault entry and one site (`browser_passkey_create`): the secret agent then
//! creates the passkey in that entry (`rbw passkey create`) and answers the page.
//! It is one-shot by default and lapses with its time; the agent is told only
//! non-secret metadata (entry, site, a hash of the credential id).
//!
//! Autofill (conditional) requests are left to the browser. A request the vault
//! cannot answer falls back to the browser's own `get()`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::passkeys::{Broker, Signing, Status};
use crate::secrets;

/// Longest an agent may arm a session for at once.
pub const MAX_ARMED: Duration = Duration::from_secs(30 * 60);
/// How long a page waits for the vault before it asks the browser instead.
const PAGE_WAIT: Duration = Duration::from_secs(330);

const BINDING: &str = "__bdAgentPasskey";

/// Wraps `navigator.credentials.get()`: a WebAuthn request (not conditional)
/// goes to the binding, and the answer becomes a PublicKeyCredential. No
/// binding (disarmed) or no answer: the browser's own `get()`.
const HOOK: &str = r#"(() => {
  /*RBW_PASSKEY_SHIM*/
  const shim = globalThis.rbwPasskeyShim;
  delete globalThis.rbwPasskeyShim;
  const c = navigator.credentials;
  if (!c || c.__bdAgentHooked) return;
  Object.defineProperty(c, "__bdAgentHooked", { value: true });
  const get = c.get.bind(c), create = c.create.bind(c), waiting = new Map();
  const b64url = (b) => btoa(String.fromCharCode(...new Uint8Array(b.buffer ? b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength) : b))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  // The vault is a platform authenticator with user verification: say so, or sites
  // such as GitHub warn of "partial passkey support" in a browser without one.
  if (globalThis.PublicKeyCredential) shim.patchPlatformAuthenticator(async () => true);
  globalThis.__bdAgentPasskeyAnswer = (id, answer) => { const go = waiting.get(id); waiting.delete(id); go?.(answer); };
  c.get = function (opts) {
    const pk = opts && opts.publicKey;
    if (!pk || opts.mediation === "conditional" || typeof globalThis.__bdAgentPasskey !== "function") return get(opts);
    const id = Math.random().toString(36).slice(2);
    let req;
    try { req = { id, rpId: pk.rpId || location.hostname, challenge: b64url(pk.challenge), allow: (pk.allowCredentials || []).map((x) => b64url(x.id)) }; } catch { return get(opts); }
    return new Promise((go) => {
      waiting.set(id, go);
      setTimeout(() => globalThis.__bdAgentPasskeyAnswer(id, null), PAGE_WAIT_MS);
      try { globalThis.__bdAgentPasskey(JSON.stringify(req)); } catch { globalThis.__bdAgentPasskeyAnswer(id, null); }
    }).then((answer) => answer ? shim.credential(answer, "get") : get(opts));
  };
  // A registration is answered only while the node is armed for it (an entry and
  // a site named by the agent); otherwise the browser's own create().
  c.create = function (opts) {
    const pk = opts && opts.publicKey;
    if (!pk || typeof globalThis.__bdAgentPasskey !== "function") return create(opts);
    const id = Math.random().toString(36).slice(2);
    let req;
    try {
      const sel = pk.authenticatorSelection || {};
      req = { id, kind: "create", rpId: (pk.rp && pk.rp.id) || location.hostname, options: {
        rp: { id: pk.rp && pk.rp.id, name: pk.rp && pk.rp.name },
        user: { id: b64url(pk.user.id), name: pk.user.name, displayName: pk.user.displayName },
        challenge: b64url(pk.challenge),
        pubKeyCredParams: (pk.pubKeyCredParams || []).map((x) => ({ type: x.type, alg: x.alg })),
        excludeCredentials: (pk.excludeCredentials || []).map((x) => ({ type: x.type, id: b64url(x.id) })),
        authenticatorSelection: { authenticatorAttachment: sel.authenticatorAttachment, residentKey: sel.residentKey, requireResidentKey: sel.requireResidentKey, userVerification: sel.userVerification },
        extensions: { enforceCredentialProtectionPolicy: !!(pk.extensions && pk.extensions.enforceCredentialProtectionPolicy) },
        attestation: pk.attestation,
      } };
    } catch { return create(opts); }
    return new Promise((go) => {
      waiting.set(id, go);
      setTimeout(() => globalThis.__bdAgentPasskeyAnswer(id, null), PAGE_WAIT_MS);
      try { globalThis.__bdAgentPasskey(JSON.stringify(req)); } catch { globalThis.__bdAgentPasskeyAnswer(id, null); }
    }).then((answer) => {
      if (!answer) return create(opts);
      if (answer.error) throw new DOMException(answer.error, "NotAllowedError");
      return shim.credential(answer, "create");
    });
  };
})()"#;

fn hook() -> String {
    HOOK.replace(
        "/*RBW_PASSKEY_SHIM*/",
        include_str!("../vendor/rbw/passkey-shim.js"),
    )
    .replace("PAGE_WAIT_MS", &PAGE_WAIT.as_millis().to_string())
}

/// Whether `rp_id` is one of `sites` (or a subdomain of one); `*` allows any.
pub fn site_allowed(sites: &[String], rp_id: &str) -> bool {
    sites
        .iter()
        .any(|s| s == "*" || rp_id == s || rp_id.ends_with(&format!(".{s}")))
}

/// What one session is armed for.
struct Armed {
    sites: Vec<String>,
    until: Instant,
    /// Which passkey signs when a site has several: a vault entry's name or id,
    /// or its username.
    account: Option<String>,
    /// How the last sign-in went: the site it was for, or why it failed.
    last_sign: Option<Result<String, String>>,
    /// The registration the session is armed for, if any.
    create: Option<CreateArm>,
    /// How the last registration went.
    last_create: Option<CreateOutcome>,
    /// Bumped on every arm, so an ended watcher does not drop a newer one.
    generation: u64,
}

/// One registration an agent armed a session for: a vault entry and a site.
#[derive(Clone, Debug)]
pub struct CreateArm {
    /// The vault login (id or name) that receives the passkey.
    pub entry: String,
    /// The site (relying party, with its subdomains) it is for.
    pub site: String,
    pub until: Instant,
    /// May replace the entry's existing passkey for the site.
    pub replace: bool,
    /// Lapses after one successful registration.
    pub once: bool,
    /// A registration is running.
    busy: bool,
}

impl CreateArm {
    pub fn new(entry: String, site: String, until: Instant, replace: bool, once: bool) -> Self {
        Self {
            entry,
            site,
            until,
            replace,
            once,
            busy: false,
        }
    }
}

/// What a registration came to: no secrets, only what the agent may know.
#[derive(Clone, Debug, PartialEq)]
pub struct CreateOutcome {
    pub ok: bool,
    pub entry: String,
    pub rp_id: String,
    /// The first bytes of the SHA-256 of the credential id (hex), to tell passkeys apart.
    pub credential_id_hash: Option<String>,
    pub error: Option<String>,
}

/// A short hash of a credential id (base64url), for reports.
pub fn credential_id_hash(id: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(id.as_bytes())[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The armed sessions of this node and their watchers.
#[derive(Default)]
pub struct Watchers {
    armed: Mutex<HashMap<Uuid, Armed>>,
    generation: AtomicU64,
}

impl Watchers {
    /// Arms `session` for `sites` until `until`, or disarms it (`sites` empty).
    /// The hook itself stays on the session either way: only signing is armed.
    /// Starts a watcher on the browser at `browser_ws` unless one runs already.
    pub fn arm(
        self: &Arc<Self>,
        broker: Arc<Broker>,
        session: Uuid,
        browser_ws: String,
        sites: Vec<String>,
        account: Option<String>,
        until: Instant,
    ) {
        {
            let mut armed = self.armed.lock().unwrap();
            if let Some(a) = armed.get_mut(&session) {
                a.until = if sites.is_empty() {
                    Instant::now()
                } else {
                    until
                };
                a.sites = sites;
                a.account = account;
                a.last_sign = None;
                return;
            }
            if sites.is_empty() {
                return;
            }
        }
        self.start(broker, session, browser_ws, sites, until);
        if let Some(a) = self.armed.lock().unwrap().get_mut(&session) {
            a.account = account;
        }
    }

    /// What the sign-ins of `session` are up to: armed (sites, account, seconds
    /// left) and how the last one went.
    pub fn sign_state(&self, session: Uuid) -> Value {
        let armed = self.armed.lock().unwrap();
        let Some(a) = armed.get(&session) else {
            return json!({ "armed": false });
        };
        let left = a.until.saturating_duration_since(Instant::now()).as_secs();
        let live = left > 0 && !a.sites.is_empty();
        let mut state = json!({ "armed": live });
        if live {
            state["sites"] = json!(a.sites);
            state["account"] = json!(a.account);
            state["seconds_left"] = json!(left);
        }
        match &a.last_sign {
            Some(Ok(rp_id)) => state["last"] = json!({ "ok": true, "rp_id": rp_id }),
            Some(Err(e)) => state["last"] = json!({ "ok": false, "error": e }),
            None => {}
        }
        state
    }

    fn account(&self, session: Uuid) -> Option<String> {
        self.armed.lock().unwrap().get(&session)?.account.clone()
    }

    fn finish_sign(&self, session: Uuid, outcome: Result<String, String>) {
        if let Some(a) = self.armed.lock().unwrap().get_mut(&session) {
            a.last_sign = Some(outcome);
        }
    }

    /// Puts the hook on every page of `session` for its whole life, so sites see
    /// a platform authenticator before anyone asks to sign in. Signing stays
    /// refused until `arm`.
    pub fn hook(self: &Arc<Self>, broker: Arc<Broker>, session: Uuid, browser_ws: String) {
        if self.armed.lock().unwrap().contains_key(&session) {
            return;
        }
        self.start(broker, session, browser_ws, Vec::new(), Instant::now());
    }

    fn start(
        self: &Arc<Self>,
        broker: Arc<Broker>,
        session: Uuid,
        browser_ws: String,
        sites: Vec<String>,
        until: Instant,
    ) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst);
        self.armed.lock().unwrap().insert(
            session,
            Armed {
                sites,
                until,
                account: None,
                last_sign: None,
                create: None,
                last_create: None,
                generation,
            },
        );
        let me = self.clone();
        tokio::spawn(async move {
            if let Err(e) = me.watch(&broker, session, &browser_ws).await {
                debug!(session_id = %session, "Passkey hook stopped: {e}");
            }
            let mut armed = me.armed.lock().unwrap();
            if armed
                .get(&session)
                .is_some_and(|a| a.generation == generation)
            {
                armed.remove(&session);
            }
        });
    }

    /// Arms `session` for one registration (see `CreateArm`), starting the hook
    /// when the session has none. Replaces an earlier one.
    pub fn arm_create(
        self: &Arc<Self>,
        broker: Arc<Broker>,
        session: Uuid,
        browser_ws: String,
        arm: CreateArm,
    ) {
        if !self.hooked(session) {
            self.start(broker, session, browser_ws, Vec::new(), Instant::now());
        }
        if let Some(a) = self.armed.lock().unwrap().get_mut(&session) {
            a.create = Some(arm);
            a.last_create = None;
        }
    }

    /// Disarms the registration of `session`.
    pub fn disarm_create(&self, session: Uuid) {
        if let Some(a) = self.armed.lock().unwrap().get_mut(&session) {
            a.create = None;
        }
    }

    /// What the registration of `session` is up to: armed (entry, site, seconds
    /// left) and how the last one went.
    pub fn create_state(&self, session: Uuid) -> Value {
        let armed = self.armed.lock().unwrap();
        let Some(a) = armed.get(&session) else {
            return json!({ "armed": false });
        };
        let live = a.create.as_ref().filter(|c| c.until > Instant::now());
        let mut state = json!({ "armed": live.is_some() });
        if let Some(c) = live {
            state["entry"] = json!(c.entry);
            state["site"] = json!(c.site);
            state["seconds_left"] =
                json!(c.until.saturating_duration_since(Instant::now()).as_secs());
            state["busy"] = json!(c.busy);
        }
        if let Some(l) = &a.last_create {
            state["last"] = json!({
                "ok": l.ok,
                "entry": l.entry,
                "rp_id": l.rp_id,
                "credential_id_hash": l.credential_id_hash,
                "error": l.error,
            });
        }
        state
    }

    /// Whether `session` is armed for sign-ins and for a registration on
    /// `rp_id` right now: the live view then leaves such a request to the agent.
    pub fn armed_for(&self, session: Uuid, rp_id: &str) -> (bool, bool) {
        let armed = self.armed.lock().unwrap();
        let Some(a) = armed.get(&session) else {
            return (false, false);
        };
        let now = Instant::now();
        let get = a.until > now && site_allowed(&a.sites, rp_id);
        let create = a
            .create
            .as_ref()
            .is_some_and(|c| c.until > now && site_allowed(std::slice::from_ref(&c.site), rp_id));
        (get, create)
    }

    /// Claims the registration for a request of `rp_id`: the arm, when the
    /// session is armed for that site and none runs; `Ok(None)` when it is not
    /// armed for it (the browser's own prompt then).
    fn take_create(&self, session: Uuid, rp_id: &str) -> Result<Option<CreateArm>, String> {
        let mut armed = self.armed.lock().unwrap();
        let Some(c) = armed
            .get_mut(&session)
            .and_then(|a| a.create.as_mut())
            .filter(|c| {
                c.until > Instant::now() && site_allowed(std::slice::from_ref(&c.site), rp_id)
            })
        else {
            return Ok(None);
        };
        if c.busy {
            return Err("A passkey is being created already".into());
        }
        c.busy = true;
        Ok(Some(c.clone()))
    }

    /// Ends a claimed registration; a successful one-shot arm lapses.
    fn finish_create(&self, session: Uuid, outcome: CreateOutcome) {
        let mut armed = self.armed.lock().unwrap();
        let Some(a) = armed.get_mut(&session) else {
            return;
        };
        if outcome.ok && a.create.as_ref().is_some_and(|c| c.once) {
            a.create = None;
        } else if let Some(c) = a.create.as_mut() {
            c.busy = false;
        }
        a.last_create = Some(outcome);
    }

    /// Whether `session` has the hook.
    fn hooked(&self, session: Uuid) -> bool {
        self.armed.lock().unwrap().contains_key(&session)
    }

    /// The sites `session` may sign in to now (none: not armed, or expired).
    fn sites(&self, session: Uuid) -> Vec<String> {
        let armed = self.armed.lock().unwrap();
        armed
            .get(&session)
            .filter(|a| a.until > Instant::now())
            .map(|a| a.sites.clone())
            .unwrap_or_default()
    }

    async fn watch(
        self: &Arc<Self>,
        broker: &Arc<Broker>,
        session: Uuid,
        browser_ws: &str,
    ) -> Result<(), String> {
        let (ws, _) = tokio_tungstenite::connect_async(browser_ws)
            .await
            .map_err(|e| format!("Could not reach the browser: {e}"))?;
        let (mut sink, mut stream) = ws.split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                if sink
                    .send(Message::Text(msg.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        let cdp = Arc::new(Conn {
            out,
            next: AtomicU64::new(1),
        });
        // CDP session id -> target id, target id -> address (from the browser).
        let mut sessions: HashMap<String, String> = HashMap::new();
        let urls: Arc<Mutex<HashMap<String, String>>> = Arc::default();

        cdp.send(
            "Target.setDiscoverTargets",
            json!({ "discover": true }),
            None,
        );
        cdp.send(
            "Target.setAutoAttach",
            json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }),
            None,
        );
        debug!(session_id = %session, "Passkey hook started");
        // Runs as long as the session has the hook; the browser going away ends it.
        while self.hooked(session) {
            let left = Duration::from_secs(30);
            let msg = match tokio::time::timeout(left, stream.next()).await {
                Err(_) => continue, // nothing to do: look at the state again
                Ok(None) => return Err("The browser went away".into()),
                Ok(Some(Err(e))) => return Err(e.to_string()),
                Ok(Some(Ok(Message::Text(t)))) => t,
                Ok(Some(Ok(_))) => continue,
            };
            let Ok(v) = serde_json::from_str::<Value>(&msg) else {
                continue;
            };
            if v["id"].is_u64() {
                if let Some(message) = v["error"]["message"].as_str() {
                    debug!("Agent passkey hook CDP error: {message}");
                }
                continue;
            }
            let cdp_session = v["sessionId"].as_str().map(str::to_string);
            let params = &v["params"];
            match v["method"].as_str().unwrap_or_default() {
                "Target.attachedToTarget" => {
                    let child = params["sessionId"].as_str().unwrap_or_default().to_string();
                    let info = &params["targetInfo"];
                    let target = info["targetId"].as_str().unwrap_or_default().to_string();
                    if matches!(info["type"].as_str(), Some("page" | "iframe")) {
                        urls.lock().unwrap().insert(
                            target.clone(),
                            info["url"].as_str().unwrap_or_default().into(),
                        );
                        sessions.insert(child.clone(), target);
                        cdp.setup(&child);
                    } else {
                        cdp.send("Runtime.runIfWaitingForDebugger", json!({}), Some(&child));
                    }
                }
                "Target.targetInfoChanged" => {
                    let info = &params["targetInfo"];
                    if let (Some(t), Some(u)) = (info["targetId"].as_str(), info["url"].as_str()) {
                        urls.lock().unwrap().insert(t.into(), u.into());
                    }
                }
                "Target.detachedFromTarget" => {
                    if let Some(s) = params["sessionId"].as_str() {
                        sessions.remove(s);
                    }
                }
                "Runtime.bindingCalled" if params["name"] == BINDING => {
                    // Disarmed meanwhile: answered all the same (no), so the
                    // page asks the browser instead of waiting.
                    let sites = self.sites(session);
                    let Some(cdp_session) = cdp_session else {
                        continue;
                    };
                    let Some(target) = sessions.get(&cdp_session).cloned() else {
                        continue;
                    };
                    let url = urls
                        .lock()
                        .unwrap()
                        .get(&target)
                        .cloned()
                        .unwrap_or_default();
                    let payload = params["payload"].as_str().unwrap_or_default().to_string();
                    let (cdp, broker) = (cdp.clone(), broker.clone());
                    let watchers = self.clone();
                    tokio::spawn(async move {
                        let creating = serde_json::from_str::<Value>(&payload)
                            .is_ok_and(|p| p["kind"] == "create");
                        let signed = if creating {
                            create(&watchers, &broker, session, &target, &url, &payload).await
                        } else {
                            let account = watchers.account(session);
                            let signed =
                                sign(&broker, &target, &url, &payload, &sites, account).await;
                            if !sites.is_empty() {
                                watchers.finish_sign(
                                    session,
                                    match &signed {
                                        Ok((_, (_, rp_id))) => Ok(rp_id.clone()),
                                        Err((_, e)) => Err(e.clone()),
                                    },
                                );
                            }
                            signed.map(|(id, (answer, _))| (id, answer))
                        };
                        let (id, answer) = match signed {
                            Ok((id, answer)) => (id, answer),
                            Err((id, e)) => {
                                if sites.is_empty() {
                                    debug!(session_id = %session, "Passkey request left to the browser: {e}");
                                } else {
                                    warn!(session_id = %session, "Agent passkey not signed: {e}");
                                }
                                (id, Value::Null)
                            }
                        };
                        let Some(id) = id else { return };
                        let expr = format!(
                            "globalThis.__bdAgentPasskeyAnswer?.({}, {})",
                            json!(id),
                            answer
                        );
                        cdp.send(
                            "Runtime.evaluate",
                            json!({ "expression": expr }),
                            Some(&cdp_session),
                        );
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// A page's request id with its assertion and the site that is for, or the id
/// (when it could be read) and why there is none.
type Signed = Result<(Option<String>, (Value, String)), (Option<String>, String)>;

/// Has the secret agent sign one page request. Gives the page's request id and
/// the assertion with the site it is for, or the request id (when it could be
/// read) and why not.
async fn sign(
    broker: &Broker,
    target: &str,
    url: &str,
    payload: &str,
    sites: &[String],
    account: Option<String>,
) -> Signed {
    let req: Value =
        serde_json::from_str(payload).map_err(|_| (None, "Unreadable request".to_string()))?;
    let id = req["id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(str::to_string);
    let fail = |e: &str| (id.clone(), e.to_string());
    if id.is_none() {
        return Err(fail("Unreadable request id"));
    }
    let page = url::Url::parse(url)
        .ok()
        .filter(|u| {
            u.scheme() == "https" || (u.scheme() == "http" && u.host_str() == Some("localhost"))
        })
        .ok_or_else(|| fail("The page has no secure web origin"))?;
    let host = page.host_str().unwrap_or_default();
    let rp_id = req["rpId"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if !secrets::rp_id_valid_for(host, &rp_id) {
        return Err(fail(&format!(
            "{host} may not ask for a passkey of {rp_id}"
        )));
    }
    if !site_allowed(sites, &rp_id) {
        return Err(fail(&format!("Not armed for {rp_id}")));
    }
    let plain = |s: &str| {
        !s.is_empty()
            && s.len() <= secrets::MAX_WEBAUTHN_B64URL
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    let challenge = req["challenge"]
        .as_str()
        .filter(|s| plain(s))
        .ok_or_else(|| fail("Bad challenge"))?;
    let allow: Vec<String> = req["allow"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| plain(s))
        .map(str::to_string)
        .collect();
    let request = broker
        .start(
            target.to_string(),
            rp_id.clone(),
            "assert",
            account,
            Signing {
                origin: Some(page.origin().ascii_serialization()),
                challenge: Some(challenge.to_string()),
                allow,
                ..Signing::default()
            },
        )
        .map_err(|e| fail(&e))?;
    info!(rp_id = %rp_id, "Agent passkey sign-in sent to the secret agent");
    match wait_for(broker, request).await {
        Ok(answer) => Ok((id, (answer, rp_id))),
        Err(e) => Err(fail(&e)),
    }
}

/// Waits for the secret agent's answer to `request`.
async fn wait_for(broker: &Broker, request: Uuid) -> Result<Value, String> {
    let deadline = Instant::now() + PAGE_WAIT;
    while Instant::now() < deadline {
        match broker.status(request) {
            Some(Status::Ready { info: Some(answer) }) => return Ok(answer),
            Some(Status::Ready { info: None }) => {
                return Err("The secret agent sent no answer".into())
            }
            Some(Status::Failed { error }) => return Err(error),
            Some(Status::Pending { .. }) => tokio::time::sleep(Duration::from_millis(300)).await,
            None => return Err("The request was forgotten".into()),
        }
    }
    Err("The secret agent did not answer".into())
}

/// Has the secret agent create the passkey the page asks for, in the entry the
/// agent armed the session with. Gives the request id and the registration
/// response, `{"error": ...}` when it was refused or failed (the page's create()
/// then fails), or Null when the session is not armed for the site (the browser's
/// own create() then).
async fn create(
    watchers: &Watchers,
    broker: &Broker,
    session: Uuid,
    target: &str,
    url: &str,
    payload: &str,
) -> Result<(Option<String>, Value), (Option<String>, String)> {
    let req: Value =
        serde_json::from_str(payload).map_err(|_| (None, "Unreadable request".to_string()))?;
    let id = req["id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(str::to_string);
    let fail = |e: &str| (id.clone(), e.to_string());
    if id.is_none() {
        return Err(fail("Unreadable request id"));
    }
    let rp_id = req["rpId"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let Some(arm) = watchers
        .take_create(session, &rp_id)
        .map_err(|e| fail(&e))?
    else {
        // Not armed for this: the browser's own prompt, as before.
        return Ok((id, Value::Null));
    };
    let done = |result: Result<Value, String>| match result {
        Ok(answer) => {
            let hash = answer["id"].as_str().map(credential_id_hash);
            watchers.finish_create(
                session,
                CreateOutcome {
                    ok: true,
                    entry: arm.entry.clone(),
                    rp_id: rp_id.clone(),
                    credential_id_hash: hash,
                    error: None,
                },
            );
            Ok((id.clone(), answer))
        }
        Err(e) => {
            watchers.finish_create(
                session,
                CreateOutcome {
                    ok: false,
                    entry: arm.entry.clone(),
                    rp_id: rp_id.clone(),
                    credential_id_hash: None,
                    error: Some(e.clone()),
                },
            );
            // The page's create() fails with the reason instead of waiting for a
            // prompt nobody can answer.
            Ok((id.clone(), json!({ "error": e })))
        }
    };
    let checked = (|| -> Result<String, String> {
        let page = url::Url::parse(url)
            .ok()
            .filter(|u| {
                u.scheme() == "https" || (u.scheme() == "http" && u.host_str() == Some("localhost"))
            })
            .ok_or_else(|| "The page has no secure web origin".to_string())?;
        let host = page.host_str().unwrap_or_default();
        if !secrets::rp_id_valid_for(host, &rp_id) {
            return Err(format!("{host} may not ask for a passkey of {rp_id}"));
        }
        if !req["options"].is_object() || req["options"].to_string().len() > 64 * 1024 {
            return Err("Bad registration options".to_string());
        }
        Ok(page.origin().ascii_serialization())
    })();
    let origin = match checked {
        Ok(origin) => origin,
        Err(e) => return done(Err(e)),
    };
    let request = match broker.start(
        target.to_string(),
        rp_id.clone(),
        "create",
        Some(arm.entry.clone()),
        Signing {
            origin: Some(origin),
            options: Some(req["options"].clone()),
            replace: arm.replace,
            ..Signing::default()
        },
    ) {
        Ok(request) => request,
        Err(e) => return done(Err(e)),
    };
    info!(rp_id = %rp_id, "Agent passkey registration sent to the secret agent");
    done(wait_for(broker, request).await)
}

/// One CDP connection, written from several tasks.
struct Conn {
    out: mpsc::UnboundedSender<Value>,
    next: AtomicU64,
}

impl Conn {
    fn send(&self, method: &str, params: Value, session: Option<&str>) {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        let _ = self.out.send(msg);
    }

    /// Queues the hook before resuming a new page or frame. Chromium can hold
    /// replies to renderer commands until the paused target starts navigating.
    fn setup(&self, session: &str) {
        let steps = [
            ("Runtime.enable", json!({})), // bindings only fire once Runtime is enabled
            ("Runtime.addBinding", json!({ "name": BINDING })),
            ("Page.enable", json!({})),
            (
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": hook(), "runImmediately": true }),
            ),
            (
                "Target.setAutoAttach",
                json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }),
            ),
        ];
        for (method, params) in steps {
            self.send(method, params, Some(session));
        }
        self.send("Runtime.runIfWaitingForDebugger", json!({}), Some(session));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paused_target_is_resumed_without_waiting_for_replies() {
        let (out, mut messages) = mpsc::unbounded_channel();
        let cdp = Conn {
            out,
            next: AtomicU64::new(1),
        };

        cdp.setup("popup");

        for method in [
            "Runtime.enable",
            "Runtime.addBinding",
            "Page.enable",
            "Page.addScriptToEvaluateOnNewDocument",
            "Target.setAutoAttach",
            "Runtime.runIfWaitingForDebugger",
        ] {
            let message = messages.try_recv().unwrap();
            assert_eq!(message["sessionId"], "popup");
            assert_eq!(message["method"], method);
        }
    }

    #[test]
    fn a_hooked_session_signs_only_while_armed() {
        let w = Watchers::default();
        let id = Uuid::new_v4();
        assert!(!w.hooked(id));
        let entry = |sites: Vec<String>, until| Armed {
            sites,
            until,
            account: None,
            last_sign: None,
            create: None,
            last_create: None,
            generation: 0,
        };
        w.armed
            .lock()
            .unwrap()
            .insert(id, entry(Vec::new(), Instant::now()));
        assert!(w.hooked(id));
        assert!(w.sites(id).is_empty());
        w.armed.lock().unwrap().insert(
            id,
            entry(
                vec!["github.com".into()],
                Instant::now() + Duration::from_secs(60),
            ),
        );
        assert_eq!(w.sites(id), vec!["github.com".to_string()]);
        w.armed
            .lock()
            .unwrap()
            .insert(id, entry(vec!["github.com".into()], Instant::now()));
        assert!(w.hooked(id) && w.sites(id).is_empty());
    }

    #[test]
    fn an_agent_learns_how_its_sign_in_went() {
        let w = Watchers::default();
        let id = Uuid::new_v4();
        assert_eq!(w.sign_state(id), json!({ "armed": false }));
        w.armed.lock().unwrap().insert(
            id,
            Armed {
                sites: vec!["github.com".into()],
                until: Instant::now() + Duration::from_secs(60),
                account: Some("me".into()),
                last_sign: None,
                create: None,
                last_create: None,
                generation: 0,
            },
        );
        assert_eq!(w.account(id).as_deref(), Some("me"));
        let state = w.sign_state(id);
        assert_eq!(state["armed"], true);
        assert_eq!(state["account"], "me");
        assert!(state["last"].is_null());
        w.finish_sign(id, Err("several".into()));
        assert_eq!(
            w.sign_state(id)["last"],
            json!({ "ok": false, "error": "several" })
        );
        w.finish_sign(id, Ok("github.com".into()));
        assert_eq!(w.sign_state(id)["last"]["ok"], true);
    }

    #[test]
    fn the_live_view_learns_what_the_agent_is_armed_for() {
        let w = Watchers::default();
        let id = Uuid::new_v4();
        assert_eq!(w.armed_for(id, "github.com"), (false, false));
        let later = Instant::now() + Duration::from_secs(60);
        w.armed.lock().unwrap().insert(
            id,
            Armed {
                sites: vec!["github.com".into()],
                until: later,
                account: None,
                last_sign: None,
                create: Some(CreateArm::new(
                    "e".into(),
                    "example.org".into(),
                    later,
                    false,
                    true,
                )),
                last_create: None,
                generation: 0,
            },
        );
        assert_eq!(w.armed_for(id, "api.github.com"), (true, false));
        assert_eq!(w.armed_for(id, "example.org"), (false, true));
        assert_eq!(w.armed_for(id, "evil.test"), (false, false));
    }

    fn armed_for_creation(w: &Watchers, id: Uuid, once: bool, secs: u64) {
        w.armed.lock().unwrap().insert(
            id,
            Armed {
                sites: Vec::new(),
                until: Instant::now(),
                account: None,
                last_sign: None,
                create: Some(CreateArm::new(
                    "Google gplay".into(),
                    "google.com".into(),
                    Instant::now() + Duration::from_secs(secs),
                    false,
                    once,
                )),
                last_create: None,
                generation: 0,
            },
        );
    }

    #[test]
    fn a_registration_is_claimed_for_its_site_and_one_shot_lapses() {
        let w = Watchers::default();
        let id = Uuid::new_v4();
        // Not armed at all: the browser's own prompt.
        assert!(w.take_create(id, "google.com").unwrap().is_none());
        armed_for_creation(&w, id, true, 60);
        // Another site is left to the browser.
        assert!(w.take_create(id, "example.com").unwrap().is_none());
        assert!(w.take_create(id, "evilgoogle.com").unwrap().is_none());
        let arm = w.take_create(id, "accounts.google.com").unwrap().unwrap();
        assert_eq!(arm.entry, "Google gplay");
        // One at a time.
        assert!(w.take_create(id, "google.com").is_err());
        let outcome = |ok| CreateOutcome {
            ok,
            entry: arm.entry.clone(),
            rp_id: "google.com".into(),
            credential_id_hash: ok.then(|| credential_id_hash("AAEC")),
            error: (!ok).then(|| "no".to_string()),
        };
        // A failure keeps the arm for another try.
        w.finish_create(id, outcome(false));
        assert_eq!(w.create_state(id)["armed"], true);
        assert_eq!(w.create_state(id)["last"]["ok"], false);
        assert!(w.take_create(id, "google.com").unwrap().is_some());
        // Success of a one-shot arm ends it; the report stays.
        w.finish_create(id, outcome(true));
        assert!(w.take_create(id, "google.com").unwrap().is_none());
        let state = w.create_state(id);
        assert_eq!(state["armed"], false);
        assert_eq!(state["last"]["ok"], true);
        assert_eq!(
            state["last"]["credential_id_hash"],
            credential_id_hash("AAEC")
        );
        assert!(state.to_string().find("AAEC").is_none());
    }

    #[test]
    fn a_repeating_registration_arm_survives_success_and_lapses_with_time() {
        let w = Watchers::default();
        let id = Uuid::new_v4();
        armed_for_creation(&w, id, false, 60);
        w.take_create(id, "google.com").unwrap().unwrap();
        w.finish_create(
            id,
            CreateOutcome {
                ok: true,
                entry: "e".into(),
                rp_id: "google.com".into(),
                credential_id_hash: None,
                error: None,
            },
        );
        assert!(w.take_create(id, "google.com").unwrap().is_some());
        w.disarm_create(id);
        assert!(w.take_create(id, "google.com").unwrap().is_none());
        armed_for_creation(&w, id, true, 0);
        assert!(w.take_create(id, "google.com").unwrap().is_none());
    }

    #[test]
    fn the_hook_answers_registrations() {
        let h = hook();
        assert!(h.contains("c.create = function"));
        assert!(h.contains(r#"shim.credential(answer, "create")"#));
    }

    #[test]
    fn sites_cover_their_subdomains_only() {
        let sites = vec!["microsoft.com".to_string(), "auth.brkn.lol".to_string()];
        assert!(site_allowed(&sites, "login.microsoft.com"));
        assert!(site_allowed(&sites, "microsoft.com"));
        assert!(site_allowed(&sites, "auth.brkn.lol"));
        assert!(!site_allowed(&sites, "brkn.lol"));
        assert!(!site_allowed(&sites, "evilmicrosoft.com"));
        assert!(site_allowed(&["*".to_string()], "any.test"));
        assert!(!site_allowed(&[], "any.test"));
    }

    #[test]
    fn the_hook_waits_as_long_as_the_node() {
        let h = hook();
        assert!(!h.contains("PAGE_WAIT_MS"));
        assert!(h.contains("330000"));
        assert!(h.contains(BINDING));
    }

    #[tokio::test]
    async fn requests_off_the_armed_sites_or_page_are_refused() {
        let broker = Broker::default();
        let req = |rp: &str| {
            json!({ "id": "abc", "rpId": rp, "challenge": "AAEC", "allow": [] }).to_string()
        };
        let sites = vec!["example.com".to_string()];
        let err = |r: Signed| r.unwrap_err();
        // Another site than armed for.
        let (id, e) = err(sign(
            &broker,
            "T",
            "https://login.other.test/",
            &req("other.test"),
            &sites,
            None,
        )
        .await);
        assert_eq!(id.as_deref(), Some("abc"));
        assert!(e.contains("Not armed"), "{e}");
        // A page asking for a passkey of a site it is not on.
        let (_, e) = err(sign(
            &broker,
            "T",
            "https://evil.test/",
            &req("example.com"),
            &sites,
            None,
        )
        .await);
        assert!(e.contains("may not ask"), "{e}");
        // Plain http.
        let (_, e) = err(sign(
            &broker,
            "T",
            "http://example.com/",
            &req("example.com"),
            &sites,
            None,
        )
        .await);
        assert!(e.contains("secure"), "{e}");
        // Allowed, but no secret agent polls this broker.
        let (_, e) = err(sign(
            &broker,
            "T",
            "https://login.example.com/",
            &req("example.com"),
            &sites,
            None,
        )
        .await);
        assert!(e.contains("No secret agent"), "{e}");
    }

    #[tokio::test]
    async fn a_registration_off_the_armed_site_or_page_is_left_or_refused() {
        let broker = Broker::default();
        let w = Watchers::default();
        let id = Uuid::new_v4();
        let req = |rp: &str| {
            json!({ "id": "abc", "kind": "create", "rpId": rp, "options": {"challenge": "AAEC"} })
                .to_string()
        };
        // Not armed: the browser's own prompt answers.
        let (rid, answer) = create(
            &w,
            &broker,
            id,
            "T",
            "https://google.com/",
            &req("google.com"),
        )
        .await
        .unwrap();
        assert_eq!(rid.as_deref(), Some("abc"));
        assert!(answer.is_null());
        armed_for_creation(&w, id, true, 60);
        // Armed for another site: left to the browser as well.
        let (_, answer) = create(
            &w,
            &broker,
            id,
            "T",
            "https://example.com/",
            &req("example.com"),
        )
        .await
        .unwrap();
        assert!(answer.is_null());
        // A page asking for a passkey of a site it is not on is refused, and the
        // arm is kept for the real page.
        let (_, answer) = create(
            &w,
            &broker,
            id,
            "T",
            "https://evil.test/",
            &req("google.com"),
        )
        .await
        .unwrap();
        assert!(answer["error"].as_str().unwrap().contains("may not ask"));
        assert_eq!(w.create_state(id)["armed"], true);
        // Plain http.
        let (_, answer) = create(
            &w,
            &broker,
            id,
            "T",
            "http://google.com/",
            &req("google.com"),
        )
        .await
        .unwrap();
        assert!(answer["error"].as_str().unwrap().contains("secure"));
        // Armed and right, but no secret agent polls this broker.
        let (_, answer) = create(
            &w,
            &broker,
            id,
            "T",
            "https://accounts.google.com/",
            &req("google.com"),
        )
        .await
        .unwrap();
        assert!(answer["error"]
            .as_str()
            .unwrap()
            .contains("No secret agent"));
        assert_eq!(w.create_state(id)["last"]["ok"], false);
    }
}
