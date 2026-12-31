use axum::extract::ws::{Message as ClientMsg, WebSocket as ClientWs};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message as ServerMsg;
use tracing::debug;

use crate::idle::Activity;
use crate::recorder::{FrameSender, ProxyRecordingFrame};
use std::sync::Arc;

/// Where the frames a client receives come from, so only the visible tab is recorded.
pub struct FrameSource {
    /// The session's DevTools port.
    pub port: u16,
    /// The page the connection is to (a page endpoint); None on the browser
    /// endpoint, where the page of a frame follows from its CDP session.
    pub page: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub async fn bridge_websockets(
    client_ws: ClientWs,
    server_ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    frame_tx: Option<FrameSender>,
    frame_source: FrameSource,
    // The session's idle clock, and whether this client is a mere observer.
    activity: Option<(Arc<Activity>, bool)>,
    initial_url: Option<String>,
    initial_title: Option<String>,
    // Chromium clients: Playwright forces `prefers-color-scheme: light` on every
    // context it attaches to. The session's own appearance wins, so that is dropped.
    keep_session_appearance: bool,
    // A profile's session: clients that ask for a context of their own (Playwright
    // does, and its context lives in memory only) get the profile's own, so
    // what they log in to is kept with the profile.
    use_profile_context: bool,
    // Automation clients: one that sets its own download behaviour keeps it while
    // connected (see downloads.rs).
    downloads: Option<crate::downloads::Claim>,
    ownership: Option<(Arc<crate::clients::Clients>, u64)>,
    // Chromium clients that opted in (`human_input=1`): see human_input.rs.
    human_input: bool,
    // The run of a run token: messages it may not send are answered here.
    guard: Option<crate::scoped::Guard>,
) {
    let mut human = human_input.then(crate::human_input::HumanInput::new);
    let downloads = std::sync::Mutex::new(downloads);
    let (client_tx, mut client_rx) = client_ws.split();
    let client_tx = tokio::sync::Mutex::new(client_tx);
    let (mut server_tx, mut server_rx) = server_ws.split();
    let alias = std::sync::Mutex::new(ContextAlias::default());
    let targets = std::sync::Mutex::new(TargetMap::default());
    // Ends with this connection: the sender goes with it.
    let (tap, tapped) = tokio::sync::watch::channel(None);
    if let Some(ref tx) = frame_tx {
        tokio::spawn(record_tapped(tapped, tx.clone(), frame_source));
    }
    let ownership_tap = std::sync::Mutex::new(OwnershipTap::default());

    let client_to_server = async {
        while let Some(Ok(msg)) = client_rx.next().await {
            if let (Some((activity, observer)), ClientMsg::Text(text)) = (&activity, &msg) {
                activity.note_command(text.as_str(), *observer);
            }
            if let Some(guard) = &guard {
                let refused = match &msg {
                    ClientMsg::Text(text) => guard.refuse(text.as_str()),
                    ClientMsg::Binary(_) => break,
                    _ => None,
                };
                if let Some(answer) = refused {
                    let answer = ClientMsg::Text(answer.into());
                    if client_tx.lock().await.send(answer).await.is_err() {
                        break;
                    }
                    continue;
                }
            }
            let server_msg = match msg {
                ClientMsg::Text(text) => {
                    if ownership.is_some() {
                        ownership_tap.lock().unwrap().request(text.as_str());
                    }
                    let text = match downloads.lock().unwrap().as_mut() {
                        Some(c) => {
                            c.note(text.as_str());
                            c.rewrite(text.as_str()).map_or(text, Into::into)
                        }
                        None => text,
                    };
                    if frame_tx.is_some() {
                        targets.lock().unwrap().request(text.as_str());
                    }
                    let text = if use_profile_context {
                        alias
                            .lock()
                            .unwrap()
                            .request(text.as_str())
                            .map_or(text, Into::into)
                    } else {
                        text
                    };
                    let rewritten = keep_session_appearance
                        .then(|| without_color_scheme_override(text.as_str()))
                        .flatten();
                    ServerMsg::Text(rewritten.unwrap_or_else(|| text.as_str().to_owned()).into())
                }
                ClientMsg::Binary(bin) => ServerMsg::Binary(bin),
                ClientMsg::Ping(p) => ServerMsg::Ping(p),
                ClientMsg::Pong(p) => ServerMsg::Pong(p),
                ClientMsg::Close(frame) => {
                    let _ = server_tx
                        .send(ServerMsg::Close(frame.map(|f| {
                            tokio_tungstenite::tungstenite::protocol::CloseFrame {
                                code: f.code.into(),
                                reason: f.reason.as_str().into(),
                            }
                        })))
                        .await;
                    break;
                }
            };
            // Input commands of a human-input client go out as a timed series; the
            // loop waits for it, so later messages queue behind it.
            if let (Some(h), ServerMsg::Text(text)) = (human.as_mut(), &server_msg) {
                if let Some(steps) = h.plan(text.as_str()) {
                    let mut failed = false;
                    for step in steps {
                        tokio::time::sleep(step.delay).await;
                        if let Err(e) = server_tx.send(ServerMsg::Text(step.text.into())).await {
                            debug!(error = %e, "Forwarding to backend failed");
                            failed = true;
                            break;
                        }
                    }
                    if failed {
                        break;
                    }
                    continue;
                }
            }
            if let Err(e) = server_tx.send(server_msg).await {
                debug!(error = %e, "Forwarding to backend failed");
                break;
            }
        }
    };

    let server_to_client = async {
        let mut current_url = initial_url;
        let current_title = initial_title;

        while let Some(Ok(msg)) = server_rx.next().await {
            // Answers to the input messages injected for human_input are not the client's.
            if let (true, ServerMsg::Text(text)) = (human_input, &msg) {
                if crate::human_input::is_injected_response(text.as_str()) {
                    if text.contains("\"error\"") {
                        debug!(response = %text.as_str(), "Injected input message failed");
                    }
                    continue;
                }
            }
            if let (Some((clients, client)), ServerMsg::Text(text)) = (&ownership, &msg) {
                ownership_tap
                    .lock()
                    .unwrap()
                    .event(text.as_str(), clients, *client);
            }
            let msg = match (use_profile_context, msg) {
                (true, ServerMsg::Text(text)) => {
                    let rewritten = alias.lock().unwrap().event(text.as_str());
                    ServerMsg::Text(rewritten.map_or(text, Into::into))
                }
                (_, other) => other,
            };
            if frame_tx.is_some() {
                if let ServerMsg::Text(ref text) = msg {
                    targets.lock().unwrap().event(text.as_str());
                }
            }
            // Tap into screencast frames and navigation events for recording
            if let (Some(ref tx), ServerMsg::Text(ref text)) = (&frame_tx, &msg) {
                let s = text.as_str();
                if s.contains("\"Page.screencastFrame\"") {
                    // Unpacked by a task of its own: the client's copy does not wait.
                    if tx.wants_frame() {
                        tap.send_replace(Some(TappedFrame {
                            text: text.clone(),
                            url: current_url.clone(),
                            title: current_title.clone(),
                            targets: targets.lock().unwrap().clone(),
                        }));
                    }
                } else if s.contains("\"Page.frameNavigated\"") {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(s) {
                        if let Some(url) = val.pointer("/params/frame/url").and_then(|v| v.as_str())
                        {
                            if !url.is_empty() && url != "about:blank" {
                                current_url = Some(url.to_string());
                            }
                        }
                    }
                } else if s.contains("\"Page.navigatedWithinDocument\"") {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(s) {
                        if let Some(url) = val.pointer("/params/url").and_then(|v| v.as_str()) {
                            if !url.is_empty() && url != "about:blank" {
                                current_url = Some(url.to_string());
                            }
                        }
                    }
                }
            }

            let client_msg = match msg {
                ServerMsg::Text(text) => ClientMsg::Text(text.as_str().into()),
                ServerMsg::Binary(bin) => ClientMsg::Binary(bin),
                ServerMsg::Ping(p) => ClientMsg::Ping(p),
                ServerMsg::Pong(p) => ClientMsg::Pong(p),
                ServerMsg::Close(frame) => {
                    let _ = client_tx
                        .lock()
                        .await
                        .send(ClientMsg::Close(frame.map(|f| {
                            axum::extract::ws::CloseFrame {
                                code: f.code.into(),
                                reason: f.reason.as_str().into(),
                            }
                        })))
                        .await;
                    break;
                }
                ServerMsg::Frame(_) => continue,
            };
            if let Err(e) = client_tx.lock().await.send(client_msg).await {
                debug!(error = %e, "Forwarding to client failed");
                break;
            }
        }
    };

    tokio::select! {
        _ = client_to_server => {},
        _ = server_to_client => {},
    }
}

/// A screencast frame on its way to the recorder, with what was known when it came.
#[derive(Clone)]
struct TappedFrame {
    /// The whole DevTools message, still packed.
    text: tokio_tungstenite::tungstenite::Utf8Bytes,
    url: Option<String>,
    title: Option<String>,
    targets: TargetMap,
}

/// Hands the screencast frames of a connection to the recorder, in order; when they
/// come faster than they are unpacked, the newest one wins.
async fn record_tapped(
    mut frames: tokio::sync::watch::Receiver<Option<TappedFrame>>,
    tx: FrameSender,
    source: FrameSource,
) {
    let visibility = Visibility::new(source.port);
    while frames.changed().await.is_ok() {
        let Some(frame) = frames.borrow_and_update().clone() else {
            continue;
        };
        let Ok(mut val) = serde_json::from_str::<serde_json::Value>(frame.text.as_str()) else {
            continue;
        };
        if val["method"] != "Page.screencastFrame" {
            continue;
        }
        // Only the tab in front is recorded: a screencast of a background tab
        // (Playwright pages, a second handoff view) would show the wrong picture.
        // A frame whose page cannot be told is kept.
        let page = source
            .page
            .as_deref()
            .or_else(|| frame.targets.target_of(&val));
        if let Some(id) = page {
            if !visibility.is_visible(id).await {
                continue;
            }
        }
        if let serde_json::Value::String(data) = val["params"]["data"].take() {
            let _ = tx.send(ProxyRecordingFrame {
                url: frame.url,
                title: frame.title,
                data,
            });
        }
    }
}

/// Match creation responses to the client that sent them, and retain popup
/// opener relationships even when their events arrive before the response.
#[derive(Default)]
struct OwnershipTap {
    creating: std::collections::HashSet<(Option<String>, u64)>,
}

impl OwnershipTap {
    fn request(&mut self, text: &str) {
        if !text.contains("Target.createTarget") {
            return;
        }
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(text) {
            if value["method"] == "Target.createTarget" {
                if let Some(id) = value["id"].as_u64() {
                    if self.creating.len() < 1024 {
                        self.creating
                            .insert((value["sessionId"].as_str().map(str::to_string), id));
                    }
                }
            }
        }
    }

