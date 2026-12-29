//! A page as one self-contained HTML file: `POST /api/pages/{id}/save`, for the
//! live view's **Save page** and `browser-daemon mcp`'s `browser_save_page`.
//!
//! [SingleFile](https://github.com/gildas-lormeau/SingleFile) makes it, in the page.
//! It is AGPL-3.0-or-later and stays a file of its own (`--single-file`, see
//! THIRD-PARTY.md), read when a page is saved. The browser loads the page's files,
//! with its own network and logins.
//!
//! Chromium has a command for that. In Firefox the page requests them itself and a
//! WebDriver BiDi data collector reads the answers, as SingleFile's own command line
//! tool does; its sandbox needs `single-file-firefox.js`, next to the script.

use super::*;
use crate::{autofill::Cdp, bidi::BidiHub};
use serde_json::{json, Value};
use std::sync::atomic::AtomicU64;

const PAGE_JS: &str = include_str!("page_save.js");

/// Files loaded at the same time.
const LOADERS: usize = 6;
/// How much of a file goes to the page at once: a multiple of 4, for base64.
const PIECE: usize = 1024 * 1024;
/// The isolated world or sandbox SingleFile runs in.
const SANDBOX: &str = "bd-save";
const MAX_FILE: u64 = 32 * 1024 * 1024;
/// A loaded file comes in one DevTools message (16 MiB, base64).
const MAX_LOADED: u64 = 11 * 1024 * 1024;
const MAX_TOTAL: u64 = 128 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Deserialize)]
pub(crate) struct SaveRequest {
    /// The session the page is in (needed when the page id is not unique).
    #[serde(default)]
    session_id: Option<Uuid>,
    /// Scroll through the page first, for images that load late.
    #[serde(default = "yes")]
    scroll: bool,
}

fn yes() -> bool {
    true
}

#[derive(Serialize)]
pub(crate) struct SavedPage {
    title: String,
    url: String,
    /// A file name made of the title and the day.
    name: String,
    html: String,
    /// How many of the page's files are inside, and how many could not be loaded.
    files: u64,
    failed: u64,
}

pub(crate) async fn api_page_save(
    AxumPath(page_id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SaveRequest>,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    let script = state.config.single_file.as_ref().ok_or_else(|| {
        api_error(
            StatusCode::NOT_IMPLEMENTED,
            "This node has no SingleFile script (--single-file)",
        )
    })?;
    let (_, page) = lookup_page(&state, &page_id, req.session_id)
        .await
        .map_err(|e| api_error(StatusCode::NOT_FOUND, e))?;
    let session = match page.session_id {
        Some(sid) => state.sessions.read().await.get(&sid).cloned(),
        None => None,
    }
    .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Page not found"))?;
    session.activity.touch();
    let mut source = String::new();
    if session.bidi.is_some() {
        source = read_script(&script.with_file_name("single-file-firefox.js")).await?;
    }
    source += &read_script(script).await?;
    let saving = async {
        match session.bidi.clone() {
            Some(hub) => save_firefox(hub, page_id, &source, req.scroll).await,
            None => {
                let ws_url = format!("ws://127.0.0.1:{}/devtools/page/{page_id}", session.port);
                save_chromium(&ws_url, &source, req.scroll).await
            }
        }
    };
    let saved = tokio::time::timeout(TIMEOUT, saving)
        .await
        .unwrap_or_else(|_| Err("It took too long".into()))
        .map_err(|e| {
            api_error(
                StatusCode::BAD_GATEWAY,
                format!("Could not save the page: {e}"),
            )
        })?;
    info!(session_id = %session.id, files = saved.files, failed = saved.failed, bytes = saved.html.len(), "Page saved");
    Ok(([("cache-control", "no-store")], Json(saved)))
}

async fn read_script(path: &Path) -> Result<String, ApiError> {
    fs::read_to_string(path).await.map_err(|e| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Could not read {}: {e}", path.display()),
        )
    })
}

/// The fields whose values are not saved.
fn private_fields() -> String {
    crate::mcp::private_field_selectors().join(",")
}

