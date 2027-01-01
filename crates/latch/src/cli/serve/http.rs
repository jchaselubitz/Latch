//! Protocol-major-2 HTTP and WebSocket gateway.

use std::net::SocketAddr;

use anyhow::Context;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;

mod attention;
mod authority;
mod commit_message;
mod git;
mod readiness;
mod shared_files;
mod uploads;
use super::attention::AttentionWatcher;
use super::auth::selected_subprotocol;
use super::contract::{
    AgentModelCatalog, CreateSessionRequest, GatewayFeatures, GatewayReadiness,
    ResumeSavedChatRequest, SessionAgent, SessionInstructionsSupport, OPERATION_RETENTION_SECONDS,
    REMOTE_ACCESS_SCHEMA_VERSION,
};
use super::conversation::{self, ConversationConnect, ConversationQuery};
use super::directory::{self, BrowseError};
use super::overlord::{self, OverlordPaths};
use super::routes::{Grant, RouteId, RouteSpec, ATTACHMENT_MAX_BYTES, ROUTES};
use super::terminal::{self, ResumeRegistry, TerminalConnect, TerminalQuery};
use super::ServeOptions;
use crate::cli::agent_models;
use crate::cli::attach::SessionLookupError;
use crate::cli::attention::service::Service;
use crate::cli::create::{self, RemoteSessionError, RemoteSessionRequest};
use crate::cli::json::{CapabilitiesReport, CreateReport, CreatedSession};
use crate::cli::manage::{self, InspectOptions, ListOptions, StopRequest};
use crate::cli::remote_access;
use crate::conversation::{ConversationHub, ConversationId, ConversationPhase};
use crate::session::paths::{LatchHome, SessionId};
#[cfg(test)]
use authority::apply_cors;
use authority::{add_cors, require_token};
use readiness::{gateway_instance_id, write_readiness};
use uploads::upload_attachment;

#[derive(Clone)]
struct AppState {
    home: LatchHome,
    drafts: commit_message::Drafts,
    token_file: std::path::PathBuf,
    latch_bin: std::path::PathBuf,
    gateway_instance_id: String,
    /// Also keeps the exclusive Hub writer lock alive for the gateway lifetime.
    conversation_hub: ConversationHub,
    /// Bounded resume grants for terminal surfaces handed to remote devices.
    terminal_resumes: ResumeRegistry,
    worktrees: super::git::WorktreeReferences,
    shared_cursors: super::shared_files::Cursors,
    /// Gateway-owned attention producer for watched sessions.
    attention: AttentionWatcher,
    /// The incident engine's shared operations. `None` when the watchdog is
    /// off or its store could not be opened: the attention routes then
    /// answer 503 and the capability is not advertised.
    incidents: Option<Service>,
}

/// Opaque device identity the loopback proxy proved for this request, or
/// `None` for a local client. Receipts and resume grants are scoped to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeviceContext(pub Option<String>);

fn is_device_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            code: "request_failed",
            message: message.into(),
        }
    }

    fn coded(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.code, "reason": self.message })),
        )
            .into_response()
    }
}