    fn event(&mut self, text: &str, clients: &crate::clients::Clients, client: u64) {
        if self.creating.is_empty()
            && !text.contains("Target.targetCreated")
            && !text.contains("Target.targetInfoChanged")
            && !text.contains("Target.attachedToTarget")
            && !text.contains("Target.targetDestroyed")
        {
            return;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        if let Some(id) = value["id"].as_u64() {
            if self
                .creating
                .remove(&(value["sessionId"].as_str().map(str::to_string), id))
            {
                if let Some(tab) = value["result"]["targetId"].as_str() {
                    clients.claim_tab(tab, client);
                }
            }
        }
        match value["method"].as_str() {
            Some(
                "Target.targetCreated" | "Target.targetInfoChanged" | "Target.attachedToTarget",
            ) => {
                let info = &value["params"]["targetInfo"];
                if info["type"] == "page" {
                    if let (Some(tab), Some(opener)) =
                        (info["targetId"].as_str(), info["openerId"].as_str())
                    {
                        clients.tab_opened(tab, opener);
                    }
                }
            }
            Some("Target.targetDestroyed") => {
                if let Some(tab) = value["params"]["targetId"].as_str() {
                    clients.tab_closed(tab);
                }
            }
            _ => {}
        }
    }
}

/// The page each CDP session of a browser connection is attached to, learnt from
/// `Target.attachedToTarget` events and the answers to `Target.attachToTarget`.
#[derive(Clone, Default)]
struct TargetMap {
    /// CDP session id -> target id (pages only).
    sessions: std::collections::HashMap<String, String>,
    /// Request id of a `Target.attachToTarget` -> target id.
    attaching: std::collections::HashMap<u64, String>,
}

impl TargetMap {
    fn request(&mut self, text: &str) {
        if !text.contains("\"Target.attachToTarget\"") {
            return;
        }
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        if let (Some(id), Some(target)) = (msg["id"].as_u64(), msg["params"]["targetId"].as_str()) {
            if self.attaching.len() < 1024 {
                self.attaching.insert(id, target.to_string());
            }
        }
    }

