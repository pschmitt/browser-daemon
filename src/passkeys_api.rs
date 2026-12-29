//! Passkey, autofill and secret-agent handlers.

use super::*;

#[derive(Deserialize)]
pub(crate) struct PasskeyRequest {
    pub(crate) page_id: String,
    pub(crate) rp_id: String,
    /// true: only look up which vault entry would be used (or that it's locked).
    #[serde(default)]
    pub(crate) find: bool,
    /// Vault entry id, when several entries hold a passkey for the site.
    #[serde(default)]
    pub(crate) entry: Option<String>,
    /// Sign the request's challenge (base64url) instead of injecting the passkey
    /// (Firefox: the page answers navigator.credentials.get() with the result).
    #[serde(default)]
    pub(crate) challenge: Option<String>,
    #[serde(default)]
    pub(crate) allow: Vec<String>,
    /// A registration (`navigator.credentials.create()`): the page's creation
    /// options (binary fields base64url) go to the secret agent, which creates
    /// the passkey in `entry` (a vault id), or in a new login (`new_entry`).
    /// `replace`: the entry's passkey for the site may be replaced.
    #[serde(default)]
    pub(crate) create: bool,
    #[serde(default)]
    pub(crate) options: Option<serde_json::Value>,
    #[serde(default)]
    pub(crate) replace: bool,
    #[serde(default)]
    pub(crate) new_entry: bool,
}

/// A passkey approved in the live view: the secret agent puts it into the page.
/// Answers right away with the request's id; its progress is at /api/passkey/{id}.
pub(crate) async fn api_session_passkey(
    AxumPath(id): AxumPath<Uuid>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PasskeyRequest>,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    let session = state
        .sessions
        .read()
        .await
        .get(&id)
        .cloned()
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Session not found"))?;
    state.vault_denied(&session)?;
    session.activity.touch();
    let kind = match (req.find, req.create, &req.challenge) {
        (true, _, _) => "find",
        (false, true, _) => "create",
        (false, false, Some(_)) => "assert",
        (false, false, None) => "inject",
    };
    let creation = if kind == "create" {
        Some(creation_options(&req)?)
    } else {
        None
    };
    // The page comes from the browser's own page list, never from what the caller
    // says, and must be one of this session's. The origin to sign for and the rp_id
    // follow from it: a page must not obtain an assertion for another site.
    let (_, page) = lookup_page(&state, &req.page_id, Some(id))
        .await
        .map_err(|_| api_error(StatusCode::NOT_FOUND, "Page not found in this session"))?;
    let page_url = url::Url::parse(&page.url)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "The page has no web origin"))?;
    let rp_id = req.rp_id.trim().trim_end_matches('.').to_ascii_lowercase();
    if !secrets::rp_id_valid_for(page_url.host_str().unwrap_or_default(), &rp_id) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            format!("The page is not on {rp_id} or a subdomain of it"),
        ));
    }
    let origin =
        matches!(kind, "assert" | "create").then(|| page_url.origin().ascii_serialization());
    if !req.find {
        info!(session_id = %id, rp_id = %rp_id, kind, "Passkey approved in the live view");
    }
    let signing = passkeys::Signing {
        origin,
        challenge: req.challenge,
        allow: req.allow,
        // The relying party is the one checked above, whatever the options say.
        options: creation.map(|mut options| {
            if let Some(object) = options.as_object_mut() {
                let rp = object.entry("rp").or_insert_with(|| serde_json::json!({}));
                if let Some(rp) = rp.as_object_mut() {
                    rp.insert("id".into(), serde_json::json!(rp_id));
                } else {
                    *rp = serde_json::json!({ "id": rp_id });
                }
            }
            options
        }),
        replace: req.replace,
        new_entry: req.new_entry,
    };
    let request = state
        .passkeys
        .start(req.page_id, rp_id, kind, req.entry, signing)
        .map_err(|e| api_error(StatusCode::SERVICE_UNAVAILABLE, &e))?;
    Ok(Json(serde_json::json!({ "request": request })))
}

