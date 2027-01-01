//! Generated from the attention schema set, version 1, by
//! `scripts/generate-attention-types.py`; do not edit by hand.
//! Canonical schema set SHA-256: 5fb346bb73a0e4c8de223d5b2033abb738aaad158a98c37cd7d33f6e11902c16

use serde::{Deserialize, Serialize};

/// Major version of the attention contract.
pub const ATTENTION_SCHEMA_VERSION: u8 = 1;
/// The `schema` value of a `latch.attention.event/1` document.
pub const ATTENTION_EVENT_SCHEMA: &str = "latch.attention.event/1";
/// The `schema` value of a `latch.attention.list/1` document.
pub const ATTENTION_LIST_SCHEMA: &str = "latch.attention.list/1";
/// The `schema` value of a `latch.attention.history/1` document.
pub const ATTENTION_HISTORY_SCHEMA: &str = "latch.attention.history/1";
/// The `schema` value of a `latch.attention.snapshot/1` document.
pub const ATTENTION_SNAPSHOT_SCHEMA: &str = "latch.attention.snapshot/1";
/// The `schema` value of a `latch.attention.preferences/1` document.
pub const ATTENTION_PREFERENCES_SCHEMA: &str = "latch.attention.preferences/1";

/// Attention incident id.
pub type AttentionIncidentId = String;

/// Scoped Latch session id. Never a name or a directory.
pub type AttentionSessionRef = String;

/// Opaque device, destination or local-user reference. Never a display
/// name.
pub type AttentionActorRef = String;

/// RFC 3339 UTC.
pub type AttentionTimestamp = String;

/// Opaque '<storeEpoch>:<seq>' position in the attention journal. Clients
/// return it unchanged.
pub type AttentionCursor = String;

/// Attention category.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionCategory {
    /// `needs_input`
    NeedsInput,
    /// `sign_in_required`
    SignInRequired,
    /// `connection_problem`
    ConnectionProblem,
    /// `rate_limited`
    RateLimited,
    /// `agent_stopped`
    AgentStopped,
    /// `possibly_stalled`
    PossiblyStalled,
    /// A value this build does not know. Readers show it generically.
    #[serde(other)]
    Unknown,
}

/// Attention kind.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    /// `workspace_trust`
    WorkspaceTrust,
    /// `permission`
    Permission,
    /// `choice`
    Choice,
    /// `confirmation`
    Confirmation,
    /// `question`
    Question,
    /// `plan_approval`
    PlanApproval,
    /// `elicitation`
    Elicitation,
    /// `sign_in`
    SignIn,
    /// `retrying`
    Retrying,
    /// `retries_exhausted`
    RetriesExhausted,
    /// `rate_limit`
    RateLimit,
    /// `crashed`
    Crashed,
    /// `exited_error`
    ExitedError,
    /// `returned_to_shell`
    ReturnedToShell,
    /// `no_progress`
    NoProgress,
    /// A value this build does not know. Readers show it generically.
    #[serde(other)]
    Unknown,
}

/// Attention urgency.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionUrgency {
    /// `action_required`
    ActionRequired,
    /// `waiting`
    Waiting,
    /// `advisory`
    Advisory,
}

/// Attention status.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionStatus {
    /// `open`
    Open,
    /// `resolved`
    Resolved,
}

/// 'unknown' freezes the incident: it is neither confirmed nor resolved.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionObservation {
    /// `live`
    Live,
    /// `unknown`
    Unknown,
}

/// Attention resolution.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionResolution {
    /// `answered`
    Answered,
    /// `resumed`
    Resumed,
    /// `superseded`
    Superseded,
    /// `session_exited`
    SessionExited,
    /// `expired`
    Expired,
}

/// Attention source.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionSource {
    /// `structured`
    Structured,
    /// `screen`
    Screen,
    /// `lifecycle`
    Lifecycle,
}

/// Code a client turns into its own fixed sentence. No captured text is
/// ever carried.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionSummaryCode {
    /// `waiting_for_directory_trust`
    WaitingForDirectoryTrust,
    /// `waiting_for_permission`
    WaitingForPermission,
    /// `waiting_for_choice`
    WaitingForChoice,
    /// `waiting_for_confirmation`
    WaitingForConfirmation,
    /// `waiting_for_answer`
    WaitingForAnswer,
    /// `waiting_for_plan_approval`
    WaitingForPlanApproval,
    /// `waiting_for_information`
    WaitingForInformation,
    /// `sign_in_required`
    SignInRequired,
    /// `connection_retrying`
    ConnectionRetrying,
    /// `connection_retries_exhausted`
    ConnectionRetriesExhausted,
    /// `rate_limit_waiting`
    RateLimitWaiting,
    /// `rate_limit_action_required`
    RateLimitActionRequired,
    /// `agent_exited_unexpectedly`
    AgentExitedUnexpectedly,
    /// `agent_returned_to_shell`
    AgentReturnedToShell,
    /// `possibly_stalled`
    PossiblyStalled,
    /// A value this build does not know. Readers show it generically.
    #[serde(other)]
    Unknown,
}