    fn event(&mut self, text: &str) {
        let attached = text.contains("\"Target.attachedToTarget\"");
        let detached = text.contains("\"Target.detachedFromTarget\"");
        let answer = !self.attaching.is_empty() && text.contains("\"sessionId\"");
        if !(attached || detached || answer) {
            return;
        }
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        match msg["method"].as_str() {
            Some("Target.attachedToTarget") => {
                let info = &msg["params"]["targetInfo"];
                if let (Some(session), Some(target), Some("page")) = (
                    msg["params"]["sessionId"].as_str(),
                    info["targetId"].as_str(),
                    info["type"].as_str(),
                ) {
                    self.sessions
                        .insert(session.to_string(), target.to_string());
                }
            }
            Some("Target.detachedFromTarget") => {
                if let Some(session) = msg["params"]["sessionId"].as_str() {
                    self.sessions.remove(session);
                }
            }
            None => {
                if let (Some(id), Some(session)) =
                    (msg["id"].as_u64(), msg["result"]["sessionId"].as_str())
                {
                    if let Some(target) = self.attaching.remove(&id) {
                        self.sessions.insert(session.to_string(), target);
                    }
                }
            }
            _ => {}
        }
    }

    /// The page a message of the browser connection comes from, by its
    /// top-level `sessionId`.
    fn target_of(&self, msg: &serde_json::Value) -> Option<&str> {
        self.sessions
            .get(msg["sessionId"].as_str()?)
            .map(String::as_str)
    }
}

/// How long a page's visibility is trusted before it is asked again.
const VISIBLE_TTL: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether a page is the one in front (`document.visibilityState`), asked of
/// the browser itself and remembered for a moment.
struct Visibility {
    port: u16,
    seen: Arc<std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, bool)>>>,
}

impl Visibility {
    fn new(port: u16) -> Self {
        Self {
            port,
            seen: Arc::default(),
        }
    }