/// Binds and serves until SIGINT/SIGTERM.
pub async fn run(options: ServeOptions) -> anyhow::Result<()> {
    crate::cli::commit_message::headless_keychain()?;
    let gateway_instance_id = gateway_instance_id();
    let connector_home = options.home.clone();
    let hub_root = options.home.root().to_owned();
    // A headless watchdog owner started by `latch create` may hold the Hub
    // lock; it yields to the gateway (decision D1).
    let conversation_hub = crate::watchdog::owner::acquire_hub(&options.home, || {
        let connector_home = connector_home.clone();
        ConversationHub::with_connector_factory(
            hub_root.clone(),
            std::sync::Arc::new(move |id| {
                crate::conversation::connector_for_session(connector_home.clone(), id)
            }),
        )
    })?;
    let attention = AttentionWatcher::new(options.home.clone(), conversation_hub.clone());
    // Lives as long as the gateway: the runtime stops when this is dropped.
    let watchdog = crate::watchdog::owner::start_in_owner(&options.home, &conversation_hub)
        .unwrap_or_else(|error| {
            eprintln!("latch watchdog: not started: {error}");
            None
        });
    let incidents = watchdog.as_ref().and_then(|watchdog| watchdog.service());
    // Mode `on` moves blocker alerts to incidents before the legacy producer
    // starts; `shadow` and `off` keep today's push.
    if let Some(service) = incidents.as_ref() {
        attention.drive_incidents(service);
    }
    tokio::spawn(attention.clone().run());
    let _watchdog = watchdog;
    let state = AppState {
        drafts: commit_message::Drafts::default(),
        home: options.home,
        token_file: options.token_file,
        latch_bin: options.latch_bin,
        gateway_instance_id: gateway_instance_id.clone(),
        conversation_hub,
        terminal_resumes: ResumeRegistry::default(),
        worktrees: super::git::WorktreeReferences::default(),
        shared_cursors: super::shared_files::Cursors::default(),
        attention,
        incidents,
    };
    let app = router(state);

    let listener = TcpListener::bind(options.bind)
        .await
        .with_context(|| format!("cannot bind {}", options.bind))?;
    let addr = listener.local_addr()?;
    // A supervisor may terminate us immediately after reading readiness.
    // Install both handlers before publishing it so shutdown can hand off.
    let shutdown = shutdown_signal().context("cannot install gateway shutdown handlers")?;
    if let Some(path) = options.ready_file.as_deref() {
        write_readiness(
            path,
            &GatewayReadiness {
                format_version: REMOTE_ACCESS_SCHEMA_VERSION,
                address: addr.to_string(),
                url: format!("http://{addr}"),
                protocol_version: crate::engine::PROTOCOL_VERSION,
                gateway_instance_id,
            },
        )?;
    }
    eprintln!("latch serve listening on {addr}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
    .context("serve failed")
}

fn router(state: AppState) -> Router {
    let mut router = Router::<AppState>::new();
    for spec in ROUTES {
        router = register(router, *spec);
    }
    router
        .layer(middleware::from_fn_with_state(state.clone(), require_token))
        .layer(middleware::from_fn(add_cors))
        .with_state(state)
}

/// Builds the production router, including the token and grant middleware, for
/// tests that need a real socket rather than a hand-rolled handler.
///
/// `latch_bin` is what the terminal route spawns as its attach client, so a
/// test can substitute a stub that behaves like one — including exiting with
/// the kernel's release codes — without starting a real daemon.
#[cfg(test)]
pub(crate) fn test_router(
    home: LatchHome,
    token_file: std::path::PathBuf,
    conversation_hub: ConversationHub,
    latch_bin: std::path::PathBuf,
) -> Router {
    let attention = AttentionWatcher::new(home.clone(), conversation_hub.clone());
    router(AppState {
        drafts: commit_message::Drafts::default(),
        home,
        token_file,
        latch_bin,
        gateway_instance_id: "gw-test".to_owned(),
        conversation_hub,
        terminal_resumes: ResumeRegistry::default(),
        worktrees: super::git::WorktreeReferences::default(),
        shared_cursors: super::shared_files::Cursors::default(),
        attention,
        incidents: None,
    })
}

/// [`test_router`] with an incident engine behind the attention routes.
#[cfg(test)]
pub(crate) fn test_router_with_attention(
    home: LatchHome,
    token_file: std::path::PathBuf,
    conversation_hub: ConversationHub,
    latch_bin: std::path::PathBuf,
    incidents: Service,
) -> Router {
    let attention = AttentionWatcher::new(home.clone(), conversation_hub.clone());
    router(AppState {
        drafts: commit_message::Drafts::default(),
        home,
        token_file,
        latch_bin,
        gateway_instance_id: "gw-test".to_owned(),
        conversation_hub,
        terminal_resumes: ResumeRegistry::default(),
        worktrees: super::git::WorktreeReferences::default(),
        shared_cursors: super::shared_files::Cursors::default(),
        attention,
        incidents: Some(incidents),
    })
}

fn register(router: Router<AppState>, spec: RouteSpec) -> Router<AppState> {
    match spec.id {
        RouteId::Capabilities => router.route(spec.pattern, get(gateway_capabilities)),
        RouteId::Sessions => router.route(spec.pattern, get(list_sessions)),
        RouteId::CreateSession => router.route(spec.pattern, post(create_session)),
        RouteId::SavedChats => router.route(spec.pattern, get(saved_chats)),
        RouteId::SavedChatStatus => router.route(spec.pattern, get(saved_chat_status)),
        RouteId::ResumeSavedChat => router.route(spec.pattern, post(resume_saved_chat)),
        RouteId::Directories => router.route(spec.pattern, get(browse_directories)),
        RouteId::SharedRoots => router.route(spec.pattern, get(shared_files::roots)),
        RouteId::SharedDirectory => router.route(spec.pattern, get(shared_files::directory)),
        RouteId::SharedFilePreview => router.route(spec.pattern, get(shared_files::preview)),
        RouteId::Session => router.route(spec.pattern, get(inspect_session)),
        RouteId::Preview => router.route(spec.pattern, get(preview_session)),
        RouteId::StopSession => router.route(spec.pattern, post(stop_session)),
        RouteId::Terminal => router.route(spec.pattern, get(terminal_ws)),
        RouteId::Conversation => router.route(spec.pattern, get(conversation_ws)),
        RouteId::ConversationPreview => router.route(spec.pattern, get(conversation_preview)),
        RouteId::Attachments => router.route(spec.pattern, post(upload_attachment)),
        RouteId::AgentModels => router.route(spec.pattern, get(agent_models_catalog)),
        RouteId::NotificationKey => router.route(spec.pattern, put(set_notification_key)),
        RouteId::GitRepositories => router.route(spec.pattern, get(git::git_repositories)),
        RouteId::GitResolve => router.route(spec.pattern, get(git::git_resolve)),
        RouteId::GitWorktreeOpen => router.route(spec.pattern, get(git::git_worktree_open)),
        RouteId::GitWorktreeSummaries => {
            router.route(spec.pattern, get(git::git_worktree_summaries))
        }
        RouteId::GitWorktreeStatus => router.route(spec.pattern, get(git::git_worktree_status)),
        RouteId::GitWorktreeDiff => router.route(spec.pattern, get(git::git_worktree_diff)),
        RouteId::GitStatus => router.route(spec.pattern, get(git::git_status)),
        RouteId::GitDiff => router.route(spec.pattern, get(git::git_diff)),
        RouteId::GitBranches => router.route(spec.pattern, get(git::git_branches)),
        RouteId::GitStage => router.route(spec.pattern, post(git::git_stage)),
        RouteId::GitUnstage => router.route(spec.pattern, post(git::git_unstage)),
        RouteId::GitCommitMessage => router.route(spec.pattern, post(commit_message::draft)),
        RouteId::GitCommitMessageCancel => router.route(spec.pattern, post(commit_message::cancel)),
        RouteId::GitCommit => router.route(spec.pattern, post(git::git_commit)),
        RouteId::GitCreateBranch => router.route(spec.pattern, post(git::git_create_branch)),
        RouteId::GitSwitchBranch => router.route(spec.pattern, post(git::git_switch_branch)),
        RouteId::GitReceipt => router.route(spec.pattern, get(git::git_receipt)),
        RouteId::GitSync => router.route(spec.pattern, get(git::git_sync)),
        RouteId::GitFetch => router.route(spec.pattern, post(git::git_fetch)),
        RouteId::GitFastForward => router.route(spec.pattern, post(git::git_fast_forward)),
        RouteId::GitMerge => router.route(spec.pattern, post(git::git_merge)),
        RouteId::GitRebase => router.route(spec.pattern, post(git::git_rebase)),
        RouteId::GitContinue => router.route(spec.pattern, post(git::git_continue)),
        RouteId::GitAbort => router.route(spec.pattern, post(git::git_abort)),
        RouteId::GitPushPreview => router.route(spec.pattern, get(git::git_push_preview)),
        RouteId::GitPush => router.route(spec.pattern, post(git::git_push)),
        RouteId::GitPushReconcile => router.route(spec.pattern, post(git::git_push_reconcile)),
        RouteId::AttentionList => router.route(spec.pattern, get(attention::list)),
        RouteId::AttentionHistory => router.route(spec.pattern, get(attention::history)),
        RouteId::AttentionEvents => router.route(spec.pattern, get(attention::events)),
        RouteId::AttentionPreferences => router.route(spec.pattern, get(attention::preferences)),
        RouteId::AttentionIncident => router.route(spec.pattern, get(attention::incident)),
        RouteId::AttentionAcknowledge => router.route(spec.pattern, post(attention::acknowledge)),
        RouteId::AttentionSetPreferences => {
            router.route(spec.pattern, put(attention::set_preferences))
        }
        RouteId::AttentionSetCompletionAlerts => {
            router.route(spec.pattern, put(attention::set_completion_alerts))
        }
        RouteId::AttentionMuteSession => router.route(spec.pattern, put(attention::mute_session)),
        RouteId::AttentionWatchSession => router.route(spec.pattern, put(attention::watch_session)),
        RouteId::AttentionClear => router.route(spec.pattern, post(attention::clear)),
    }
}

#[cfg(unix)]
fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

#[cfg(not(unix))]
fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GatewayCapabilities {
    #[serde(flatten)]
    engine: CapabilitiesReport,
    endpoints: GatewayEndpoints,
    features: GatewayFeatures,
    gateway_instance_id: String,
    operation_retention_seconds: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GatewayEndpoints {
    sessions: bool,
    preview: bool,
    terminal: bool,
    conversation: bool,
    browse_directories: bool,
    shared_files: bool,
    create_session: bool,
    saved_chats: bool,
    saved_chat_resume: bool,
    stop_session: bool,
    attachments: bool,
    agent_models: bool,
    notification_key: bool,
    git_repositories: bool,
    git_resolve: bool,
    git_worktree_reads: bool,
    git_worktree_summaries: bool,
    git_worktree_writes: bool,
    git_worktree_previews: bool,
    git_status: bool,
    git_diff: bool,
    git_branches: bool,
    git_stage: bool,
    git_unstage: bool,
    git_commit: bool,
    git_commit_message: bool,
    git_create_branch: bool,
    git_switch_branch: bool,
    git_receipts: bool,
    git_sync: bool,
    git_fetch: bool,
    git_fast_forward: bool,
    git_merge: bool,
    git_rebase: bool,
    git_continue: bool,
    git_abort: bool,
    git_stage_resolved: bool,
    git_push_preview: bool,
    git_push: bool,
    git_push_reconcile: bool,
}

async fn gateway_capabilities(State(state): State<AppState>) -> Response {
    Json(GatewayCapabilities {
        engine: manage::capabilities(),
        endpoints: GatewayEndpoints {
            sessions: true,
            preview: true,
            terminal: true,
            conversation: true,
            browse_directories: true,
            shared_files: super::shared_files::supported(),
            create_session: true,
            saved_chats: true,
            saved_chat_resume: true,
            stop_session: true,
            attachments: true,
            agent_models: true,
            notification_key: true,
            git_repositories: true,
            git_resolve: true,
            git_worktree_reads: true,
            git_worktree_summaries: true,
            git_worktree_writes: true,
            git_worktree_previews: true,
            git_status: true,
            git_diff: true,
            git_branches: true,
            git_stage: true,
            git_unstage: true,
            git_commit: true,
            git_commit_message: true,
            git_create_branch: true,
            git_switch_branch: true,
            git_receipts: true,
            git_sync: true,
            git_fetch: true,
            git_fast_forward: true,
            git_merge: true,
            git_rebase: true,
            git_continue: true,
            git_abort: true,
            git_stage_resolved: true,
            git_push_preview: true,
            git_push: true,
            git_push_reconcile: true,
        },
        features: GatewayFeatures {
            git_commit_message: Some(commit_message::readiness(state.home.clone()).await),
            exclusive_terminal: true,
            session_agents: SESSION_AGENTS.to_vec(),
            attachment_max_bytes: Some(ATTACHMENT_MAX_BYTES),
            session_provenance: Some(true),
            conversation_state_only_snapshot: Some(true),
            // Present exactly when the routes answer: with the watchdog off
            // there is no store to read.
            attention: state
                .incidents
                .as_ref()
                .map(|_| u32::from(crate::attention::contract::ATTENTION_SCHEMA_VERSION)),
            session_instructions: Some(SessionInstructionsSupport {
                agents: create::INSTRUCTION_AGENTS
                    .iter()
                    .copied()
                    .filter(|agent| SESSION_AGENTS.contains(agent))
                    .collect(),
                max_bytes: create::INSTRUCTIONS_MAX_BYTES as u64,
            }),
            // Two small local files; read per request so a sign-in or
            // `ovld agent-setup` on the Mac shows on the phone's next refresh.
            overlord: tokio::task::spawn_blocking(|| {
                overlord::readiness(
                    OverlordPaths::from_env().as_ref(),
                    SESSION_AGENTS,
                    &crate::time::now_rfc3339_secs(),
                )
            })
            .await
            .ok(),
        },
        gateway_instance_id: state.gateway_instance_id,
        operation_retention_seconds: OPERATION_RETENTION_SECONDS,
    })
    .into_response()
}

async fn list_sessions(State(state): State<AppState>) -> Result<Response, ApiError> {
    Ok(Json(session_report(&state, manage::SessionDirectory::Launch).await?).into_response())
}

/// The session list as the gateway serves it: the engine's rows plus the
/// agent phase the Hub already knows.
async fn session_report(
    state: &AppState,
    directory: manage::SessionDirectory,
) -> Result<crate::cli::json::ListReport, ApiError> {
    let home = state.home.clone();
    let mut report = tokio::task::spawn_blocking(move || {
        manage::list_with_directory(ListOptions { home }, directory)
    })
    .await
    .map_err(|_| internal("list sessions"))?
    .map_err(map_engine_error)?;
    // A phase the Hub already has costs one lookup; a session it is not yet
    // observing is left unknown rather than started here, so listing stays
    // cheap and side-effect free.
    for session in &mut report.sessions {
        if session.connector.is_none() || session.state != "running" {
            continue;
        }
        let id = ConversationId::new(session.id.as_str());
        session.agent_phase = state
            .conversation_hub
            .phase(&id)
            .and_then(|phase| phase_wire(&phase));
    }
    // The most urgent open incident per session, when attention is served.
    if let Some(incidents) = &state.incidents {
        let mut summaries = incidents.session_summaries();
        for session in &mut report.sessions {
            session.attention = summaries.remove(&session.id);
        }
    }
    Ok(report)
}

/// The conversation-state schema's spelling of a phase: the contract enum's
/// serde name, so the session list and the conversation stream agree.
fn phase_wire(phase: &ConversationPhase) -> Option<String> {
    match serde_json::to_value(super::conversation::wire_phase(phase)) {
        Ok(serde_json::Value::String(spelling)) => Some(spelling),
        _ => None,
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NotificationKeyRequest {
    public_key: String,
}

/// Upper bound on a notification-key body: one 64-character hex key.
const MAX_NOTIFICATION_KEY_BODY_BYTES: usize = 256;

/// Records the key this paired device's attention alerts are sealed to.
///
/// Only a proxied device may call this, and only for itself: the device is
/// the one the loopback proxy proved, never a field in the body.
async fn set_notification_key(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceContext>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let Some(device) = device.0 else {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "device_required",
            "only a paired device can register a notification key",
        ));
    };
    if body.len() > MAX_NOTIFICATION_KEY_BODY_BYTES {
        return Err(ApiError::coded(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_request",
            "notification key body is too large",
        ));
    }
    let request: NotificationKeyRequest = serde_json::from_slice(&body).map_err(|_| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "expected {\"publicKey\": \"<64 lowercase hex>\"}",
        )
    })?;
    let home = state.home.clone();
    tokio::task::spawn_blocking(move || {
        remote_access::set_notification_key(&home, &device, &request.public_key)
    })
    .await
    .map_err(|_| internal("set notification key"))?
    .map_err(|error| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            error.to_string(),
        )
    })?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(serde::Deserialize)]
