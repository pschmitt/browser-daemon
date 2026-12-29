//! Passkeys approved in a live view. The vault isn't on the node: a secret
//! agent running as the vault's user (`browser-daemon secret-agent`) polls for
//! approved requests and injects the passkey into the page with
//! `rbw passkey inject`, unlocking rbw from the phone first if needed.
//!
//! The view doesn't wait on one long request (browsers and proxies drop those):
//! it starts a request and polls its status, which the agent may annotate
//! ("confirm the unlock on your phone") before finishing it.
//!
//! The same agent fills logins (autofill.rs): "logins" lists the vault entries
//! for the page's site (rp_id holds its host), "fill" fills one into the page.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use uuid::Uuid;

/// The master password, on its way to rbw: never shown by Debug, so no log
/// line or error can carry it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Request {
    pub id: Uuid,
    pub page_id: String,
    pub rp_id: String,
    /// "inject" (put the passkey into the page; Chromium), "assert" (sign the
    /// request's challenge for the page to answer itself; any browser) or "find"
    /// (only say which vault entry would be used, or that the vault is locked).
    #[serde(default = "inject")]
    pub kind: String,
    /// The vault entry (id) to use, when the user picked one of several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    /// "assert": the page's origin, as the browser reports it (not page script).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// "logins" and "fill": the page's address as the browser has it, without
    /// query and fragment, for rbw's URI matching (scheme, port and path count).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// "assert": the request's challenge (base64url) and allowed credential ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// "create": the page's PublicKeyCredentialCreationOptions (binary fields
    /// base64url), and whether an existing passkey of the entry for the site
    /// may be replaced. `entry` names the vault login that receives the passkey.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace: bool,
    /// "create": save the passkey to a new login instead of `entry`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_entry: bool,
    /// "fill": the fields of the entry to fill (username, password, totp).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    /// "logins": unlock the vault first (from the phone) instead of saying it's locked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unlock: bool,
    /// "logins": search the whole vault for this instead of listing the site's entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// "logins": unlock the vault with this master password first (the user
    /// typed it in the view). Goes to `rbw unlock --stdin`, nowhere else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Secret>,
    /// "copy": the first of `fields` the entry has goes to the live view, for
    /// the clipboard of the device viewing (the user clicked copy).
    /// "fill": the user picked an entry not saved for the site (from a search) and
    /// confirmed it; it may only go into frames on the page's own host.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub any_site: bool,
}

/// What a "logins" or "fill" request asks for (see Request).
#[derive(Default)]
pub struct Autofill {
    pub entry: Option<String>,
    /// Copy the entry's value instead of filling it (see Request).
    pub copy: bool,
    pub fields: Vec<String>,
    pub unlock: bool,
    pub query: Option<String>,
    /// The master password to unlock with (see Request::password).
    pub password: Option<Secret>,
    pub any_site: bool,
    /// The page's address (see Request::url).
    pub url: Option<String>,
    /// The session the request is made for.
    pub session: Option<Uuid>,
}

/// What an "assert" request needs besides the site.
#[derive(Default)]
pub struct Signing {
    pub origin: Option<String>,
    pub challenge: Option<String>,
    pub allow: Vec<String>,
    /// "create": see `Request::options` and `Request::replace`.
    pub options: Option<serde_json::Value>,
    pub replace: bool,
    pub new_entry: bool,
}

fn inject() -> String {
    "inject".into()
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Outcome {
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    /// What a "find" found (no secrets): {locked} or {name, user, ...}.
    #[serde(default)]
    pub info: Option<serde_json::Value>,
}

#[derive(Clone, Serialize, Debug, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Pending { note: Option<String> },
    Ready { info: Option<serde_json::Value> },
    Failed { error: String },
}

struct Tracked {
    status: Status,
    since: Instant,
    /// The agent took the request off the queue: only then may it answer it.
    claimed: bool,
    kind: String,
    page_id: String,
    rp_id: String,
    /// A "fill" request lets the node put one login into its page, once.
    fill_used: bool,
    /// The session the request was made for: only its page may be filled.
    session: Option<Uuid>,
}

#[derive(Default)]
pub struct Broker {
    queue: Mutex<VecDeque<Request>>,
    tracked: Mutex<HashMap<Uuid, Tracked>>,
    agent_seen: Mutex<Option<Instant>>,
    /// The rbw version the agent reports with each poll.
    agent_rbw: Mutex<Option<String>>,
    /// The host the agent says it runs on (the vault's host), as it last reported it.
    agent_host: Mutex<Option<String>>,
    wake: Notify,
}