/// The page being saved, as its browser is spoken to.
enum Tab {
    Chromium {
        cdp: Box<Cdp>,
        frame: Value,
        world: Value,
    },
    Firefox {
        hub: Arc<BidiHub>,
        context: String,
        traffic: Arc<Traffic>,
    },
}

impl Tab {
    /// Evaluates `expression` where SingleFile runs.
    async fn run(&mut self, expression: String) -> Result<Value, String> {
        let (mut value, error) = match self {
            Tab::Chromium { cdp, world, .. } => {
                let mut got = cdp
                    .call(
                        "Runtime.evaluate",
                        json!({ "expression": expression, "contextId": world, "awaitPromise": true, "returnByValue": true }),
                    )
                    .await?;
                let e = &got["exceptionDetails"];
                let error = e["exception"]["description"]
                    .as_str()
                    .or(e["text"].as_str())
                    .map(String::from);
                (got["result"]["value"].take(), error)
            }
            Tab::Firefox { hub, context, .. } => {
                let got = hub
                    .call_timeout(
                        "script.evaluate",
                        json!({ "expression": expression, "target": { "context": context, "sandbox": SANDBOX }, "awaitPromise": true }),
                        TIMEOUT,
                    )
                    .await?;
                let error = got["exceptionDetails"]["text"].as_str().map(String::from);
                (got["result"]["value"].clone(), error)
            }
        };
        match error {
            Some(e) => Err(e.lines().next().unwrap_or(&e).chars().take(300).collect()),
            None => Ok(value.take()),
        }
    }

    /// `run` for an object: as JSON, which both browsers hand over the same.
    async fn ask(&mut self, expression: &str) -> Result<Value, String> {
        let json = self
            .run(format!(
                "Promise.resolve({expression}).then((v) => JSON.stringify(v))"
            ))
            .await?;
        serde_json::from_str(json.as_str().unwrap_or_default())
            .map_err(|_| "The page went away".to_string())
    }

    /// Loads one file and hands it to the page. A file that cannot be had is no
    /// error: the page is told and goes without it.
    async fn load(&mut self, job: &Value, total: &AtomicU64) -> Result<(), String> {
        let id = job["id"].as_u64().unwrap_or(0);
        let url = job["url"].as_str().unwrap_or_default();
        let (mut status, mut headers) = (0, json!({}));
        if web_address(url) {
            let got = match self {
                Tab::Chromium { .. } => self.load_chromium(id, url, total).await?,
                Tab::Firefox { .. } => self.load_firefox(id, url, total).await?,
            };
            if let Some(got) = got {
                (status, headers) = got;
            }
        }
        if !headers.is_object() {
            headers = json!({});
        }
        self.run(format!("bdSave.end({id}, {status}, {headers})"))
            .await
            .map(|_| ())
    }

    /// Status and headers of the file, its content passed on.
    async fn load_chromium(
        &mut self,
        id: u64,
        url: &str,
        total: &AtomicU64,
    ) -> Result<Option<(u64, Value)>, String> {
        let Tab::Chromium { cdp, frame, .. } = self else {
            return Ok(None);
        };
        let mut got = cdp
            .call(
                "Network.loadNetworkResource",
                json!({ "frameId": frame, "url": url, "options": { "disableCache": false, "includeCredentials": true } }),
            )
            .await
            .unwrap_or_default();
        let mut resource = got["resource"].take();
        let Some(stream) = resource["stream"].as_str().map(String::from) else {
            // The page's policy forbids it, for one: what the page shows is loaded.
            return self.loaded_chromium(id, url, total).await;
        };
        let whole = resource["success"] == true && self.read(id, &stream, total).await?;
        if let Tab::Chromium { cdp, .. } = self {
            let _ = cdp.call("IO.close", json!({ "handle": stream })).await;
        }
        Ok(whole.then(|| {
            let status = resource["httpStatusCode"].as_u64().unwrap_or(200);
            (status, resource["headers"].take())
        }))
    }

