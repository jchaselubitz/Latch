//! The attention query routes.
//!
//! Incidents, their journal, the preferences and what clearing removes are
//! the owner's [`Service`]; these handlers only authenticate nothing (the
//! middleware already checked the grant the route table names), decode a
//! request and map a refusal to an HTTP status. Reads sit at the observe
//! grant, an acknowledgement at interact, and preferences, per-session
//! settings and clear at control.

use std::time::Duration;

use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use super::{ApiError, AppState, DeviceContext};
use crate::attention::contract::{
    AttentionActorKind, AttentionCategory, AttentionNoteCode, AttentionPreferences,
    AttentionStatus, AttentionUrgency, AttentionWatchAgent,
};
use crate::attention::ListFilter;
use crate::cli::attention::service::{
    actor_ref_for_device, Service, ServiceError, DEFAULT_EVENTS_LIMIT, LOCAL_ACTOR,
    MAX_EVENTS_LIMIT,
};
use crate::cli::json::AttentionClearScope;

/// The largest body any attention route reads. The paired proxy buffers a
/// whole request under 32 KiB; a preferences document stays well inside it.
const MAX_BODY_BYTES: usize = 24 * 1024;

fn service(state: &AppState) -> Result<Service, ApiError> {
    state.incidents.clone().ok_or_else(|| {
        ApiError::coded(
            StatusCode::SERVICE_UNAVAILABLE,
            "attention_unavailable",
            "this gateway is not recording attention (the watchdog is off or its store could not be opened)",
        )
    })
}

fn refusal(error: ServiceError) -> ApiError {
    let status = match &error {
        ServiceError::NotFound(_) | ServiceError::NoDestination(_) => StatusCode::NOT_FOUND,
        ServiceError::Resolved(_)
        | ServiceError::DestinationRevoked(_)
        | ServiceError::DestinationPaused(_) => StatusCode::CONFLICT,
        ServiceError::Invalid(_) | ServiceError::InvalidCursor => StatusCode::BAD_REQUEST,
        ServiceError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
        ServiceError::Callback(_) => StatusCode::BAD_GATEWAY,
    };
    // Messages name the request's own values at most; they carry no path or
    // session content.
    ApiError::coded(status, error.code(), error.to_string())
}

fn invalid(message: &str) -> ApiError {
    ApiError::coded(StatusCode::BAD_REQUEST, "invalid_request", message)
}

/// Decodes `a,b,c` into enum values by their wire spelling.
fn csv<T: serde::de::DeserializeOwned>(
    value: Option<&str>,
    what: &str,
) -> Result<Vec<T>, ApiError> {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(Vec::new());
    };
    value
        .split(',')
        .map(|item| {
            serde_json::from_value(serde_json::Value::String(item.trim().to_owned()))
                .map_err(|_| invalid(&format!("unknown {what}")))
        })
        .collect()
}