struct DirectoryQuery {
    path: Option<String>,
    cursor: Option<String>,
}

async fn browse_directories(Query(query): Query<DirectoryQuery>) -> Result<Response, ApiError> {
    let page = tokio::task::spawn_blocking(move || {
        directory::browse(query.path.as_deref(), query.cursor.as_deref())
    })
    .await
    .map_err(|_| internal("browse directories"))?
    .map_err(map_browse_error)?;
    Ok(Json(page).into_response())
}

/// The models `agent` can start with, read fresh from its own cache on this
/// Mac each time, so a phone that opens the picker sees what the agent itself
/// would offer today.
async fn agent_models_catalog(Path(agent): Path<String>) -> Result<Response, ApiError> {
    let agent = SESSION_AGENTS
        .iter()
        .copied()
        .find(|known| known.harness() == agent)
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::NOT_FOUND,
                "not_found",
                "this gateway does not launch that agent",
            )
        })?;
    let catalog: AgentModelCatalog =
        tokio::task::spawn_blocking(move || agent_models::catalog(agent))
            .await
            .map_err(|_| internal("list agent models"))?;
    Ok(Json(catalog).into_response())
}

/// Upper bound on a creation body: a few short strings plus an orientation of
/// at most [`create::INSTRUCTIONS_MAX_BYTES`], which JSON escaping can at most
/// double. It stays below the paired proxy's initial-request limit, and is the
/// same refusal for the manual HTTPS route.
const MAX_CREATE_BODY_BYTES: usize = 24 * 1024;