/// An agent polls at least this often while running.
const AGENT_GONE: Duration = Duration::from_secs(90);
/// Unlocking from the phone can take a while.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(330);

impl Broker {
    /// Queue a request for the agent; its progress is read with `status`.
    pub fn start(
        &self,
        page_id: String,
        rp_id: String,
        kind: &str,
        entry: Option<String>,
        signing: Signing,
    ) -> Result<Uuid, String> {
        self.enqueue(
            Request {
                id: Uuid::new_v4(),
                page_id,
                rp_id,
                kind: kind.into(),
                entry,
                origin: signing.origin,
                url: None,
                challenge: signing.challenge,
                allow: signing.allow,
                options: signing.options,
                replace: signing.replace,
                new_entry: signing.new_entry,
                fields: Vec::new(),
                unlock: false,
                query: None,
                password: None,
                any_site: false,
            },
            None,
        )
    }

    /// Queue a login lookup ("logins", no `entry`) or fill ("fill") for the page
    /// on `host`.
    pub fn start_autofill(
        &self,
        page_id: String,
        host: String,
        a: Autofill,
    ) -> Result<Uuid, String> {
        let kind = match (&a.entry, a.copy) {
            (None, _) if a.fields.first().is_some_and(|f| f == "__agent_lookup__") => {
                "agent_lookup"
            }
            (Some(_), true) => "copy",
            (Some(_), false) => "fill",
            (None, _) => "logins",
        };
        let session = a.session;
        self.enqueue(
            Request {
                id: Uuid::new_v4(),
                page_id,
                rp_id: host,
                kind: kind.into(),
                entry: a.entry,
                origin: None,
                url: a.url,
                challenge: None,
                allow: Vec::new(),
                options: None,
                replace: false,
                new_entry: false,
                fields: a.fields,
                unlock: a.unlock,
                query: a.query,
                password: a.password,
                any_site: a.any_site,
            },
            session,
        )
    }

    fn enqueue(&self, req: Request, req_session: Option<Uuid>) -> Result<Uuid, String> {
        let agent = *self.agent_seen.lock().unwrap();
        if agent.is_none_or(|t| t.elapsed() > AGENT_GONE) {
            return Err("No secret agent is running for this node".into());
        }
        let mut tracked = self.tracked.lock().unwrap();
        tracked.retain(|_, t| t.since.elapsed() < 2 * ANSWER_TIMEOUT);
        tracked.insert(
            req.id,
            Tracked {
                status: Status::Pending { note: None },
                since: Instant::now(),
                claimed: false,
                kind: req.kind.clone(),
                page_id: req.page_id.clone(),
                rp_id: req.rp_id.clone(),
                fill_used: false,
                session: req_session,
            },
        );
        let id = req.id;
        self.queue.lock().unwrap().push_back(req);
        self.wake.notify_waiters();
        Ok(id)
    }

    /// Whether a secret agent polled recently.
    pub fn agent_running(&self) -> bool {
        self.agent_seen
            .lock()
            .unwrap()
            .is_some_and(|t| t.elapsed() <= AGENT_GONE)
    }

    /// The version of the rbw the agent uses, as it last reported it.
    pub fn agent_rbw(&self) -> Option<String> {
        self.agent_rbw.lock().unwrap().clone()
    }

    /// The host the agent runs on, when it said (it serves other nodes too).
    pub fn agent_host(&self) -> Option<String> {
        self.agent_host.lock().unwrap().clone()
    }

    pub fn set_agent_host(&self, host: String) {
        *self.agent_host.lock().unwrap() = Some(host);
    }

    pub fn status(&self, id: Uuid) -> Option<Status> {
        let mut tracked = self.tracked.lock().unwrap();
        let t = tracked.get_mut(&id)?;
        if matches!(t.status, Status::Pending { .. }) && t.since.elapsed() > ANSWER_TIMEOUT {
            t.status = Status::Failed {
                error: "The secret agent did not answer".into(),
            };
            self.queue.lock().unwrap().retain(|r| r.id != id);
        }
        let status = t.status.clone();
        // A copied value is handed out once: it does not stay here until the
        // request is forgotten.
        if matches!(t.kind.as_str(), "copy" | "agent_lookup")
            && matches!(status, Status::Ready { .. })
        {
            t.status = Status::Ready { info: None };
        }
        Some(status)
    }