fn body<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, ApiError> {
    if bytes.len() > MAX_BODY_BYTES {
        return Err(ApiError::coded(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_request",
            "request is too large",
        ));
    }
    serde_json::from_slice(bytes).map_err(|_| invalid("request is malformed"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ListQuery {
    status: Option<String>,
    category: Option<String>,
    urgency: Option<String>,
    session_ref: Option<String>,
}

/// `GET /v2/attention`: open incidents, with coverage and capacity.
pub(super) async fn list(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Response, ApiError> {
    let service = service(&state)?;
    let status = match query.status.as_deref() {
        None | Some("") => None,
        Some("open") => Some(AttentionStatus::Open),
        Some("resolved") => Some(AttentionStatus::Resolved),
        Some(_) => return Err(invalid("status must be open or resolved")),
    };
    let filter = ListFilter {
        status,
        categories: csv::<AttentionCategory>(query.category.as_deref(), "category")?,
        urgencies: csv::<AttentionUrgency>(query.urgency.as_deref(), "urgency")?,
        sessions: query
            .session_ref
            .map(|sessions| {
                sessions
                    .split(',')
                    .filter(|session| !session.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    };
    Ok(Json(service.list(&filter)).into_response())
}

/// `GET /v2/attention/{id}`: one incident, open or resolved.
pub(super) async fn incident(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    Ok(Json(service(&state)?.incident(&id).map_err(refusal)?).into_response())
}

#[derive(Deserialize)]
pub(super) struct HistoryQuery {
    page: Option<String>,
    limit: Option<usize>,
}

/// `GET /v2/attention/history`: resolved incidents, newest first, paged.
pub(super) async fn history(
    State(state): State<AppState>,
    Query(query): Query<HistoryQuery>,
) -> Result<Response, ApiError> {
    let page = service(&state)?
        .history(query.page.as_deref(), query.limit)
        .map_err(refusal)?;
    Ok(Json(page).into_response())
}

#[derive(Deserialize)]
pub(super) struct EventsQuery {
    after: Option<String>,
    limit: Option<usize>,
    /// Seconds to wait for news when there is none yet, at most 30.
    wait: Option<u64>,
}

/// `GET /v2/attention/events?after=<cursor>`: journal events after a
/// cursor, or `gap: true` with a snapshot when the cursor is from another
/// epoch or older than retention. With `wait=<seconds>` the request is a
/// long poll that answers as soon as there is an event, a gap, or the
/// deadline.
pub(super) async fn events(
    State(state): State<AppState>,
    Query(query): Query<EventsQuery>,
) -> Result<Response, ApiError> {
    let service = service(&state)?;
    if query
        .limit
        .is_some_and(|limit| limit == 0 || limit > MAX_EVENTS_LIMIT)
    {
        return Err(invalid("limit is out of range"));
    }
    let wait = Duration::from_secs(query.wait.unwrap_or(0));
    let response = service
        .events(
            query.after.as_deref(),
            Some(query.limit.unwrap_or(DEFAULT_EVENTS_LIMIT)),
            wait,
        )
        .await
        .map_err(refusal)?;
    Ok(Json(response).into_response())
}

/// `GET /v2/attention/preferences`.
pub(super) async fn preferences(State(state): State<AppState>) -> Result<Response, ApiError> {
    Ok(Json(service(&state)?.preferences()).into_response())
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AcknowledgeRequest {
    note: Option<AttentionNoteCode>,
}

/// `POST /v2/attention/{id}/acknowledge`: records that this device's person
/// is looking. Never resolves the incident and never approves anything.
pub(super) async fn acknowledge(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceContext>,
    Path(id): Path<String>,
    bytes: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let service = service(&state)?;
    let request: AcknowledgeRequest = if bytes.is_empty() {
        AcknowledgeRequest::default()
    } else {
        body(&bytes)?
    };
    let actor = device
        .0
        .as_deref()
        .map_or_else(|| LOCAL_ACTOR.to_owned(), actor_ref_for_device);
    let incident = tokio::task::spawn_blocking(move || {
        service.acknowledge(&id, AttentionActorKind::Person, &actor, request.note)
    })
    .await
    .map_err(|_| super::internal("acknowledge attention"))?
    .map_err(refusal)?;
    Ok(Json(incident).into_response())
}

/// `PUT /v2/attention/preferences`: replaces the supplied preferences.
pub(super) async fn set_preferences(
    State(state): State<AppState>,
    bytes: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let service = service(&state)?;
    let preferences: AttentionPreferences = body(&bytes)?;
    let stored = tokio::task::spawn_blocking(move || service.set_preferences(preferences))
        .await
        .map_err(|_| super::internal("set attention preferences"))?
        .map_err(refusal)?;
    Ok(Json(stored).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionAlertsRequest {
    enabled: bool,
}

/// `PUT /v2/attention/preferences/completion-alerts`: changes one preference.
pub(super) async fn set_completion_alerts(
    State(state): State<AppState>,
    bytes: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let service = service(&state)?;
    let request: CompletionAlertsRequest = body(&bytes)?;
    let stored =
        tokio::task::spawn_blocking(move || service.set_completion_alerts(request.enabled))
            .await
            .map_err(|_| super::internal("set completion alerts"))?
            .map_err(refusal)?;
    Ok(Json(stored).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MuteRequest {
    muted: bool,
}

/// `PUT /v2/attention/sessions/{session}/mute`: mutes or unmutes one
/// session. A muted incident stays open and listed; only notifications stop.
pub(super) async fn mute_session(
    State(state): State<AppState>,
    Path(session): Path<String>,
    bytes: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let service = service(&state)?;
    let request: MuteRequest = body(&bytes)?;
    let stored = tokio::task::spawn_blocking(move || service.mute_session(&session, request.muted))
        .await
        .map_err(|_| super::internal("mute attention session"))?
        .map_err(refusal)?;
    Ok(Json(stored).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchRequest {
    /// `claude` or `codex` reads the session's screen as that agent's;
    /// `null` goes back to automatic.
    agent: Option<AttentionWatchAgent>,
}

/// `PUT /v2/attention/sessions/{session}/watch`: how one session is watched.
pub(super) async fn watch_session(
    State(state): State<AppState>,
    Path(session): Path<String>,
    bytes: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let service = service(&state)?;
    let request: WatchRequest = body(&bytes)?;
    let stored =
        tokio::task::spawn_blocking(move || service.watch_session(&session, request.agent))
            .await
            .map_err(|_| super::internal("watch attention session"))?
            .map_err(refusal)?;
    Ok(Json(stored).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClearRequest {
    scope: AttentionClearScope,
}

/// `POST /v2/attention/clear`: `{"scope": "history"}` removes resolved
/// incidents and their events; `{"scope": "all"}` also removes open
/// incidents, outboxes and destination cursors under a new store epoch.
pub(super) async fn clear(
    State(state): State<AppState>,
    bytes: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let service = service(&state)?;
    let request: ClearRequest = body(&bytes)?;
    let report = tokio::task::spawn_blocking(move || service.clear(request.scope))
        .await
        .map_err(|_| super::internal("clear attention"))?
        .map_err(refusal)?;
    Ok(Json(report).into_response())
}