    /// `load_chromium` for a file the page has loaded already.
    async fn loaded_chromium(
        &mut self,
        id: u64,
        url: &str,
        total: &AtomicU64,
    ) -> Result<Option<(u64, Value)>, String> {
        let Tab::Chromium { cdp, frame, .. } = self else {
            return Ok(None);
        };
        cdp.call("Page.enable", json!({})).await?;
        let tree = cdp.call("Page.getResourceTree", json!({})).await?;
        let url = url.split('#').next().unwrap_or_default();
        let Some((kind, size)) = tree["frameTree"]["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["url"] == url)
            .map(|r| {
                (
                    r["mimeType"].clone(),
                    r["contentSize"].as_u64().unwrap_or(0),
                )
            })
        else {
            return Ok(None);
        };
        if size > MAX_LOADED || !within_total(total, size) {
            return Ok(None);
        }
        let Ok(got) = cdp
            .call(
                "Page.getResourceContent",
                json!({ "frameId": frame, "url": url }),
            )
            .await
        else {
            return Ok(None);
        };
        let base64 = got["base64Encoded"] == true;
        for piece in pieces(got["content"].as_str().unwrap_or_default()) {
            self.part(id, piece, base64).await?;
        }
        let kind = kind.as_str().unwrap_or_default();
        let charset = if base64 { "" } else { "; charset=utf-8" };
        Ok(Some((
            200,
            json!({ "content-type": format!("{kind}{charset}") }),
        )))
    }

    /// Passes a stream on in pieces. False if it is too large or breaks off.
    async fn read(&mut self, id: u64, stream: &str, total: &AtomicU64) -> Result<bool, String> {
        let mut size = 0;
        loop {
            let Tab::Chromium { cdp, .. } = self else {
                return Ok(false);
            };
            let Ok(piece) = cdp
                .call("IO.read", json!({ "handle": stream, "size": PIECE }))
                .await
            else {
                return Ok(false);
            };
            let data = piece["data"].as_str().unwrap_or_default();
            size += data.len() as u64;
            if size > MAX_FILE || !within_total(total, data.len() as u64) {
                return Ok(false);
            }
            if !data.is_empty() {
                self.part(id, data, piece["base64Encoded"] == true).await?;
            }
            if piece["eof"] == true {
                return Ok(true);
            }
        }
    }

    async fn part(&mut self, id: u64, data: &str, base64: bool) -> Result<(), String> {
        self.run(format!("bdSave.part({id}, {}, {base64})", json!(data)))
            .await
            .map(|_| ())
    }

    /// Firefox has no command that loads a file. The page requests it, without being
    /// able to read the answer, and a data collector has the answer.
    async fn load_firefox(
        &mut self,
        id: u64,
        url: &str,
        total: &AtomicU64,
    ) -> Result<Option<(u64, Value)>, String> {
        let Tab::Firefox { hub, traffic, .. } = self else {
            return Ok(None);
        };
        let (hub, traffic) = (hub.clone(), traffic.clone());
        for how in ["fetch", "image", "font", "style"] {
            let since = traffic.mark();
            self.run(format!("bdSave.request({}, {})", json!(url), json!(how)))
                .await?;
            let Some(answer) = traffic.answer(url, since).await else {
                continue;
            };
            let status = answer["response"]["status"].as_u64().unwrap_or(0);
            if !(200..300).contains(&status) {
                return Ok(None);
            }
            let size = answer["response"]["content"]["size"].as_u64().unwrap_or(0);
            if size > MAX_FILE || !within_total(total, size) {
                return Ok(None);
            }
            // Not collected: from the cache, for one.
            let Ok(data) = hub
                .call(
                    "network.getData",
                    json!({ "dataType": "response", "request": answer["request"]["request"], "collector": traffic.collector, "disown": true }),
                )
                .await
            else {
                continue;
            };
            let base64 = data["bytes"]["type"] == "base64";
            let body = data["bytes"]["value"].as_str().unwrap_or_default();
            for piece in pieces(body) {
                self.part(id, piece, base64).await?;
            }
            return Ok(Some((
                status,
                bidi_headers(&answer["response"]["headers"], !base64),
            )));
        }
        Ok(None)
    }
}

/// Counts `len` more characters; false when that is too much for one page.
fn within_total(total: &AtomicU64, len: u64) -> bool {
    total.fetch_add(len, Ordering::Relaxed) + len <= MAX_TOTAL
}

/// `body` in pieces of whole base64 groups or characters.
fn pieces(mut body: &str) -> Vec<&str> {
    let mut all = Vec::new();
    while !body.is_empty() {
        let mut end = body.len().min(PIECE);
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        let (piece, rest) = body.split_at(end);
        all.push(piece);
        body = rest;
    }
    all
}

/// BiDi's header list as an object. Firefox decodes what is `text`: it is UTF-8 now,
/// whatever it was.
fn bidi_headers(list: &Value, text: bool) -> Value {
    let mut headers = serde_json::Map::new();
    for header in list.as_array().into_iter().flatten() {
        let (Some(name), Some(value)) =
            (header["name"].as_str(), header["value"]["value"].as_str())
        else {
            continue;
        };
        let name = name.to_ascii_lowercase();
        let value = match name.as_str() {
            "content-type" if text => {
                let kind = value.split(';').next().unwrap_or_default().trim();
                format!("{kind}; charset=utf-8")
            }
            _ => value.to_string(),
        };
        headers.insert(name, value.into());
    }
    headers.into()
}

/// What a Firefox tab loads while it is saved.
struct Traffic {
    collector: Value,
    events: tokio::sync::watch::Sender<Vec<Value>>,
}

impl Traffic {
    fn mark(&self) -> usize {
        self.events.borrow().len()
    }

