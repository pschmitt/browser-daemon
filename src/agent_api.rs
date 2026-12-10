//! `GET /api/sessions/{id}/agent?rp_id=<site>`: what the live view needs to
//! know about an AI agent working in the session, to tell who a page's passkey
//! request, file chooser or dialog is for (see docs/live-view.md#agent-or-person).
//!
//! Answers how long ago the agent last acted on a page (`agent_ms_ago`, null if
//! it never has; input, navigation, a dialog or file answer: see idle.rs) and,
//! with `rp_id`, whether it is armed for passkey sign-ins (`passkey_armed`) or a
//! registration (`create_armed`) on that site. Nothing secret: no entry names.

use super::*;

#[derive(Deserialize)]
pub(crate) struct AgentQuery {
    #[serde(default)]
    rp_id: Option<String>,
}

pub(crate) async fn api_session_agent(
    AxumPath(id): AxumPath<Uuid>,
    Query(q): Query<AgentQuery>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    state.check_auth(&headers)?;
    let session = state
        .sessions
        .read()
        .await
        .get(&id)
        .cloned()
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Session not found"))?;
    let rp_id = q
        .rp_id
        .map(|s| s.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let (passkey_armed, create_armed) = rp_id
        .as_deref()
        .map(|rp| state.agent_passkeys.armed_for(id, rp))
        .unwrap_or_default();
    Ok(Json(serde_json::json!({
        "agent_ms_ago": session.activity.agent_ms_ago(),
        "passkey_armed": passkey_armed,
        "create_armed": create_armed,
    })))
}