/// The creation options of a registration request, checked for what the secret
/// agent needs: an object of reasonable size, and an entry or a new login.
fn creation_options(req: &PasskeyRequest) -> Result<serde_json::Value, ApiError> {
    let options = req
        .options
        .clone()
        .filter(|o| o.is_object() && o.to_string().len() <= 64 * 1024)
        .ok_or_else(|| {
            api_error(
                StatusCode::BAD_REQUEST,
                "A registration needs the page's creation options",
            )
        })?;
    let entry = req.entry.as_deref().is_some_and(|e| !e.trim().is_empty());
    if entry == req.new_entry {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Name the vault entry that receives the passkey, or ask for a new login (not both)",
        ));
    }
    if req.new_entry && req.replace {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "A new login has no passkey to replace",
        ));
    }
    Ok(options)
}

/// A passkey approved in the live view of a shared browser's tab (with control):
/// the secret agent signs the page's challenge and the page's hook answers with it (the
/// browser's own authenticator is never touched). The origin and site come from the
/// tab's address as the browser reports it.
pub(crate) async fn api_extension_passkey(
    AxumPath((id, tab)): AxumPath<(Uuid, u32)>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PasskeyRequest>,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    state.node_vault_denied()?;
    let shared = crate::extension::controlled(&state, id, tab)?;
    let kind = match (req.find, &req.challenge) {
        (true, _) => "find",
        (false, Some(_)) => "assert",
        (false, None) => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "A shared browser's passkey needs the page's challenge",
            ))
        }
    };
    let page_url = url::Url::parse(&shared.url)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "The page has no web origin"))?;
    let rp_id = req.rp_id.trim().trim_end_matches('.').to_ascii_lowercase();
    if !secrets::rp_id_valid_for(page_url.host_str().unwrap_or_default(), &rp_id) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            format!("The page is not on {rp_id} or a subdomain of it"),
        ));
    }
    if !req.find {
        info!(browser = %id, rp_id = %rp_id, "Passkey approved in a shared browser's live view");
    }
    let signing = passkeys::Signing {
        origin: (kind == "assert").then(|| page_url.origin().ascii_serialization()),
        challenge: req.challenge,
        allow: req.allow,
        ..passkeys::Signing::default()
    };
    let request = state
        .passkeys
        .start(
            crate::extension::page_id(id, tab),
            rp_id,
            kind,
            req.entry,
            signing,
        )
        .map_err(|e| api_error(StatusCode::SERVICE_UNAVAILABLE, &e))?;
    Ok(Json(serde_json::json!({ "request": request })))
}

#[derive(Deserialize)]
pub(crate) struct AutofillRequest {
    pub(crate) page_id: String,
    /// Vault entry id to fill; without one, the entries for the page's site are listed.
    #[serde(default)]
    pub(crate) entry: Option<String>,
    /// Fields of the entry to fill (default: username and password).
    #[serde(default)]
    pub(crate) fields: Vec<String>,
    /// Listing: unlock the vault (from the phone) if it's locked.
    #[serde(default)]
    pub(crate) unlock: bool,
    /// Listing: search the whole vault for this instead.
    #[serde(default)]
    pub(crate) query: Option<String>,
    /// Listing: unlock the vault with this master password (typed in the view).
    #[serde(default)]
    pub(crate) password: Option<passkeys::Secret>,
    /// Filling: the user confirmed an entry that isn't saved for the site.
    #[serde(default)]
    pub(crate) any_site: bool,
    /// With `entry`: copy its value (the first of `fields` it has) for the
    /// viewer's clipboard instead of filling the page.
    #[serde(default)]
    pub(crate) copy: bool,
}

/// The page's host and its address without query and fragment (what rbw's
/// URI matching looks at), from the browser's own page list.
fn page_address(url: &str) -> Result<(String, String), ApiError> {
    let mut url = url::Url::parse(url)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "The page is not on a website"))?;
    url.set_query(None);
    url.set_fragment(None);
    let _ = url.set_username("");
    let _ = url.set_password(None);
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    Ok((host, url.to_string()))
}