    fn add(&self, event: &str, context: &str) {
        let Ok(mut event) = serde_json::from_str::<Value>(event) else {
            return;
        };
        if event["params"]["context"] == context {
            self.events.send_modify(|all| all.push(event.take()));
        }
    }

    /// The final answer to a request for `url` made after `since`, if there is one.
    async fn answer(&self, url: &str, since: usize) -> Option<Value> {
        let mut events = self.events.subscribe();
        let seen = tokio::time::timeout(
            Duration::from_millis(500),
            events.wait_for(|all| request_for(&all[since..], url).is_some()),
        )
        .await;
        let request = request_for(&seen.ok()?.ok()?[since..], url)?;
        let ended = tokio::time::timeout(
            Duration::from_secs(30),
            events.wait_for(|all| ending(&all[since..], &request).is_some()),
        )
        .await;
        let events = ended.ok()?.ok()?;
        let end = ending(&events[since..], &request)?;
        (end["method"] == "network.responseCompleted").then(|| end["params"].clone())
    }
}

/// The id of the request for `url` among `events`. HSTS can have made it https.
fn request_for(events: &[Value], url: &str) -> Option<Value> {
    let plain = |url: &str| {
        let url = url.split('#').next().unwrap_or_default();
        url.replacen("http://", "https://", 1)
    };
    let url = plain(url);
    events
        .iter()
        .map(|e| &e["params"]["request"])
        .find(|r| r["url"].as_str().map(plain).as_ref() == Some(&url))
        .map(|r| r["request"].clone())
}

/// How `request` ended; a redirect is not the end.
fn ending<'a>(events: &'a [Value], request: &Value) -> Option<&'a Value> {
    events.iter().find(|e| {
        let params = &e["params"];
        let redirect = matches!(
            params["response"]["status"].as_u64(),
            Some(301 | 302 | 303 | 307 | 308)
        );
        params["request"]["request"] == *request
            && (e["method"] == "network.fetchError"
                || e["method"] == "network.responseCompleted" && !redirect)
    })
}