/// Hosted agents the create route will launch when asked. Advertised in
/// discovery so a phone shows only controls this gateway can serve; whether
/// the agent is actually installed is answered at creation time.
const SESSION_AGENTS: &[SessionAgent] = &[SessionAgent::Claude, SessionAgent::Codex];

/// Starts exactly one standard login shell, or one hosted agent, in a
/// validated directory.
///
/// Nothing else about the session is caller-controlled: no argv, environment,
/// shell, display metadata, or terminal type crosses this boundary — an agent
/// is named by kind and resolved on the Mac — and no attach is spawned.
async fn create_session(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceContext>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    if body.len() > MAX_CREATE_BODY_BYTES {
        return Err(ApiError::coded(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_request",
            "creation request is too large",
        ));
    }
    let request: CreateSessionRequest = serde_json::from_slice(&body).map_err(|_| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "creation request is malformed",
        )
    })?;
    if !is_request_id(&request.request_id) {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "requestId must be a UUID",
        ));
    }
    if let Some(agent) = request.agent {
        if !SESSION_AGENTS.contains(&agent) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "this gateway does not launch that agent",
            ));
        }
    }
    if let Some(model) = &request.model {
        if request.agent.is_none() || !agent_models::is_model_id(model) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "model must name one of the agent's listed models",
            ));
        }
    }
    if let Some(effort) = &request.reasoning_effort {
        if request.model.is_none() || !agent_models::is_reasoning_effort(effort) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "reasoningEffort needs an agent and an explicit model",
            ));
        }
    }
    if let Some(instructions) = &request.instructions {
        // Instructions orient an agent; a shell has nothing to give them to,
        // and an agent without a system-level mechanism would have to see
        // them as a user message, which creation never does.
        let supported = request
            .agent
            .is_some_and(|agent| create::INSTRUCTION_AGENTS.contains(&agent));
        if !supported {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "instructions need an agent this gateway can orient",
            ));
        }
        if !create::is_valid_instructions(instructions) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "instructions must be non-empty text within the advertised size",
            ));
        }
    }
    let cwd = directory::canonical_directory_from_str(&request.cwd).map_err(map_browse_error)?;

    let home = state.home.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        // Only a model the agent lists today is launched: the phone chose
        // from this same catalog, and anything else is a stale or forged id.
        if let (Some(agent), Some(model)) = (request.agent, request.model.as_deref()) {
            let catalog = agent_models::catalog(agent);
            let listed = catalog
                .models
                .iter()
                .find(|listed| listed.id == model)
                .ok_or(RemoteSessionError::ModelUnavailable(agent))?;
            if request
                .reasoning_effort
                .as_ref()
                .is_some_and(|effort| !listed.reasoning_options.contains(effort))
            {
                return Err(RemoteSessionError::ReasoningEffortUnavailable(agent));
            }
        }
        create::create_remote_session(RemoteSessionRequest {
            home,
            request_id: request.request_id,
            cwd,
            agent: request.agent,
            model: request.model,
            reasoning_effort: request.reasoning_effort,
            instructions: request.instructions,
            device: device.0,
        })
    })
    .await
    .map_err(|_| internal("create session"))?
    .map_err(map_remote_session_error)?;

    Ok(Json(CreateReport {
        protocol_version: crate::engine::PROTOCOL_VERSION,
        session: CreatedSession {
            id: outcome.id,
            name: outcome.name,
            state: "running".to_owned(),
            created_at: outcome.created_at,
        },
        reused: None,
    })
    .into_response())
}