/// The vault button of the live view: list the logins for the page's site, or
/// fill one. The site is the page's host as the browser has it, never what the
/// view says. Answers with the request's id, polled at /api/passkey/{id}.
pub(crate) async fn api_session_autofill(
    AxumPath(id): AxumPath<Uuid>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AutofillRequest>,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    state.vault_check(id).await?;
    let (_, page) = lookup_page(&state, &req.page_id, Some(id))
        .await
        .map_err(|_| api_error(StatusCode::NOT_FOUND, "Page not found in this session"))?;
    let (host, page_url) = page_address(&page.url)?;
    if let Some(session) = state.sessions.read().await.get(&id) {
        session.activity.touch();
    }
    if req.entry.is_some() {
        info!(
            session_id = %id,
            host = %host,
            any_site = req.any_site,
            copy = req.copy,
            "Vault entry picked in the live view"
        );
    }
    let password = req.password.filter(|p| !p.0.is_empty());
    if password.is_some() {
        info!(session_id = %id, host = %host, "Vault unlock with the master password asked in the live view");
    }
    let limit = if req.fields.first().is_some_and(|f| f == "__agent_lookup__") {
        4096
    } else {
        100
    };
    let query = req
        .query
        .map(|q| q.trim().chars().take(limit).collect::<String>())
        .filter(|q| !q.is_empty());
    let fields = if req.fields.is_empty() {
        vec!["username".into(), "password".into()]
    } else {
        req.fields
    };
    let request = state
        .passkeys
        .start_autofill(
            req.page_id,
            host.clone(),
            passkeys::Autofill {
                session: Some(id),
                entry: req.entry,
                fields,
                unlock: req.unlock,
                query,
                password,
                any_site: req.any_site,
                copy: req.copy,
                url: Some(page_url.clone()),
            },
        )
        .map_err(|e| api_error(StatusCode::SERVICE_UNAVAILABLE, &e))?;
    Ok(Json(
        serde_json::json!({ "request": request, "host": host }),
    ))
}

/// The vault button in the live view of a shared browser's tab (with control):
/// as `api_session_autofill`, for the site the browser reports for the tab.
pub(crate) async fn api_extension_autofill(
    AxumPath((id, tab)): AxumPath<(Uuid, u32)>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AutofillRequest>,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    state.node_vault_denied()?;
    let shared = crate::extension::controlled(&state, id, tab)?;
    let (host, page_url) = page_address(&shared.url)?;
    if req.password.is_some() {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "A master password is not taken for a shared browser's tab: unlock from the phone",
        ));
    }
    if req.entry.is_some() {
        info!(browser = %id, host = %host, any_site = req.any_site, copy = req.copy, "Vault entry picked in a shared browser's live view");
    }
    let query = req
        .query
        .map(|q| q.trim().chars().take(100).collect::<String>())
        .filter(|q| !q.is_empty());
    let fields = if req.fields.is_empty() {
        vec!["username".into(), "password".into()]
    } else {
        req.fields
    };
    let request = state
        .passkeys
        .start_autofill(
            crate::extension::page_id(id, tab),
            host.clone(),
            passkeys::Autofill {
                session: None,
                entry: req.entry,
                fields,
                unlock: req.unlock,
                query,
                password: None,
                any_site: req.any_site,
                copy: req.copy,
                url: Some(page_url.clone()),
            },
        )
        .map_err(|e| api_error(StatusCode::SERVICE_UNAVAILABLE, &e))?;
    Ok(Json(
        serde_json::json!({ "request": request, "host": host }),
    ))
}

