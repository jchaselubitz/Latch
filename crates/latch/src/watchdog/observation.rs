//! The observation stream the runtime emits and the incident engine consumes.
//!
//! An observation is evidence, not an incident: "this screen shows a trust
//! prompt", "the Hub holds a pending permission request", "the child exited
//! with signal 9". Turning evidence into incidents, timing policy, identity
//! and persistence belong to the consumer.
//!
//! Every value here is safe to log or keep: no screen text, directory,
//! command, URL or transcript content. Screens are named by a short hash.

use serde::Serialize;

use super::rules::Agent;
use crate::attention::contract::{
    AttentionCategory, AttentionCoverage, AttentionCoverageReason, AttentionKind,
    AttentionObservation, AttentionSource,
};

/// A screen rule, by id and version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct RuleRef {
    /// Stable rule id, `<agent>.<prompt>`.
    pub id: &'static str,
    /// Rule version.
    pub version: u32,
}

/// When the agent said it will retry or a limit resets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RetryInstant {
    /// Resolved at the moment the screen was read.
    At {
        /// Unix seconds.
        unix_seconds: u64,
    },
    /// A wall-clock time in a zone this host could not resolve. Carried as
    /// shown so the consumer can still say "resets at 15:00 (zone)".
    Unresolved {
        /// Hour, 0–23.
        hour: u8,
        /// Minute, 0–59.
        minute: u8,
        /// The IANA zone the agent named.
        zone: String,
    },
}

/// One piece of evidence that a session is blocked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Evidence {
    /// Where it came from.
    pub source: AttentionSource,
    /// Stable blocker key within `source`: the rule id for the screen, the
    /// request id for the Hub. Redraws, reconnects and owner restarts keep
    /// the same key; the consumer adds occurrence counting.
    pub key: String,
    /// Attention category.
    pub category: AttentionCategory,
    /// Attention kind.
    pub kind: AttentionKind,
    /// Retry or reset time, when the agent showed one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<RetryInstant>,
    /// The screen rule that matched (screen evidence only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<RuleRef>,
    /// The Hub's classification, bounded to 64 characters (structured
    /// evidence only): the pending request's kind (`command`, `sign_in`, …),
    /// or for a turn that ended in an error (key `turn_error`) the error's
    /// class (`rate_limit`, `billing_error`, `api_error`, `error`), never its
    /// message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_kind: Option<String>,
    /// The agent the evidence is about, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<Agent>,
    /// Short hash of the confirming screen (screen evidence only). Two
    /// observations of one prompt can differ here: a countdown redraws.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_hash: Option<String>,
}

impl Evidence {
    /// `(source, key)`: what a later [`WatchChange::Cleared`] names.
    pub fn id(&self) -> (AttentionSource, &str) {
        (self.source, &self.key)
    }
}

/// The agent's own phase, as the Conversation Hub normalizes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentPhase {
    /// No agent event yet.
    Starting,
    /// Between turns.
    Idle,
    /// A turn is running.
    Working,
    /// The agent waits for an answer to a request.
    AwaitingInput,
    /// The agent's conversation ended.
    Exited,
    /// The connector cannot currently read the agent.
    Unavailable,
}

/// Why the runtime believes a session's agent is making progress. Each is a
/// fact the runtime compared, never what changed: the screen by hash, the
/// transcript by a count, the foreground by process group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressSignal {
    /// The screen changed outside the agent's own status row (spinner,
    /// elapsed time, retry countdown). A redraw of that row alone is not
    /// progress.
    Screen,
    /// The Conversation Hub's transcript gained or changed items.
    Transcript,
    /// A job the agent started holds the terminal's foreground (a command
    /// running in the foreground), seen on two reads in a row.
    ForegroundCommand,
}

/// What is and is not covered for one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SessionCoverage {
    /// `full`, `limited` or `unavailable`.
    pub coverage: AttentionCoverage,
    /// Why coverage is not full, when a contract reason applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<AttentionCoverageReason>,
}

