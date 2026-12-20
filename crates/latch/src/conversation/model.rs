use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Identity of a conversation, scoped to its Latch session.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct ConversationId(String);

impl ConversationId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Identity of one derivation of a conversation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct GenerationId(u64);
impl GenerationId {
    pub(crate) const fn initial() -> Self {
        Self(1)
    }
    pub(crate) fn next(self) -> Self {
        Self(self.0 + 1)
    }
    /// Opaque wire form. Clients compare it for equality and never parse it.
    pub fn as_wire(self) -> String {
        format!("generation-{}", self.0)
    }
    pub fn from_wire(value: &str) -> Option<Self> {
        value.strip_prefix("generation-")?.parse().ok().map(Self)
    }
}
impl fmt::Display for GenerationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "generation-{}", self.0)
    }
}

/// Monotonic revision within one generation.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Revision(u64);
impl Revision {
    pub const fn zero() -> Self {
        Self(0)
    }
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
    pub fn get(self) -> u64 {
        self.0
    }
    pub(crate) fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Observation order assigned exclusively by the projection/HUB.
///
/// Its representation and constructor are private: connectors and external
/// consumers can read an ordinal but cannot mint one.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Ordinal(u64);
impl Ordinal {
    pub fn get(self) -> u64 {
        self.0
    }
    /// Reconstructs a client-supplied pagination boundary. It selects an
    /// existing position and can never mint a new observation slot.
    pub const fn boundary(value: u64) -> Self {
        Self(value)
    }
    pub(crate) fn next(self) -> Self {
        Self(self.0 + 1)
    }
    pub(crate) const fn first() -> Self {
        Self(1)
    }
}

/// Stable item identity within a conversation generation.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct ConversationItemId(String);
impl ConversationItemId {
    pub fn native(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    /// Stable fallback when an agent source has no native identifier.
    pub fn derived(connector_id: &str, connector_epoch: &str, source_record_id: &str) -> Self {
        let mut hash = Sha256::new();
        for part in [connector_id, "\0", connector_epoch, "\0", source_record_id] {
            hash.update(part.as_bytes());
        }
        Self(format!("derived-{:x}", hash.finalize()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum MessageRole {
    User,
    Assistant,
    /// A prompt an orchestrator submitted to wake the agent. Nobody wrote it,
    /// so the gateway reports it as a notice and never as a message.
    Wake,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum MessageStatus {
    Submitted,
    Queued,
    Observed,
    Partial,
    Complete,
    Failed,
    HostQueue(QueueDelivery),
}

/// Authoritative state reported by the owner of the queued prompt. The owner
/// serializes release, withdrawal and steering before reporting a transition.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum QueueDelivery {
    Held,
    HandoffPending,
    Uncertain,
    Delivered { source_item_id: ConversationItemId },
    Refused { reason: String },
    Withdrawn,
}

/// Release and Steer claim the same handoff slot. Edit and Delete both
/// withdraw. Apply a claim while holding the provider owner's queue lock,
/// before touching provider I/O.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueueClaim {
    Handoff,
    Withdraw,
}

impl QueueDelivery {
    pub fn claim(&mut self, claim: QueueClaim) -> bool {
        if *self != Self::Held {
            return false;
        }
        *self = match claim {
            QueueClaim::Handoff => Self::HandoffPending,
            QueueClaim::Withdraw => Self::Withdrawn,
        };
        true
    }

    pub(crate) fn follows(&self, previous: Option<&Self>) -> bool {
        match previous {
            None => true,
            Some(previous) if self == previous => false,
            Some(Self::Held) => true,
            Some(Self::HandoffPending) => matches!(
                self,
                Self::Uncertain | Self::Delivered { .. } | Self::Refused { .. }
            ),
            Some(Self::Uncertain) => matches!(
                self,
                Self::Delivered { .. } | Self::Refused { .. } | Self::Withdrawn
            ),
            Some(Self::Delivered { .. } | Self::Refused { .. } | Self::Withdrawn) => false,
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        matches!(self, Self::Held | Self::HandoffPending | Self::Uncertain)
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ToolStatus {
    Running,
    Succeeded,
    Failed,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum RequestType {
    Permission,
    Question,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum RequestStatus {
    Pending,
    Resolved,
    Dismissed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestQuestion {
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_kind: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub details: serde_json::Map<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<RequestOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answerable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<ResolutionSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_text: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionSource {
    Phone,
    Terminal,
    Policy,
    Hook,
    Timeout,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundWork {
    pub count: u32,
    pub kinds: Vec<String>,
}

/// One rate-limit window the agent's last API response reported.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitUsage {
    pub kind: String,
    pub percent_used: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

/// The session's context window, rate limits and cost, as the agent last
/// reported them. Whole numbers only, so the state stays comparable.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_percent: Option<u8>,
    #[serde(default)]
    pub rate_limits: Vec<RateLimitUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_cents: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ActivityStep {
    pub id: String,
    pub title: String,
    pub status: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ConversationActivity {
    Subagent {
        subagent_id: String,
        agent_type: String,
        status: String,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_id: Option<ConversationItemId>,
    },
    TaskList {
        tasks: Vec<ActivityStep>,
    },
    PlanUpdate {
        steps: Vec<ActivityStep>,
    },
    ReasoningSummary {
        text: String,
    },
    Notice {
        notice_kind: String,
        text: String,
    },
    FileChange {
        path: String,
        diff_summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_item_id: Option<ConversationItemId>,
    },
}

/// Renderable agent-neutral item payload.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ConversationItemKind {
    Message {
        role: MessageRole,
        text: String,
        status: MessageStatus,
    },
    Tool {
        name: String,
        summary: String,
        status: ToolStatus,
        parent_message_id: Option<ConversationItemId>,
    },
    Request {
        request_id: String,
        request_type: RequestType,
        prompt: String,
        choices: Vec<String>,
        #[serde(default)]
        questions: Vec<RequestQuestion>,
        status: RequestStatus,
        #[serde(default, flatten)]
        metadata: Box<RequestMetadata>,
    },
    Activity(ConversationActivity),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConversationItem {
    pub id: ConversationItemId,
    pub ordinal: Ordinal,
    pub created_at: String,
    pub kind: ConversationItemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_subagent_id: Option<ConversationItemId>,
}

/// Connector-provided item. It deliberately has no ordinal, revision, or generation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ObservedItem {
    pub id: ConversationItemId,
    pub created_at: String,
    pub kind: ConversationItemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_subagent_id: Option<ConversationItemId>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ConversationPhase {
    Starting,
    Idle,
    Working,
    AwaitingInput,
    Exited,
    Unavailable,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Availability {
    pub enabled: bool,
    pub reason: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConnectorIdentity {
    pub id: String,
    pub version: String,
}
/// Why the agent closed its newest turn, in its own words: it answered, it
/// was interrupted, it refused, or it failed. Carried only while no turn is
/// open, and only by a connector whose agent reports the reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum TurnOutcome {
    Answer,
    Aborted,
    Refusal,
    Error,
}
/// Who stopped a turn. A stop made through Latch names the side that asked for
/// it: Claude itself sees every one of those as `System`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptRequester {
    /// A person, at the session's own terminal.
    Terminal,
    /// A paired device, through Latch.
    Phone,
    /// Overlord's coordinator, through Latch, by its own declaration.
    Overlord,
    /// Another Latch client on this Mac.
    Local,
    /// A person, in an app or service connected to the agent.
    Client,
    /// A person, by a way the agent does not name.
    User,
    /// The agent of another session.
    Session,
    /// A hook, plugin, permission check or service.
    System,
}
impl InterruptRequester {
    /// The requesters a stop made through Latch can have.
    pub fn from_latch(name: &str) -> Option<Self> {
        match name {
            "phone" => Some(Self::Phone),
            "overlord" => Some(Self::Overlord),
            "local" => Some(Self::Local),
            _ => None,
        }
    }
}
/// What kind of interruption it was, in the agent's words.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptReason {
    Stop,
    PermissionDenied,
    Rewind,
    Other,
}
/// Who stopped the newest turn, carried only beside `TurnOutcome::Aborted`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TurnInterruption {
    pub requester: InterruptRequester,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<InterruptReason>,
}
/// A slash command the agent advertises, as its bridge reported it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AdvertisedCommand {
    pub name: String,
    pub description: String,
    pub source: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConversationState {
    pub phase: ConversationPhase,
    pub send_message: Availability,
    pub resolve_request: Availability,
    #[serde(default)]
    pub cancel_turn: Availability,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer_turn_id: Option<String>,
    /// The agent's side holds queued messages itself, so one can still be
    /// withdrawn or steered until it is delivered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_withdraw: bool,
    /// Advertised independently of active-turn steering and withdrawal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_queue_timing: Option<HostQueueTiming>,
    pub pending_request: Option<String>,
    pub connector: Option<ConnectorIdentity>,
    /// Absent until a bridged turn closes, and while a turn is open.
    #[serde(default)]
    pub turn_outcome: Option<TurnOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_interruption: Option<TurnInterruption>,
    /// The catalog a live bridge advertised; `None` means unknown, not empty.
    #[serde(default)]
    pub commands: Option<Vec<AdvertisedCommand>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_work: Option<BackgroundWork>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<SessionUsage>,
}
impl ConversationState {
    pub fn starting(connector: Option<ConnectorIdentity>) -> Self {
        Self {
            phase: ConversationPhase::Starting,
            send_message: Availability {
                enabled: false,
                reason: Some("conversation is starting".into()),
            },
            resolve_request: Availability {
                enabled: false,
                reason: Some("no pending request".into()),
            },
            cancel_turn: Availability::default(),
            steer_turn_id: None,
            can_withdraw: false,
            host_queue_timing: None,
            pending_request: None,
            connector,
            turn_outcome: None,
            turn_interruption: None,
            commands: None,
            background_work: None,
            model: None,
            effort: None,
            permission_mode: None,
            usage: None,
        }
    }
    /// No connector can observe or act on this session yet. Terminal attach
    /// stays available as the fallback; the reason says why.
    pub fn unavailable(connector: Option<ConnectorIdentity>, reason: String) -> Self {
        Self {
            phase: ConversationPhase::Unavailable,
            send_message: Availability {
                enabled: false,
                reason: Some(reason.clone()),
            },
            resolve_request: Availability {
                enabled: false,
                reason: Some(reason),
            },
            cancel_turn: Availability::default(),
            steer_turn_id: None,
            can_withdraw: false,
            host_queue_timing: None,
            pending_request: None,
            connector,
            turn_outcome: None,
            turn_interruption: None,
            commands: None,
            background_work: None,
            model: None,
            effort: None,
            permission_mode: None,
            usage: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HostQueueTiming {
    AfterTurn,
    NextEligibleBatch,
}

/// Connector vocabulary. The Hub owns all transport-level ordering values.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
// State mutations are transient and keeping them inline avoids an allocation on every update.
#[allow(clippy::large_enum_variant)]
pub enum ConnectorMutation {
    Upsert(ObservedItem),
    /// A session-bound owner reports a transition by the Hub item ID supplied
    /// at send time. For Delivered it must prove which provider user row came
    /// from this attempt and omit that row from ordinary transcript upserts.
    QueueUpdate {
        item_id: ConversationItemId,
        delivery: QueueDelivery,
    },
    /// The private owner is gone and the bound source has been drained.
    QueueOwnerLost,
    TruncateAfter(ConversationItemId),
    /// Takes back one item, leaving everything around it in place.
    Remove(ConversationItemId),
    State(ConversationState),
    Rebuild {
        reason: String,
    },
}

/// Operation deduplication epoch owned by the Hub/cache, distinct from generation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OperationEpoch(String);
impl OperationEpoch {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    /// An epoch nothing has used. It carries the time it began, which is also
    /// how far back its receipts can reach.
    pub(crate) fn fresh() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = crate::util::unix_nanos();
        Self(format!(
            "op-{:x}-{nanos:x}-{:x}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ))
    }
    /// When a [`Self::fresh`] epoch began, in Unix milliseconds.
    pub(crate) fn started_ms(&self) -> Option<u64> {
        let nanos = self.0.strip_prefix("op-")?.split('-').nth(1)?;
        u64::try_from(u128::from_str_radix(nanos, 16).ok()? / 1_000_000).ok()
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