/// The secret agent's fill for a shared browser's tab (see `api_page_autofill`).
async fn extension_page_autofill(
    state: &AppState,
    page_id: &str,
    (id, tab): (Uuid, u32),
    req: PageAutofill,
) -> Result<Vec<String>, ApiError> {
    let shared = crate::extension::controlled(state, id, tab)?;
    let page = url::Url::parse(&shared.url).ok();
    if page
        .as_ref()
        .and_then(|u| u.host_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
        != Some(req.host.to_ascii_lowercase().as_str())
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            format!("The page is not on {} anymore", req.host),
        ));
    }
    let uris = if req.any_site {
        let origin = page
            .map(|u| u.origin().ascii_serialization())
            .filter(|o| o.starts_with("http"))
            .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "The page is not on a website"))?;
        vec![secrets::Uri {
            uri: origin,
            match_type: Some(1),
        }]
    } else {
        req.uris
    };
    if !secrets::url_matches(&shared.url, &uris) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            format!("The entry is not for {}", req.host),
        ));
    }
    if !state
        .passkeys
        .authorize_fill(req.request, page_id, &req.host, None)
    {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "No approved fill request for this page",
        ));
    }
    shared
        .fill(move |u: &str| secrets::url_matches(u, &uris), &req.creds)
        .await
}

#[derive(Deserialize)]
pub(crate) struct PageAutofill {
    /// The "fill" request this answers: only one the agent took, for this page and
    /// host, and only once.
    pub(crate) request: Uuid,
    /// The page must still be on this host (the one the entry was checked for).
    pub(crate) host: String,
    /// The entry's URIs: only frames on these sites are filled.
    pub(crate) uris: Vec<secrets::Uri>,
    /// The entry is not saved for the site and was picked anyway (the agent
    /// told the user): only the page's own site is filled, then.
    #[serde(default)]
    pub(crate) any_site: bool,
    #[serde(flatten)]
    pub(crate) creds: autofill::Creds,
}

/// The secret agent fills a vault entry into a page (see autofill.rs). The
/// values are never logged.
pub(crate) async fn api_page_autofill(
    AxumPath(page_id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PageAutofill>,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    if let Some(shared) = crate::extension::parse_page_id(&page_id) {
        state.node_vault_denied()?;
        let filled = extension_page_autofill(&state, &page_id, shared, req).await?;
        if filled.is_empty() {
            return Err(api_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "No login form found on this page",
            ));
        }
        return Ok(Json(serde_json::json!({ "filled": filled })));
    }
    let (_, page) = lookup_page(&state, &page_id, None)
        .await
        .map_err(|e| api_error(StatusCode::NOT_FOUND, e))?;
    let actual = url::Url::parse(&page.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
    if actual.as_deref() != Some(req.host.to_ascii_lowercase().as_str()) {
        return Err(api_error(
            StatusCode::CONFLICT,
            format!("The page is not on {} anymore", req.host),
        ));
    }
    let uris = if req.any_site {
        let origin = url::Url::parse(&page.url)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .filter(|o| o.starts_with("http"))
            .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "The page is not on a website"))?;
        vec![secrets::Uri {
            uri: origin,
            match_type: Some(1),
        }]
    } else {
        req.uris
    };
    if !secrets::url_matches(&page.url, &uris) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            format!("The entry is not for {}", req.host),
        ));
    }
    if !state
        .passkeys
        .authorize_fill(req.request, &page_id, &req.host, page.session_id)
    {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "No approved fill request for this page",
        ));
    }
    let sid = page
        .session_id
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Page not found"))?;
    let session = state
        .sessions
        .read()
        .await
        .get(&sid)
        .cloned()
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Session not found"))?;
    state.vault_denied(&session)?;
    session.activity.touch();
    let frame_ok = move |u: &str| secrets::url_matches(u, &uris);
    let filled = match session.bidi {
        Some(ref hub) => autofill::fill_firefox(hub, &page_id, frame_ok, &req.creds).await,
        None => {
            let ws_url = format!("ws://127.0.0.1:{}/devtools/page/{}", session.port, page_id);
            autofill::fill_chromium(&ws_url, frame_ok, &req.creds).await
        }
    }
    .map_err(|e| api_error(StatusCode::BAD_GATEWAY, e))?;
    if filled.is_empty() {
        return Err(api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "No login form found on this page",
        ));
    }
    Ok(Json(serde_json::json!({ "filled": filled })))
}