// The route table requires control. The authenticated device must also
// identify a pairing, but saved chats are shared across control pairings.
fn require_saved_chat_pairing(
    device: &DeviceContext,
) -> Result<(), create::saved_chat::ResumeError> {
    device
        .0
        .as_ref()
        .map(|_| ())
        .ok_or(create::saved_chat::ResumeError::Unknown)
}

async fn saved_chats(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceContext>,
) -> Result<Response, ApiError> {
    let chats = tokio::task::spawn_blocking(move || {
        require_saved_chat_pairing(&device)?;
        Ok::<_, create::saved_chat::ResumeError>(create::saved_chat::list(&state.home)?)
    })
    .await
    .map_err(|_| internal("list saved chats"))?
    .map_err(map_saved_chat_error)?;
    Ok(Json(super::SavedChatList { chats }).into_response())
}

async fn saved_chat_status(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceContext>,
    Path(chat_id): Path<String>,
) -> Result<Response, ApiError> {
    validate_saved_chat_id(&chat_id)?;
    let result = tokio::task::spawn_blocking(move || {
        require_saved_chat_pairing(&device)?;
        create::saved_chat::status(&state.home, &chat_id.to_ascii_lowercase())
    })
    .await
    .map_err(|_| internal("read saved chat"))?
    .map_err(map_saved_chat_error)?;
    Ok(Json(result).into_response())
}