impl SessionCoverage {
    pub(crate) const fn new(
        coverage: AttentionCoverage,
        reason: Option<AttentionCoverageReason>,
    ) -> Self {
        Self { coverage, reason }
    }
}

/// Why evidence went away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClearReason {
    /// Two reads at least 500 ms apart no longer show it (screen), or the
    /// Hub no longer holds the request (structured).
    Gone,
    /// The session's child exited.
    SessionExited,
    /// The runtime stopped watching the session.
    Unwatched,
}

/// Why the runtime stopped watching a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnwatchReason {
    /// The child exited.
    Exited,
    /// The session directory is gone.
    Removed,
    /// More recently active sessions took the capacity.
    Capacity,
    /// The runtime is stopping.
    Stopped,
}

/// One change in what the runtime knows about a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WatchChange {
    /// The runtime started watching the session.
    Watching {
        /// Coverage at the start.
        coverage: SessionCoverage,
    },
    /// Evidence appeared or changed (same `(source, key)`, new detail such
    /// as a retry time). Screen evidence is reported only after two identical
    /// evaluations at least 500 ms apart.
    Observed {
        /// The evidence.
        evidence: Evidence,
    },
    /// Evidence that was observed is no longer there.
    Cleared {
        /// The evidence's source.
        source: AttentionSource,
        /// The evidence's key.
        key: String,
        /// Why.
        reason: ClearReason,
    },
    /// Kernel observation was lost (a request timed out or the socket
    /// broke) or came back. While `unknown`, nothing is observed or cleared
    /// from the screen or lifecycle: earlier evidence stands, frozen.
    Observation {
        /// `live` or `unknown`.
        observation: AttentionObservation,
    },
    /// The Hub's phase for the agent changed.
    Phase {
        /// The new phase.
        phase: AgentPhase,
    },
    /// The agent is making progress. Sent at most once per
    /// [`super::PROGRESS_INTERVAL`] per session while progress continues, and
    /// at once on the first progress after a quiet interval.
    Progress {
        /// What showed it.
        signal: ProgressSignal,
    },
    /// The known agent holding a shell session's foreground appeared or
    /// left (returned to the shell).
    Foreground {
        /// The agent now in the foreground, if any.
        #[serde(skip_serializing_if = "Option::is_none")]
        agent: Option<Agent>,
    },
    /// The session's child exited.
    Exited {
        /// Exit status, when it exited normally.
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<i32>,
        /// Terminating signal, when it was signalled.
        #[serde(skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
    },
    /// `latch stop` (or another Latch caller) asked the session to stop.
    /// An exit shortly after it is intentional, not a crash.
    StopRequested,
    /// Coverage changed.
    Coverage {
        /// The new coverage.
        coverage: SessionCoverage,
    },
    /// The runtime stopped watching the session.
    Unwatched {
        /// Why.
        reason: UnwatchReason,
    },
}

/// One entry of the observation stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WatchEvent {
    /// Runtime-wide sequence number, strictly increasing. A gap means the
    /// receiver lagged; it then resynchronizes from
    /// [`super::RuntimeHandle::sessions`].
    pub seq: u64,
    /// Session id.
    pub session: String,
    /// Unix milliseconds of the read that produced the change.
    pub at_unix_ms: u64,
    /// The change.
    #[serde(flatten)]
    pub change: WatchChange,
}

/// Everything the runtime currently holds for one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionView {
    /// Session id.
    pub session: String,
    /// Coverage.
    pub coverage: SessionCoverage,
    /// Whether kernel observation is live.
    pub observation: AttentionObservation,
    /// Confirmed evidence, structured first.
    pub evidence: Vec<Evidence>,
    /// The Hub's phase, when the Hub observes the session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<AgentPhase>,
    /// The agent whose screens are evaluated, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<Agent>,
    /// Whether the agent is known only from the foreground process and the
    /// screen signature (a shell session), not from the launch.
    pub agent_from_foreground: bool,
    /// Unix seconds of the last child output or input, from latchd.
    pub activity: u64,
}