pub(crate) async fn api_passkey_status(
    AxumPath(req): AxumPath<Uuid>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    state
        .passkeys
        .status(req)
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "No such passkey request"))
}

#[derive(Deserialize)]
pub(crate) struct PasskeyNote {
    pub(crate) note: String,
}

pub(crate) async fn api_secret_agent_note(
    AxumPath(req): AxumPath<Uuid>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(n): Json<PasskeyNote>,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    Ok(if state.passkeys.note(req, n.note) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::GONE
    })
}

pub(crate) async fn api_secret_agent_next(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    state.check_auth(&headers)?;
    let rbw = headers
        .get("X-Rbw-Version")
        .and_then(|v| v.to_str().ok())
        .filter(|v| {
            v.len() <= 32
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c))
        })
        .map(str::to_string);
    // Where the agent runs: it serves other nodes than its own as well.
    if let Some(host) = headers
        .get("X-Vault-Host")
        .and_then(|v| v.to_str().ok())
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 64
                && v.chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))
        })
    {
        state.passkeys.set_agent_host(host.to_string());
    }
    Ok(
        match state.passkeys.next(Duration::from_secs(25), rbw).await {
            Some(req) => Json(req).into_response(),
            None => StatusCode::NO_CONTENT.into_response(),
        },
    )
}

/// Whether a secret agent is running and which rbw it uses, for the live view's
/// version warning.
pub(crate) async fn api_secret_agent_info(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    Ok(Json(serde_json::json!({
        "running": state.passkeys.agent_running(),
        "rbw": state.passkeys.agent_rbw(),
        "host": state.passkeys.agent_host(),
    })))
}

pub(crate) async fn api_secret_agent_done(
    AxumPath(req): AxumPath<Uuid>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(outcome): Json<passkeys::Outcome>,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    Ok(if state.passkeys.complete(req, outcome) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::GONE
    })
}

#[derive(Deserialize)]
pub(crate) struct AgentPasskeyRequest {
    /// Relying parties (sites) to sign in to, each with its subdomains; `*` for
    /// any. Empty: disarm.
    #[serde(default)]
    pub(crate) sites: Vec<String>,
    /// How long to stay armed (default 5 minutes, at most 30).
    #[serde(default)]
    pub(crate) seconds: Option<u64>,
    /// Which passkey to use when a site has several: a vault entry's name or id,
    /// or its username.
    #[serde(default)]
    pub(crate) account: Option<String>,
    /// Only report the state of the sign-ins (armed or not, how the last went).
    #[serde(default)]
    pub(crate) status: bool,
    /// Registration (`create()`) instead of sign-in: arm for one site and vault
    /// entry, or ask how it went (`status`), or disarm (`seconds` 0).
    #[serde(default)]
    pub(crate) create: Option<AgentCreateRequest>,
}

#[derive(Deserialize)]
pub(crate) struct AgentCreateRequest {
    /// The vault login (id or name) that receives the passkey.
    #[serde(default)]
    pub(crate) entry: String,
    /// The site (relying party, with its subdomains) to register on.
    #[serde(default)]
    pub(crate) site: String,
    /// May replace the entry's existing passkey for the site.
    #[serde(default)]
    pub(crate) replace: bool,
    /// Keep answering registrations until the time is up (default: one).
    #[serde(default)]
    pub(crate) repeat: bool,
    /// Only report the state (armed or not, how the last one went).
    #[serde(default)]
    pub(crate) status: bool,
}