async fn resume_saved_chat(
    State(state): State<AppState>,
    Extension(device): Extension<DeviceContext>,
    Path(chat_id): Path<String>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    validate_saved_chat_id(&chat_id)?;
    if body.len() > 256 {
        return Err(ApiError::coded(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_request",
            "resume request is too large",
        ));
    }
    let request: ResumeSavedChatRequest = serde_json::from_slice(&body).map_err(|_| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "resume request is malformed",
        )
    })?;
    validate_saved_chat_id(&request.request_id)?;
    let outcome = tokio::task::spawn_blocking(move || {
        require_saved_chat_pairing(&device)?;
        create::saved_chat::resume(
            &state.home,
            &chat_id.to_ascii_lowercase(),
            &request.request_id.to_ascii_lowercase(),
        )
    })
    .await
    .map_err(|_| internal("resume saved chat"))?
    .map_err(map_saved_chat_error)?;
    Ok(Json(CreateReport {
        protocol_version: crate::engine::PROTOCOL_VERSION,
        session: CreatedSession {
            id: outcome.id,
            name: outcome.name,
            state: "running".to_owned(),
            created_at: outcome.created_at,
        },
        reused: Some(outcome.reused),
    })
    .into_response())
}

fn validate_saved_chat_id(value: &str) -> Result<(), ApiError> {
    if is_request_id(value) {
        Ok(())
    } else {
        Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "saved chat and operation identifiers must be UUIDs",
        ))
    }
}

fn map_saved_chat_error(error: create::saved_chat::ResumeError) -> ApiError {
    use create::saved_chat::ResumeError;
    match error {
        ResumeError::Unknown => ApiError::coded(
            StatusCode::NOT_FOUND,
            "saved_chat_unavailable",
            "This saved chat could not be found on this host.",
        ),
        ResumeError::Unavailable(reason) => {
            ApiError::coded(StatusCode::CONFLICT, "saved_chat_unavailable", reason)
        }
        ResumeError::Failed(error) => {
            eprintln!("latch serve: saved chat recovery failed: {error}");
            internal("recover saved chat")
        }
    }
}

/// Accepts only a canonical hyphenated UUID, the one shape the contract
/// promises and the only shape the phone generates.
pub(super) fn is_request_id(value: &str) -> bool {
    crate::cli::create::is_request_id(value)
}

fn map_remote_session_error(error: RemoteSessionError) -> ApiError {
    match error {
        RemoteSessionError::RequestIdConflict => ApiError::coded(
            StatusCode::CONFLICT,
            "request_id_conflict",
            "this request id already created a different session",
        ),
        // Another device owns this id. Saying which would leak that device's
        // existence; the stable code is enough for the phone to stop retrying.
        RemoteSessionError::DeviceConflict => ApiError::coded(
            StatusCode::FORBIDDEN,
            "request_id_foreign",
            "this request id belongs to another device",
        ),
        // Nothing to retry until the agent is installed on the Mac; the
        // message is the sentence the phone shows, and names no path.
        RemoteSessionError::AgentUnavailable(agent) => ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "agent_unavailable",
            format!(
                "{} is not installed on this Mac, or its login shell cannot find it",
                agent_display_name(agent)
            ),
        ),
        // The phone's list was stale: it can reopen the picker and choose
        // again, so the sentence says that rather than naming the id.
        RemoteSessionError::ModelUnavailable(agent) => ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "model_unavailable",
            format!(
                "{} on this Mac no longer offers that model; choose another",
                agent_display_name(agent)
            ),
        ),
        RemoteSessionError::ReasoningEffortUnavailable(agent) => ApiError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "reasoning_effort_unavailable",
            format!(
                "{} on this Mac doesn't offer that thinking level for this model",
                agent_display_name(agent)
            ),
        ),
        // The engine's failure detail can name paths, binaries, and kernel
        // state. The phone gets the stable code instead.
        RemoteSessionError::Failed(_) => ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "session_creation_failed",
            "the session could not be created",
        ),
    }
}