    /// The first time for a page the answer is waited for; after that the last
    /// answer is used while a fresh one is fetched in the background.
    async fn is_visible(&self, page: &str) -> bool {
        let known = self.seen.lock().unwrap().get(page).copied();
        match known {
            Some((at, v)) if at.elapsed() < VISIBLE_TTL => v,
            Some((_, v)) => {
                // Marked fresh now so frames do not start a probe each.
                self.seen
                    .lock()
                    .unwrap()
                    .insert(page.to_string(), (std::time::Instant::now(), v));
                let (seen, url, page) = (self.seen.clone(), self.url(page), page.to_string());
                tokio::spawn(async move {
                    let v = crate::recorder::is_visible(&url).await;
                    seen.lock()
                        .unwrap()
                        .insert(page, (std::time::Instant::now(), v));
                });
                v
            }
            None => {
                let v = crate::recorder::is_visible(&self.url(page)).await;
                let mut seen = self.seen.lock().unwrap();
                if seen.len() > 256 {
                    seen.clear();
                }
                seen.insert(page.to_string(), (std::time::Instant::now(), v));
                v
            }
        }
    }

    fn url(&self, page: &str) -> String {
        format!("ws://127.0.0.1:{}/devtools/page/{page}", self.port)
    }
}

/// What the proxy knows about the contexts of a client of a profile's session.
///
/// Playwright makes a browser context of its own on connecting (`Target.createBrowserContext`)
/// and keeps its pages there: it lives in memory, so nothing a page logs in to would
/// be kept with the profile. The pages are therefore created in the profile's own
/// (default) context, and the two ids are swapped on the way: the client's context
/// id stands for the default one.
#[derive(Default)]
struct ContextAlias {
    /// Id of the client's own `Target.createBrowserContext` request.
    create_id: u64,
    /// The context the client got (its stand-in for the default one).
    client: Option<String>,
    /// The profile's own context, seen on its first page.
    default: Option<String>,
}

impl ContextAlias {
    /// A request of the client: the one that creates a context is noted; calls aimed at
    /// the client's context are sent to the default one (no id), except its disposal.
    fn request(&mut self, text: &str) -> Option<String> {
        if !text.contains("rowserContext")
            || text.contains("\"sessionId\"") && !text.contains("Target.createTarget")
        {
            return None;
        }
        let mut msg: serde_json::Value = serde_json::from_str(text).ok()?;
        let method = msg["method"].as_str()?.to_string();
        if method == "Target.createBrowserContext" {
            self.create_id = msg["id"].as_u64().unwrap_or(0);
            return None;
        }
        let client = self.client.as_deref()?;
        if method == "Target.disposeBrowserContext"
            || msg["params"]["browserContextId"].as_str() != Some(client)
        {
            return None;
        }
        msg["params"].as_object_mut()?.remove("browserContextId");
        Some(msg.to_string())
    }