/// Arms a Chromium session for an AI agent's passkey sign-ins (see
/// agent_passkeys.rs): until the time is up, the secret agent signs every
/// passkey request of its pages on the given sites.
pub(crate) async fn api_session_agent_passkey(
    AxumPath(id): AxumPath<Uuid>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AgentPasskeyRequest>,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    let session = state
        .sessions
        .read()
        .await
        .get(&id)
        .cloned()
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Session not found"))?;
    state.vault_denied(&session)?;
    if session.bidi.is_some() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Agent passkeys need a Chromium session",
        ));
    }
    let browser_ws = format!(
        "ws://127.0.0.1:{}/{}",
        session.port,
        session.ws_path.trim_start_matches('/')
    );
    if let Some(create) = &req.create {
        if create.status {
            return Ok(Json(state.agent_passkeys.create_state(id)));
        }
        let seconds = req
            .seconds
            .unwrap_or(300)
            .min(crate::agent_passkeys::MAX_ARMED.as_secs());
        if seconds == 0 {
            state.agent_passkeys.disarm_create(id);
            return Ok(Json(state.agent_passkeys.create_state(id)));
        }
        let site = create
            .site
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let entry = create.entry.trim().to_string();
        if site.is_empty()
            || site == "*"
            || !site
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "Name the one site to register on (no wildcard)",
            ));
        }
        if entry.is_empty()
            || entry.len() > 256
            || entry.starts_with('-')
            || entry.chars().any(char::is_control)
        {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "Name the vault entry that receives the passkey",
            ));
        }
        if !state.passkeys.agent_running() {
            return Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "No secret agent is running for this node",
            ));
        }
        session.activity.touch();
        info!(session_id = %id, site = %site, seconds, "Agent passkey registration armed");
        state.agent_passkeys.arm_create(
            state.passkeys.clone(),
            id,
            browser_ws,
            crate::agent_passkeys::CreateArm::new(
                entry,
                site,
                std::time::Instant::now() + std::time::Duration::from_secs(seconds),
                create.replace,
                !create.repeat,
            ),
        );
        return Ok(Json(state.agent_passkeys.create_state(id)));
    }
    if req.status {
        return Ok(Json(state.agent_passkeys.sign_state(id)));
    }
    let account = req
        .account
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty());
    if account.as_ref().is_some_and(|a| a.len() > 256) {
        return Err(api_error(StatusCode::BAD_REQUEST, "Not an account"));
    }
    let sites: Vec<String> = req
        .sites
        .iter()
        .map(|s| s.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(bad) = sites.iter().find(|s| {
        *s != "*"
            && !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    }) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("Not a site: {bad}"),
        ));
    }
    if !sites.is_empty() && !state.passkeys.agent_running() {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "No secret agent is running for this node",
        ));
    }
    let seconds = req
        .seconds
        .unwrap_or(300)
        .min(crate::agent_passkeys::MAX_ARMED.as_secs());
    session.activity.touch();
    info!(session_id = %id, sites = ?sites, seconds, "Agent passkeys requested");
    state.agent_passkeys.arm(
        state.passkeys.clone(),
        id,
        browser_ws,
        sites.clone(),
        account,
        std::time::Instant::now() + std::time::Duration::from_secs(seconds),
    );
    Ok(Json(
        serde_json::json!({ "sites": sites, "seconds": if sites.is_empty() { 0 } else { seconds } }),
    ))
}

#[cfg(test)]
mod create_tests {
    use super::*;

    fn request(entry: Option<&str>, new_entry: bool, replace: bool) -> PasskeyRequest {
        serde_json::from_value(serde_json::json!({
            "page_id": "1", "rp_id": "example.org", "create": true,
            "options": { "challenge": "AQID" },
            "entry": entry, "new_entry": new_entry, "replace": replace,
        }))
        .unwrap()
    }

    #[test]
    fn a_registration_targets_an_entry_or_a_new_login() {
        assert!(creation_options(&request(Some("abc"), false, true)).is_ok());
        assert!(creation_options(&request(None, true, false)).is_ok());
        assert!(creation_options(&request(None, false, false)).is_err());
        assert!(creation_options(&request(Some("abc"), true, false)).is_err());
        assert!(
            creation_options(&request(None, true, true)).is_err(),
            "nothing to replace"
        );
    }

    #[test]
    fn a_registration_needs_the_pages_options() {
        let mut r = request(Some("abc"), false, false);
        r.options = None;
        assert!(creation_options(&r).is_err());
    }
}