fn agent_display_name(agent: SessionAgent) -> &'static str {
    use crate::watchdog::rules::Agent;

    match agent {
        SessionAgent::Claude => Agent::ClaudeCode,
        SessionAgent::Codex => Agent::Codex,
    }
    .display_name()
}

fn map_browse_error(error: BrowseError) -> ApiError {
    match error {
        BrowseError::InvalidPath => ApiError::coded(
            StatusCode::BAD_REQUEST,
            "invalid_path",
            "path must be an accessible absolute directory path",
        ),
        BrowseError::UnavailablePath => ApiError::coded(
            StatusCode::NOT_FOUND,
            "unavailable_path",
            "directory is unavailable",
        ),
        BrowseError::UnreadableDirectory => ApiError::coded(
            StatusCode::FORBIDDEN,
            "unreadable_directory",
            "directory cannot be read",
        ),
        BrowseError::StaleCursor => ApiError::coded(
            StatusCode::CONFLICT,
            "stale_cursor",
            "directory contents changed; reload the first page",
        ),
    }
}

async fn inspect_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let home = state.home.clone();
    let report =
        tokio::task::spawn_blocking(move || manage::inspect(InspectOptions { home, session: id }))
            .await
            .map_err(|_| internal("inspect session"))?
            .map_err(map_engine_error)?;
    Ok(Json(report).into_response())
}

/// Stops one session's hosted process, leaving its dead pane in place.
///
/// This is `latch stop` reached from a paired device, and it is deliberately
/// the *graceful* form: the engine sends SIGTERM, waits, and escalates to
/// SIGKILL on its own. There is no caller-controlled signal, no force flag,
/// and no removal — a remote device may end what is running, not erase the
/// record of it. Removing a session stays a decision made at the Mac.
///
/// The route is idempotent: stopping a session that has already exited is the
/// same successful answer, which is what lets a phone retry a request whose
/// response it never saw.
async fn stop_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let home = state.home.clone();
    let report = tokio::task::spawn_blocking(move || {
        manage::stop(StopRequest {
            home,
            session: id,
            force: false,
        })
    })
    .await
    .map_err(|_| internal("stop session"))?
    .map_err(map_engine_error)?;
    // The engine escalates to SIGKILL before answering, so a live pane here
    // survived both signals. Saying so as a stable code keeps the phone from
    // reporting a stop that did not happen.
    if !report.stopped {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "session_still_running",
            "the session did not stop",
        ));
    }
    Ok(Json(report).into_response())
}
/// Upper bound on the scrollback a preview will read, matching the number
/// `DECISION_SCROLLBACK.md` chose for the same reason: past a screen or two of
/// history nothing is being decided, and the payload is not free.
const PREVIEW_SCROLLBACK_CAP: u32 = 200;