async fn save_chromium(ws_url: &str, script: &str, scroll: bool) -> Result<SavedPage, String> {
    let mut cdp = Box::new(Cdp::connect(ws_url).await?);
    let tree = cdp.call("Page.getFrameTree", json!({})).await?;
    let frame = tree["frameTree"]["frame"]["id"].clone();
    let world = cdp
        .call(
            "Page.createIsolatedWorld",
            json!({ "frameId": frame, "worldName": SANDBOX }),
        )
        .await?["executionContextId"]
        .clone();
    let mut loaders = Vec::new();
    for _ in 0..LOADERS {
        loaders.push(Tab::Chromium {
            cdp: Box::new(Cdp::connect(ws_url).await?),
            frame: frame.clone(),
            world: world.clone(),
        });
    }
    save(Tab::Chromium { cdp, frame, world }, loaders, script, scroll).await
}

async fn save_firefox(
    hub: Arc<BidiHub>,
    context: String,
    script: &str,
    scroll: bool,
) -> Result<SavedPage, String> {
    let mut events = hub
        .listen(&[
            "network.beforeRequestSent",
            "network.responseCompleted",
            "network.fetchError",
        ])
        .await;
    let collector = hub
        .call(
            "network.addDataCollector",
            json!({ "dataTypes": ["response"], "maxEncodedDataSize": MAX_FILE, "contexts": [context] }),
        )
        .await?["collector"]
        .clone();
    let _collecting = Collecting {
        hub: hub.clone(),
        collector: collector.clone(),
        context: context.clone(),
    };
    // An answer from the cache is not collected.
    let _ = hub
        .call(
            "network.setCacheBehavior",
            json!({ "cacheBehavior": "bypass", "contexts": [context] }),
        )
        .await;
    let traffic = Arc::new(Traffic {
        collector,
        events: tokio::sync::watch::Sender::new(Vec::new()),
    });
    let tab = || Tab::Firefox {
        hub: hub.clone(),
        context: context.clone(),
        traffic: traffic.clone(),
    };
    let loaders = (0..LOADERS).map(|_| tab()).collect();
    let listen = async {
        while let Some(event) = events.recv().await {
            traffic.add(&event, &context);
        }
        Err("The browser went away".to_string())
    };
    tokio::select! {
        saved = save(tab(), loaders, script, scroll) => saved,
        gone = listen => gone,
    }
}

/// Undoes what saving changed in Firefox, however it ended.
struct Collecting {
    hub: Arc<BidiHub>,
    collector: Value,
    context: String,
}

impl Drop for Collecting {
    fn drop(&mut self) {
        let (hub, collector, context) = (
            self.hub.clone(),
            self.collector.take(),
            std::mem::take(&mut self.context),
        );
        tokio::spawn(async move {
            let _ = hub
                .call(
                    "network.setCacheBehavior",
                    json!({ "cacheBehavior": "default", "contexts": [context] }),
                )
                .await;
            let _ = hub
                .call(
                    "network.removeDataCollector",
                    json!({ "collector": collector }),
                )
                .await;
        });
    }
}

async fn save(
    mut tab: Tab,
    tabs: Vec<Tab>,
    script: &str,
    scroll: bool,
) -> Result<SavedPage, String> {
    tab.run(format!("{script}\n;globalThis.singlefile = singlefile; 0"))
        .await?;
    let page_js = &PAGE_JS[PAGE_JS.find("(privateFields").unwrap_or(0)..];
    let firefox = matches!(tab, Tab::Firefox { .. });
    tab.run(format!(
        "({})({}, {scroll}, {firefox}); 0",
        page_js.trim_end(),
        json!(private_fields())
    ))
    .await?;

    let (jobs, queue) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let queue = Arc::new(Mutex::new(queue));
    let total = Arc::new(AtomicU64::new(0));
    // Dropped (and with it stopped) with this function.
    let mut loaders = tokio::task::JoinSet::new();
    for mut tab in tabs {
        let (queue, total) = (queue.clone(), total.clone());
        loaders.spawn(async move {
            loop {
                let job = queue.lock().await.recv().await;
                let Some(job) = job else { return Ok(()) };
                tab.load(&job, &total).await?;
            }
        });
    }
    let end = loop {
        let step = tokio::select! {
            step = tab.ask("bdSave.next()") => step?,
            // They run until the end: one that stops could not reach the page.
            Some(gone) = loaders.join_next() => {
                return Err(match gone {
                    Ok(Err(e)) => e,
                    _ => "The page went away".into(),
                });
            }
        };
        for job in step["load"].as_array().into_iter().flatten() {
            let _ = jobs.send(job.clone());
        }
        if step["done"] == true {
            break step;
        }
    };
    if let Some(e) = end["error"].as_str() {
        return Err(e.to_string());
    }
    let mut html = String::new();
    let mut at = json!(0);
    while !at.is_null() {
        let mut piece = tab.ask(&format!("bdSave.html({at})")).await?;
        html.push_str(piece["text"].as_str().ok_or("The page went away")?);
        at = piece["next"].take();
    }
    if let Tab::Chromium { cdp, .. } = tab {
        cdp.close().await;
    }
    let title = end["title"].as_str().unwrap_or_default().to_string();
    let day = end["day"].as_str().unwrap_or_default();
    Ok(SavedPage {
        name: format!("{}-{day}.html", file_stem(&title)),
        title,
        url: end["url"].as_str().unwrap_or_default().to_string(),
        html,
        files: end["files"].as_u64().unwrap_or(0),
        failed: end["failed"].as_u64().unwrap_or(0),
    })
}