/// Attention suggested action.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionSuggestedAction {
    /// `open_terminal`
    OpenTerminal,
    /// `open_conversation`
    OpenConversation,
    /// `wait`
    Wait,
    /// `sign_in`
    SignIn,
    /// A value this build does not know. Readers show it generically.
    #[serde(other)]
    Unknown,
}

/// Attention actor kind.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionActorKind {
    /// `person`
    Person,
    /// `agent`
    Agent,
}

/// Attention note code.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionNoteCode {
    /// `investigating`
    Investigating,
    /// `will_handle`
    WillHandle,
    /// `waiting_on_someone`
    WaitingOnSomeone,
    /// `deferred`
    Deferred,
}

/// Attention coverage.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionCoverage {
    /// `full`
    Full,
    /// `limited`
    Limited,
    /// `unavailable`
    Unavailable,
}

/// Who is looking. An acknowledgement never changes status and never
/// approves anything.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionAcknowledgement {
    /// `actorKind` on the wire.
    pub actor_kind: AttentionActorKind,
    /// `actorRef` on the wire.
    pub actor_ref: AttentionActorRef,
    /// `at` on the wire.
    pub at: AttentionTimestamp,
    /// `note` on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<AttentionNoteCode>,
}

/// The open incident shown on a remote-access session list row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionSessionSummary {
    /// `incidentId` on the wire.
    pub incident_id: AttentionIncidentId,
    /// `category` on the wire.
    pub category: AttentionCategory,
    /// `summaryCode` on the wire.
    pub summary_code: AttentionSummaryCode,
    /// `since` on the wire.
    pub since: AttentionTimestamp,
}

/// One blocker on one session, with one identity for its whole life.
/// Metadata and codes only: no screen text, paths, commands, URLs or
/// transcript content.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionIncident {
    /// `incidentId` on the wire.
    pub incident_id: AttentionIncidentId,
    /// `sessionRef` on the wire.
    pub session_ref: AttentionSessionRef,
    /// `category` on the wire.
    pub category: AttentionCategory,
    /// `kind` on the wire.
    pub kind: AttentionKind,
    /// `urgency` on the wire.
    pub urgency: AttentionUrgency,
    /// `humanAction` on the wire.
    pub human_action: bool,
    /// `status` on the wire.
    pub status: AttentionStatus,
    /// `observation` on the wire.
    pub observation: AttentionObservation,
    /// Increases by one on every change to this incident.
    pub revision: u64,
    /// `openedAt` on the wire.
    pub opened_at: AttentionTimestamp,
    /// `updatedAt` on the wire.
    pub updated_at: AttentionTimestamp,
    /// `resolvedAt` on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<AttentionTimestamp>,
    /// `resolution` on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<AttentionResolution>,
    /// `retryAt` on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<AttentionTimestamp>,
    /// `sources` on the wire.
    pub sources: Vec<AttentionSource>,
    /// `summaryCode` on the wire.
    pub summary_code: AttentionSummaryCode,
    /// `suggestedAction` on the wire.
    pub suggested_action: AttentionSuggestedAction,
    /// `acknowledgements` on the wire.
    pub acknowledgements: Vec<AttentionAcknowledgement>,
    /// Derived from preferences. A muted incident stays open and visible.
    pub muted: bool,
    /// `coverage` on the wire.
    pub coverage: AttentionCoverage,
    /// True only for a test incident that no session produced. Absent means
    /// real.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthetic: Option<bool>,
}

/// Attention event type.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionEventType {
    /// `opened`
    Opened,
    /// `updated`
    Updated,
    /// `acknowledged`
    Acknowledged,
    /// `resolved`
    Resolved,
}

/// One lifecycle change of one incident. eventId is the idempotency key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionEvent {
    /// `schema` on the wire.
    pub schema: String,
    /// `eventId` on the wire.
    pub event_id: String,
    /// `type` on the wire.
    #[serde(rename = "type")]
    pub event_type: AttentionEventType,
    /// `incidentId` on the wire.
    pub incident_id: AttentionIncidentId,
    /// `sessionRef` on the wire.
    pub session_ref: AttentionSessionRef,
    /// `revision` on the wire.
    pub revision: u64,
    /// `occurredAt` on the wire.
    pub occurred_at: AttentionTimestamp,
    /// `emittedAt` on the wire.
    pub emitted_at: AttentionTimestamp,
    /// `category` on the wire.
    pub category: AttentionCategory,
    /// `urgency` on the wire.
    pub urgency: AttentionUrgency,
    /// `humanAction` on the wire.
    pub human_action: bool,
    /// `summary` on the wire.
    pub summary: AttentionSummaryCode,
    /// `cursor` on the wire.
    pub cursor: AttentionCursor,
    /// `synthetic` on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthetic: Option<bool>,
}