/// A preview is a screen-open convenience. If latchd cannot answer inside this,
/// the phone says so and offers Attach rather than holding a spinner for the
/// 30 seconds the engine helper defaults to.
const PREVIEW_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewQuery {
    #[serde(default)]
    scrollback_lines: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionPreview {
    /// Escape-encoded pane content, drawable by the same renderer as the live
    /// terminal stream.
    content: String,
    cols: u16,
    rows: u16,
    /// True while a full-screen application owns the pane. Scrollback does not
    /// exist there, so a client stops asking for what it cannot receive.
    alternate_screen: bool,
    /// A preview is stale the moment it is taken; a screen showing a still has
    /// to be able to say when it was taken.
    captured_at: String,
    /// Lines of scrollback actually included, after the cap and the alternate
    /// screen have had their say.
    scrollback_lines: u32,
}

/// Reads the live pane without attaching.
///
/// This is the only terminal-shaped route an observing device may call, and it
/// is allowed precisely because `capture-pane` is a query: it does not enter
/// the exclusive surface, so nothing is stolen from whoever holds it.
async fn preview_session(
    Path(id): Path<String>,
    Query(query): Query<PreviewQuery>,
    State(state): State<AppState>,
) -> Result<Response, ApiError> {
    let home = state.home.clone();
    let requested = query
        .scrollback_lines
        .unwrap_or(0)
        .min(PREVIEW_SCROLLBACK_CAP);
    let preview = tokio::task::spawn_blocking(move || -> anyhow::Result<SessionPreview> {
        let started = std::time::Instant::now();
        let session = manage::resolve_existing(&home, &id)?;
        let metrics = crate::engine::pane_metrics_with_timeout(
            &home,
            &session,
            PREVIEW_DEADLINE.saturating_sub(started.elapsed()),
        )?;
        // The alternate screen has no history to read, so asking for some
        // would only widen the capture window over the same one screen.
        let scrollback_lines = if metrics.alternate_screen {
            0
        } else {
            requested
        };
        let content = crate::engine::capture_pane_with_timeout(
            &home,
            &session,
            PREVIEW_DEADLINE.saturating_sub(started.elapsed()),
            crate::engine::CapturePaneOptions {
                styled: true,
                scrollback_lines,
            },
        )?;
        // Text snapshots end with a newline after the last row. Fed into an
        // emulator whose grid is exactly `rows` tall, that newline scrolls the
        // whole still up one line and the top row is lost. Measured against
        // every `fixtures/vt` case: with the trailing newline the replayed
        // grid is off by one row, and without it the grid — colors included —
        // is byte-identical to the source pane.
        let content = content
            .strip_suffix('\n')
            .map(str::to_owned)
            .unwrap_or(content);
        Ok(SessionPreview {
            content,
            cols: metrics.cols,
            rows: metrics.rows,
            alternate_screen: metrics.alternate_screen,
            captured_at: crate::time::now_rfc3339_secs(),
            scrollback_lines,
        })
    })
    .await
    .map_err(|_| internal("preview session"))?
    .map_err(map_engine_error)?;
    Ok(Json(preview).into_response())
}

async fn terminal_ws(
    ws: WebSocketUpgrade,
    Path(id): Path<String>,
    Query(query): Query<TerminalQuery>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(_grant): Extension<Grant>,
    Extension(device): Extension<DeviceContext>,
) -> Response {
    let mut upgrade = ws;
    if let Some(protocol) = selected_subprotocol(&headers) {
        upgrade = upgrade.protocols([protocol]);
    }
    let connect = TerminalConnect {
        home: state.home.clone(),
        latch_bin: state.latch_bin.clone(),
        session: id,
        cols: query.cols,
        rows: query.rows,
        resume: query.resume,
        device: device.0,
        resumes: state.terminal_resumes.clone(),
    };
    upgrade.on_upgrade(move |socket| terminal::run(socket, connect))
}

async fn conversation_ws(
    ws: WebSocketUpgrade,
    Path(id): Path<String>,
    Query(query): Query<ConversationQuery>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(grant): Extension<Grant>,
    Extension(device): Extension<DeviceContext>,
) -> Response {
    let mut upgrade = ws;
    if let Some(protocol) = selected_subprotocol(&headers) {
        upgrade = upgrade.protocols([protocol]);
    }
    // The proxy authorized this one upgrade; the Hub re-checks the grant on
    // every operation frame that follows.
    let connect = ConversationConnect {
        home: state.home.clone(),
        hub: state.conversation_hub.clone(),
        session: id,
        grant,
        device: device.0,
        attention: Some(state.attention.clone()),
        query,
    };
    upgrade.on_upgrade(move |socket| conversation::run(socket, connect))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConversationPreviewQuery {
    item_id: String,
}

async fn conversation_preview(
    Path(id): Path<String>,
    Query(query): Query<ConversationPreviewQuery>,
    State(state): State<AppState>,
    Extension(device): Extension<DeviceContext>,
) -> Result<Response, ApiError> {
    static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let permit = READS.try_acquire().map_err(|_| {
        ApiError::coded(
            StatusCode::SERVICE_UNAVAILABLE,
            "preview_busy",
            "try again shortly",
        )
    })?;
    let value = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let denied = || {
            ApiError::coded(
                StatusCode::FORBIDDEN,
                "preview_access_denied",
                "an active paired device is required",
            )
        };
        let unavailable = || {
            ApiError::coded(
                StatusCode::NOT_FOUND,
                "preview_unavailable",
                "saved content is unavailable",
            )
        };
        let device = device.0.ok_or_else(denied)?;
        let revision = || remote_access::grant_revision(&state.home, &device, Grant::Observe);
        let before = revision().ok_or_else(denied)?;
        let session = SessionId::parse(&id).map_err(|_| unavailable())?;
        let value =
            crate::observer::codex::preview::read(&state.home.session(&session), &query.item_id);
        if revision() != Some(before) {
            return Err(denied());
        }
        value.ok_or_else(unavailable)
    })
    .await
    .map_err(|_| internal("read conversation preview"))??;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(value),
    )
        .into_response())
}

fn map_engine_error(error: anyhow::Error) -> ApiError {
    if let Some(lookup) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<SessionLookupError>())
    {
        // Stable codes, because a client reaching the Mac through a gateway
        // has nothing else to branch on: `latch stop --json` reports "no such
        // session" with an exit status, and this is the same fact on the wire.
        if lookup.is_absent() {
            return ApiError::coded(
                StatusCode::NOT_FOUND,
                "session_not_found",
                "session not found",
            );
        }
        return ApiError::coded(
            StatusCode::CONFLICT,
            "session_ambiguous",
            "session name is ambiguous",
        );
    }
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

fn internal(what: &str) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{what} failed"))
}

#[cfg(test)]
mod attention_tests;
#[cfg(test)]
mod tests;