    /// A message of the browser: the answer to the context request is noted; the
    /// profile's own context id, wherever it appears, becomes the client's.
    fn event(&mut self, text: &str) -> Option<String> {
        if self.create_id != 0 && self.client.is_none() && text.contains("browserContextId") {
            if let Ok(msg) = serde_json::from_str::<serde_json::Value>(text) {
                if msg["id"].as_u64() == Some(self.create_id) {
                    self.client = msg["result"]["browserContextId"]
                        .as_str()
                        .map(str::to_string);
                    return None;
                }
            }
        }
        let client = self.client.clone()?;
        const KEY: &str = "\"browserContextId\":\"";
        if !text.contains(KEY) {
            return None;
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        let mut changed = false;
        while let Some(at) = rest.find(KEY) {
            let value_start = at + KEY.len();
            out.push_str(&rest[..value_start]);
            rest = &rest[value_start..];
            let end = rest.find('"').unwrap_or(rest.len());
            let id = &rest[..end];
            // The first context that is not the client's is the profile's own.
            if id != client && self.default.is_none() {
                self.default = Some(id.to_string());
            }
            if self.default.as_deref() == Some(id) {
                out.push_str(&client);
                changed = true;
            } else {
                out.push_str(id);
            }
            rest = &rest[end..];
        }
        out.push_str(rest);
        changed.then_some(out)
    }
}

/// A DevTools `Emulation.setEmulatedMedia` call with its `prefers-color-scheme`
/// override emptied (no emulation), or None when the message has none.
fn without_color_scheme_override(text: &str) -> Option<String> {
    if !text.contains("setEmulatedMedia") || !text.contains("prefers-color-scheme") {
        return None;
    }
    let mut msg: serde_json::Value = serde_json::from_str(text).ok()?;
    if msg.get("method")?.as_str()? != "Emulation.setEmulatedMedia" {
        return None;
    }
    let mut changed = false;
    for feature in msg.pointer_mut("/params/features")?.as_array_mut()? {
        if feature.get("name").and_then(|n| n.as_str()) == Some("prefers-color-scheme") {
            feature["value"] = serde_json::Value::String(String::new());
            changed = true;
        }
    }
    changed.then(|| msg.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ownership_matches_create_response_and_popup_opener() {
        let clients = crate::clients::Clients::default();
        let info = |name: &str| {
            serde_json::from_value(serde_json::json!({
                "kind": "Playwright", "agent": true, "from": "node", "since": 0,
                "agent_name": name
            }))
            .unwrap()
        };
        let a = clients.add(info("A"));
        let b = clients.add(info("B"));
        let mut tap_a = OwnershipTap::default();
        let mut tap_b = OwnershipTap::default();
        tap_a.request(r#"{"id":1,"method":"Target.createTarget","params":{}}"#);
        tap_b.request(r#"{"id":1,"method":"Target.createTarget","params":{}}"#);
        tap_a.event(r#"{"method":"Target.targetCreated","params":{"targetInfo":{"type":"page","targetId":"popup","openerId":"page-a"}}}"#, &clients, a);
        tap_b.event(r#"{"id":1,"result":{"targetId":"page-b"}}"#, &clients, b);
        tap_a.event(r#"{"id":1,"result":{"targetId":"page-a"}}"#, &clients, a);
        assert_eq!(
            clients.tab_owner("popup").unwrap().agent_name.as_deref(),
            Some("A")
        );
        assert_eq!(
            clients.tab_owner("page-b").unwrap().agent_name.as_deref(),
            Some("B")
        );
        tap_a.event(
            r#"{"method":"Target.targetDestroyed","params":{"targetId":"page-a"}}"#,
            &clients,
            a,
        );
        assert_eq!(
            clients.tab_owner("popup").unwrap().agent_name.as_deref(),
            Some("A")
        );
        clients.remove(a);
        assert!(clients.tab_owner("popup").is_none());
    }

    #[test]
    fn the_clients_context_stands_for_the_profiles_own() {
        let mut alias = ContextAlias::default();
        // Its request to create a context is sent on; the answer tells its id.
        assert!(alias
            .request(r#"{"id":4,"method":"Target.createBrowserContext","params":{"disposeOnDetach":true}}"#)
            .is_none());
        assert!(alias
            .event(r#"{"id":4,"result":{"browserContextId":"CLIENT"}}"#)
            .is_none());
        // Its pages are created in the default context: no id.
        let sent = alias
            .request(r#"{"id":6,"method":"Target.createTarget","params":{"url":"about:blank","browserContextId":"CLIENT"}}"#)
            .unwrap();
        assert!(!sent.contains("browserContextId"), "{sent}");
        // The page that comes up carries the profile's id: the client sees its own.
        let seen = alias
            .event(r#"{"method":"Target.targetCreated","params":{"targetInfo":{"targetId":"t","type":"page","browserContextId":"PROFILE"}}}"#)
            .unwrap();
        assert!(
            seen.contains(r#""browserContextId":"CLIENT""#) && !seen.contains("PROFILE"),
            "{seen}"
        );
        // Later messages, and calls about the client's context, follow the same rule.
        assert!(alias
            .event(r#"{"method":"Target.attachedToTarget","params":{"targetInfo":{"browserContextId":"PROFILE"}}}"#)
            .unwrap()
            .contains("CLIENT"));
        assert!(alias
            .request(r#"{"id":7,"method":"Browser.setDownloadBehavior","params":{"behavior":"allow","browserContextId":"CLIENT"}}"#)
            .unwrap()
            .contains(r#""behavior":"allow"}"#));
        // Its disposal still goes through (the real, empty context).
        assert!(alias
            .request(r#"{"id":9,"method":"Target.disposeBrowserContext","params":{"browserContextId":"CLIENT"}}"#)
            .is_none());
        // Nothing to rewrite in unrelated messages.
        assert!(alias
            .event(r#"{"method":"Page.frameNavigated","params":{}}"#)
            .is_none());
        assert!(alias
            .request(r#"{"id":8,"method":"Page.navigate","params":{}}"#)
            .is_none());
    }

    #[test]
    fn frames_are_traced_to_their_page() {
        let mut map = TargetMap::default();
        map.event(r#"{"method":"Target.attachedToTarget","params":{"sessionId":"S1","targetInfo":{"targetId":"T1","type":"page"}}}"#);
        map.event(r#"{"method":"Target.attachedToTarget","params":{"sessionId":"W","targetInfo":{"targetId":"TW","type":"worker"}}}"#);
        map.request(r#"{"id":5,"method":"Target.attachToTarget","params":{"targetId":"T2","flatten":true}}"#);
        map.event(r#"{"id":5,"result":{"sessionId":"S2"}}"#);
        let frame = |s: &str| serde_json::json!({"method":"Page.screencastFrame","sessionId":s});
        assert_eq!(map.target_of(&frame("S1")), Some("T1"));
        assert_eq!(map.target_of(&frame("S2")), Some("T2"));
        assert_eq!(map.target_of(&frame("W")), None, "not a page");
        assert_eq!(map.target_of(&frame("nope")), None);
        assert_eq!(map.target_of(&serde_json::json!({"method":"x"})), None);
        map.event(r#"{"method":"Target.detachedFromTarget","params":{"sessionId":"S1"}}"#);
        assert_eq!(map.target_of(&frame("S1")), None);
    }

    #[test]
    fn playwrights_light_override_is_cleared() {
        let out = without_color_scheme_override(
            r#"{"id":7,"method":"Emulation.setEmulatedMedia","params":{"media":"","features":[{"name":"prefers-color-scheme","value":"light"},{"name":"prefers-reduced-motion","value":"reduce"}]}}"#,
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["id"], 7);
        assert_eq!(v["params"]["features"][0]["value"], "");
        assert_eq!(v["params"]["features"][1]["value"], "reduce");
        assert!(without_color_scheme_override(r#"{"id":1,"method":"Page.navigate"}"#).is_none());
        assert!(without_color_scheme_override(
            r#"{"id":1,"method":"Emulation.setEmulatedMedia","params":{"features":[{"name":"prefers-reduced-motion","value":"reduce"}]}}"#
        )
        .is_none());
    }

    fn tapped(data: &str, session: &str, targets: &TargetMap) -> Option<TappedFrame> {
        Some(TappedFrame {
            text: serde_json::json!({
                "method": "Page.screencastFrame", "sessionId": session, "params": { "data": data }
            })
            .to_string()
            .into(),
            url: Some(format!("https://x.test/{data}")),
            title: None,
            targets: targets.clone(),
        })
    }

    #[tokio::test]
    async fn tapped_frames_reach_the_recorder_in_order_and_only_from_the_visible_page() {
        // A page that never says whether it is visible counts as hidden.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut recorded) = crate::recorder::test_frame_sender();
        let (tap, frames) = tokio::sync::watch::channel(None);
        let task = tokio::spawn(record_tapped(
            frames,
            tx.clone(),
            FrameSource { port, page: None },
        ));
        let mut targets = TargetMap::default();
        targets.sessions.insert("hidden".into(), "T1".into());
        let pause = || tokio::time::sleep(std::time::Duration::from_millis(300));

        assert!(tx.wants_frame());
        tap.send_replace(tapped("a", "unknown", &targets));
        pause().await;
        assert!(tx.wants_frame(), "the frame interval is over");
        // Both before the task runs: the newest is the one to show.
        tap.send_replace(tapped("b", "unknown", &targets));
        tap.send_replace(tapped("c", "unknown", &targets));
        pause().await;
        let got: Vec<_> = std::iter::from_fn(&mut recorded)
            .map(|f| (f.data, f.url.unwrap()))
            .collect();
        let want = |d: &str| (d.to_string(), format!("https://x.test/{d}"));
        assert_eq!(got, [want("a"), want("c")]);

        tap.send_replace(tapped("d", "hidden", &targets));
        // The connection ends: what was handed over is finished, then the task ends.
        drop(tap);
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("ends with the connection")
            .unwrap();
        assert!(recorded().is_none(), "a hidden page is not recorded");
    }
}