/// Attention coverage reason.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionCoverageReason {
    /// `capacity`
    Capacity,
    /// `no_owner`
    NoOwner,
    /// `observation_lost`
    ObservationLost,
    /// `unsupported_agent`
    UnsupportedAgent,
    /// `unsupported_version`
    UnsupportedVersion,
    /// `unsupported_language`
    UnsupportedLanguage,
    /// `screen_only`
    ScreenOnly,
}

/// Attention session coverage.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionSessionCoverage {
    /// `sessionRef` on the wire.
    pub session_ref: AttentionSessionRef,
    /// `coverage` on the wire.
    pub coverage: AttentionCoverage,
    /// `reason` on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<AttentionCoverageReason>,
}

/// Attention capacity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionCapacity {
    /// `watched` on the wire.
    pub watched: u64,
    /// `limit` on the wire.
    pub limit: u64,
    /// Sessions left unwatched because the limit was hit.
    pub dropped: u64,
}

/// Whether the list is current and complete. Absent from producers older
/// than this field; a reader treats absence as unknown.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionHealth {
    /// False when no watchdog owner is running: the incidents are as last
    /// recorded and nothing new is being detected.
    pub owner_running: bool,
    /// Incidents not opened in this store epoch because the open-incident limit
    /// was reached.
    pub refused_open: u64,
    /// The open-incident limit.
    pub open_limit: u64,
}

/// Incidents as of one journal position, with what is and is not being
/// watched.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionList {
    /// `schema` on the wire.
    pub schema: String,
    /// `protocolVersion` on the wire.
    pub protocol_version: u64,
    /// `incidents` on the wire.
    pub incidents: Vec<AttentionIncident>,
    /// `asOf` on the wire.
    pub as_of: AttentionCursor,
    /// `coverage` on the wire.
    pub coverage: Vec<AttentionSessionCoverage>,
    /// `capacity` on the wire.
    pub capacity: AttentionCapacity,
    /// `health` on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<AttentionHealth>,
}

/// A bounded, paged view of resolved incidents.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionHistory {
    /// `schema` on the wire.
    pub schema: String,
    /// `protocolVersion` on the wire.
    pub protocol_version: u64,
    /// Resolved incidents only, newest resolution first.
    pub incidents: Vec<AttentionIncident>,
    /// `asOf` on the wire.
    pub as_of: AttentionCursor,
    /// Opaque token for the next older page. Absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page: Option<String>,
}

/// Attention gap reason.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionGapReason {
    /// `cursor_expired`
    CursorExpired,
    /// `epoch_changed`
    EpochChanged,
}

/// Attention events page.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionEventsPage {
    /// `schema` on the wire.
    pub schema: String,
    /// `protocolVersion` on the wire.
    pub protocol_version: u64,
    /// `gap` on the wire.
    pub gap: bool,
    /// `events` on the wire.
    pub events: Vec<AttentionEvent>,
    /// Resume after this position.
    pub cursor: AttentionCursor,
}

/// Attention gap snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionGapSnapshot {
    /// `schema` on the wire.
    pub schema: String,
    /// `protocolVersion` on the wire.
    pub protocol_version: u64,
    /// `gap` on the wire.
    pub gap: bool,
    /// `gapReason` on the wire.
    pub gap_reason: AttentionGapReason,
    /// Every open incident. Replace local state with it, then resume after
    /// snapshot.asOf.
    pub snapshot: AttentionList,
}

/// Answer to 'events after this cursor': the events, or a snapshot when the
/// cursor can no longer be served.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum AttentionEventsResponse {
    /// Attention events page.
    EventsPage(AttentionEventsPage),
    /// Attention gap snapshot.
    GapSnapshot(AttentionGapSnapshot),
}

/// Attention destination kind.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionDestinationKind {
    /// `local_stream`
    LocalStream,
    /// `webhook`
    Webhook,
    /// `mcp_events`
    McpEvents,
    /// `apns_device`
    ApnsDevice,
    /// `desktop`
    Desktop,
}