fn web_address(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// `title` as part of a file name.
pub(crate) fn file_stem(title: &str) -> String {
    let words: Vec<String> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let stem: String = words.join("-").chars().take(50).collect();
    match stem.trim_end_matches('-') {
        "" => "page".into(),
        stem => stem.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_come_from_the_title() {
        assert_eq!(
            file_stem("FlexiSpot E1: 120 kg / weiß"),
            "flexispot-e1-120-kg-weiß"
        );
        assert_eq!(file_stem("../../etc"), "etc");
        assert_eq!(file_stem(" … "), "page");
        assert!(file_stem(&"ab ".repeat(99)).chars().count() <= 50);
    }

    #[test]
    fn only_web_addresses_are_loaded() {
        assert!(web_address("https://example.org/a.png"));
        for url in ["file:///etc/passwd", "chrome://version", "a.png", ""] {
            assert!(!web_address(url), "{url}");
        }
    }

    #[test]
    fn pieces_are_whole() {
        let body = "ä".repeat(PIECE);
        let all = pieces(&body);
        assert!(all.len() > 1 && all.iter().all(|p| p.len() <= PIECE));
        assert_eq!(all.concat(), body);
        assert_eq!(pieces(&"QUJD".repeat(PIECE))[0].len() % 4, 0);
        assert!(pieces("").is_empty());
    }

    #[test]
    fn text_firefox_decoded_is_utf8() {
        let list = json!([{ "name": "Content-Type", "value": { "type": "string", "value": "text/css; charset=latin1" } }]);
        assert_eq!(
            bidi_headers(&list, true)["content-type"],
            "text/css; charset=utf-8"
        );
        assert_eq!(
            bidi_headers(&list, false)["content-type"],
            "text/css; charset=latin1"
        );
    }

    #[test]
    fn an_answer_is_found_after_its_redirects() {
        let event = |method: &str, id: &str, url: &str, status: u64| json!({ "method": method, "params": { "request": { "request": id, "url": url }, "response": { "status": status } } });
        let events = [
            event(
                "network.responseCompleted",
                "1",
                "https://a.example/other",
                200,
            ),
            event("network.responseCompleted", "2", "https://a.example/x", 302),
            event("network.responseCompleted", "2", "https://b.example/x", 200),
        ];
        let id = request_for(&events, "http://a.example/x#part").unwrap();
        assert_eq!(id, "2");
        assert_eq!(ending(&events, &id), Some(&events[2]));
        assert_eq!(ending(&events[..2], &id), None);
        assert_eq!(request_for(&events, "https://a.example/none"), None);
    }

    #[test]
    fn card_and_code_fields_are_private() {
        let fields = private_fields();
        for field in [
            "input[type=password]",
            "[autocomplete^=cc-]",
            "[autocomplete=one-time-code]",
        ] {
            assert!(fields.contains(field), "{field}");
        }
    }
}