    /// The oldest queued request somebody still waits for, now the agent's. The ones
    /// that ran out of time while no agent was there are dropped.
    fn take(&self, now: Instant) -> Option<Request> {
        let mut tracked = self.tracked.lock().unwrap();
        let mut queue = self.queue.lock().unwrap();
        while let Some(req) = queue.pop_front() {
            if let Some(t) = tracked.get_mut(&req.id) {
                if now.saturating_duration_since(t.since) <= ANSWER_TIMEOUT {
                    t.claimed = true;
                    return Some(req);
                }
            }
        }
        None
    }

    /// The agent's long poll: the next request, or None after `wait`.
    pub async fn next(&self, wait: Duration, rbw: Option<String>) -> Option<Request> {
        if rbw.is_some() {
            *self.agent_rbw.lock().unwrap() = rbw;
        }
        let deadline = Instant::now() + wait;
        loop {
            *self.agent_seen.lock().unwrap() = Some(Instant::now());
            let woken = self.wake.notified();
            if let Some(req) = self.take(Instant::now()) {
                return Some(req);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || tokio::time::timeout(left, woken).await.is_err() {
                return None;
            }
        }
    }

    /// The agent tells the user something while the request is pending.
    pub fn note(&self, id: Uuid, note: String) -> bool {
        match self.tracked.lock().unwrap().get_mut(&id) {
            Some(Tracked {
                status: Status::Pending { note: n },
                claimed: true,
                ..
            }) => {
                *n = Some(note);
                true
            }
            _ => false,
        }
    }

    /// The agent answers a request it took (and only once).
    pub fn complete(&self, id: Uuid, outcome: Outcome) -> bool {
        match self.tracked.lock().unwrap().get_mut(&id) {
            Some(t) if matches!(t.status, Status::Pending { .. }) && t.claimed => {
                t.status = if outcome.ok {
                    Status::Ready { info: outcome.info }
                } else {
                    Status::Failed {
                        error: outcome
                            .error
                            .unwrap_or_else(|| "The secret agent failed".into()),
                    }
                };
                true
            }
            _ => false,
        }
    }

    /// Whether the node may put a login into `page_id` on `host` for the "fill"
    /// request `id`: the agent holds it, it is for that page and host, and
    /// nothing was filled for it yet. Allows one fill.
    pub fn authorize_fill(
        &self,
        id: Uuid,
        page_id: &str,
        host: &str,
        session: Option<Uuid>,
    ) -> bool {
        match self.tracked.lock().unwrap().get_mut(&id) {
            Some(t)
                if t.kind == "fill"
                    && t.claimed
                    && !t.fill_used
                    && matches!(t.status, Status::Pending { .. })
                    && t.since.elapsed() <= ANSWER_TIMEOUT
                    && t.page_id == page_id
                    && t.session.is_none_or(|s| Some(s) == session)
                    && t.rp_id.eq_ignore_ascii_case(host) =>
            {
                t.fill_used = true;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn request_reaches_agent_and_back() {
        let b = Arc::new(Broker::default());
        assert!(
            b.start(
                "p".into(),
                "x.test".into(),
                "inject",
                None,
                Signing::default()
            )
            .is_err(),
            "no agent yet"
        );
        assert!(b.next(Duration::from_millis(10), None).await.is_none());
        let id = b
            .start(
                "p".into(),
                "x.test".into(),
                "inject",
                None,
                Signing::default(),
            )
            .unwrap();
        let req = b.next(Duration::from_secs(1), None).await.unwrap();
        assert_eq!(req.rp_id, "x.test");
        assert!(
            !b.complete(
                Uuid::new_v4(),
                Outcome {
                    ok: true,
                    error: None,
                    info: None
                }
            ),
            "unknown request"
        );
        assert!(b.note(id, "unlock".into()));
        assert_eq!(
            b.status(id),
            Some(Status::Pending {
                note: Some("unlock".into())
            })
        );
        assert!(b.complete(
            id,
            Outcome {
                ok: true,
                error: None,
                info: None,
            }
        ));
        assert_eq!(b.status(id), Some(Status::Ready { info: None }));
    }

    #[tokio::test]
    async fn only_a_request_the_agent_took_can_be_answered_or_filled() {
        let b = Broker::default();
        assert!(b.next(Duration::from_millis(1), None).await.is_none());
        let id = b
            .start_autofill(
                "page".into(),
                "x.test".into(),
                Autofill {
                    entry: Some("e".into()),
                    ..Autofill::default()
                },
            )
            .unwrap();
        let done = || Outcome {
            ok: true,
            error: None,
            info: None,
        };
        // Queued but not taken: nobody may answer it, annotate it or fill for it.
        assert!(!b.complete(id, done()));
        assert!(!b.note(id, "x".into()));
        assert!(!b.authorize_fill(id, "page", "x.test", None));
        b.next(Duration::from_secs(1), None).await.unwrap();
        // Another page or host gets nothing, and one fill is all there is.
        assert!(!b.authorize_fill(id, "other", "x.test", None));
        assert!(!b.authorize_fill(id, "page", "evil.test", None));
        assert!(b.authorize_fill(id, "page", "X.test", None));
        assert!(!b.authorize_fill(id, "page", "x.test", None), "replay");
        assert!(b.complete(id, done()));
        assert!(!b.complete(id, done()), "answered once");
        assert!(!b.authorize_fill(id, "page", "x.test", None));
        // Only fills may fill.
        let find = b
            .start(
                "page".into(),
                "x.test".into(),
                "find",
                None,
                Signing::default(),
            )
            .unwrap();
        b.next(Duration::from_secs(1), None).await.unwrap();
        assert!(!b.authorize_fill(find, "page", "x.test", None));
    }

    #[tokio::test]
    async fn a_fill_only_goes_to_the_session_it_was_made_for() {
        let b = Broker::default();
        assert!(b.next(Duration::from_millis(1), None).await.is_none());
        let (mine, other) = (Uuid::new_v4(), Uuid::new_v4());
        let id = b
            .start_autofill(
                "page".into(),
                "x.test".into(),
                Autofill {
                    entry: Some("e".into()),
                    session: Some(mine),
                    ..Autofill::default()
                },
            )
            .unwrap();
        b.next(Duration::from_secs(1), None).await.unwrap();
        assert!(!b.authorize_fill(id, "page", "x.test", Some(other)));
        assert!(!b.authorize_fill(id, "page", "x.test", None));
        assert!(b.authorize_fill(id, "page", "x.test", Some(mine)));
    }
    #[tokio::test]
    async fn agent_lookup_result_is_delivered_only_once() {
        let broker = Broker::default();
        assert!(broker.next(Duration::from_millis(1), None).await.is_none());
        let id = broker
            .start_autofill(
                "page".into(),
                "example.test".into(),
                Autofill {
                    fields: vec!["__agent_lookup__".into()],
                    query: Some("lookup".into()),
                    ..Autofill::default()
                },
            )
            .unwrap();
        let request = broker.next(Duration::from_secs(1), None).await.unwrap();
        assert_eq!(request.kind, "agent_lookup");
        assert!(broker.complete(
            id,
            Outcome {
                ok: true,
                error: None,
                info: Some(serde_json::json!({"value":"test-value"}))
            }
        ));
        assert_eq!(
            broker.status(id),
            Some(Status::Ready {
                info: Some(serde_json::json!({"value":"test-value"}))
            })
        );
        assert_eq!(broker.status(id), Some(Status::Ready { info: None }));
    }

    #[tokio::test]
    async fn a_returning_agent_does_not_get_requests_that_ran_out_of_time() {
        let b = Broker::default();
        assert!(b.next(Duration::from_millis(1), None).await.is_none());
        let ask = || {
            b.start(
                "p".into(),
                "x.test".into(),
                "inject",
                None,
                Signing::default(),
            )
            .unwrap()
        };
        let (old, forgotten) = (ask(), ask());
        b.tracked.lock().unwrap().remove(&forgotten);
        let late = Instant::now() + ANSWER_TIMEOUT + Duration::from_secs(1);
        assert!(b.take(late).is_none());
        assert!(!b.tracked.lock().unwrap()[&old].claimed);
        assert!(b.queue.lock().unwrap().is_empty());
        // One that is still waited for is handed out.
        let id = ask();
        assert_eq!(b.take(Instant::now()).unwrap().id, id);
        assert!(b.tracked.lock().unwrap()[&id].claimed);
    }
}