/// Attention destination state.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionDestinationState {
    /// `active`
    Active,
    /// `paused`
    Paused,
    /// `revoked`
    Revoked,
    /// `failing`
    Failing,
}

/// Each list names exactly what is delivered. An empty list delivers
/// nothing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionDestinationFilters {
    /// True delivers every session, and 'sessions' is then ignored.
    pub all_sessions: bool,
    /// `sessions` on the wire.
    pub sessions: Vec<AttentionSessionRef>,
    /// `categories` on the wire.
    pub categories: Vec<AttentionCategory>,
    /// `urgencies` on the wire.
    pub urgencies: Vec<AttentionUrgency>,
    /// `eventTypes` on the wire.
    pub event_types: Vec<AttentionEventType>,
}

/// Independent grants. A destination starts with none.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionGrants {
    /// `observeIncidents` on the wire.
    pub observe_incidents: bool,
    /// Reserved.
    pub inspect_terminal: bool,
    /// `manageIncidents` on the wire.
    pub manage_incidents: bool,
    /// Reserved.
    pub control_session: bool,
}

/// Attention delivery outcome.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionDeliveryOutcome {
    /// `accepted`
    Accepted,
    /// `failed`
    Failed,
}

/// Furthest stage confirmed. Latch itself can only confirm
/// transport_accepted.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionDeliveryStage {
    /// `transport_accepted`
    TransportAccepted,
    /// `in_context`
    InContext,
    /// `turn_initiated`
    TurnInitiated,
    /// `human_notified`
    HumanNotified,
}

/// Attention delivery failure.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionDeliveryFailure {
    /// `timeout`
    Timeout,
    /// `connection_failed`
    ConnectionFailed,
    /// `rejected`
    Rejected,
    /// `unauthorized`
    Unauthorized,
    /// `rate_limited`
    RateLimited,
    /// `payload_too_large`
    PayloadTooLarge,
}

/// Attention last delivery.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionLastDelivery {
    /// `eventId` on the wire.
    pub event_id: String,
    /// `at` on the wire.
    pub at: AttentionTimestamp,
    /// `outcome` on the wire.
    pub outcome: AttentionDeliveryOutcome,
    /// `stage` on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<AttentionDeliveryStage>,
    /// `failure` on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<AttentionDeliveryFailure>,
}

/// One subscriber of the attention journal. Endpoint addresses and secrets
/// are host-private configuration and are never part of this record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionDestination {
    /// `destinationId` on the wire.
    pub destination_id: String,
    /// `kind` on the wire.
    pub kind: AttentionDestinationKind,
    /// `filters` on the wire.
    pub filters: AttentionDestinationFilters,
    /// `grants` on the wire.
    pub grants: AttentionGrants,
    /// `state` on the wire.
    pub state: AttentionDestinationState,
    /// `lastDelivery` on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_delivery: Option<AttentionLastDelivery>,
    /// `failureCount` on the wire.
    pub failure_count: u64,
}

/// Attention stall preference.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionStallPreference {
    /// Off by default.
    pub enabled: bool,
    /// Default 900.
    pub after_seconds: u64,
}

/// `ses_` followed by 1–64 ASCII letters or digits: the contract's
/// session reference.
pub(crate) fn valid_session_ref(session: &str) -> bool {
    session.strip_prefix("ses_").is_some_and(|rest| {
        !rest.is_empty() && rest.len() <= 64 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// An actor reference: 1–64 ASCII letters, digits, `_` or `-`.
pub(crate) fn valid_actor(actor: &str) -> bool {
    !actor.is_empty()
        && actor.len() <= 64
        && actor
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Attention watch agent.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttentionWatchAgent {
    /// `claude`
    Claude,
    /// `codex`
    Codex,
}

/// Attention explicit watch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionExplicitWatch {
    /// `sessionRef` on the wire.
    pub session_ref: AttentionSessionRef,
    /// `agent` on the wire.
    pub agent: AttentionWatchAgent,
}

/// The owner's choices. Muting stops notifications; it never resolves or
/// hides an incident.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionPreferences {
    /// `schema` on the wire.
    pub schema: String,
    /// `protocolVersion` on the wire.
    pub protocol_version: u64,
    /// Whether the host sends agent completion alerts to paired phones. Hosts
    /// that support this setting report its value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_alerts_enabled: Option<bool>,
    /// `mutedCategories` on the wire.
    pub muted_categories: Vec<AttentionCategory>,
    /// `mutedSessions` on the wire.
    pub muted_sessions: Vec<AttentionSessionRef>,
    /// `stall` on the wire.
    pub stall: AttentionStallPreference,
    /// `explicitWatches` on the wire.
    pub explicit_watches: Vec<AttentionExplicitWatch>,
}
