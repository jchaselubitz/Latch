//! The session watchdog: passive observation of blockers an agent cannot
//! report itself, such as a workspace-trust prompt painted before any hook
//! exists. See `docs/DECISION_SESSION_WATCHDOG.md`.
//!
//! - [`rules`]: pure screen rules, one rendered screen in, at most one
//!   observation out.
//! - [`Runtime`]: watches every running session with passive kernel requests
//!   (`Stat`, a text `Snapshot` with no scrollback, `Subscribe`) and emits a
//!   typed stream of [`WatchEvent`]s: structured evidence from the
//!   Conversation Hub, screen evidence confirmed on a second read, and
//!   lifecycle facts. It never attaches, resizes, writes or signals.
//! - [`owner`]: who runs the runtime (decision D1), including the headless
//!   owner `latch create` starts when no gateway holds the Hub lock.
//!
//! Incidents, timing policy and persistence are the consumer's: the runtime
//! reports evidence and clears it when it goes away, nothing more.

mod clock;
mod confirm;
mod kernel;
pub mod observation;
pub mod owner;
pub mod rules;
mod runtime;
mod session;
pub mod structured;

pub use confirm::CONFIRM_AFTER;
pub use kernel::REQUEST_TIMEOUT;
pub use observation::{
    AgentPhase, ClearReason, Evidence, ProgressSignal, RetryInstant, RuleRef, SessionCoverage,
    SessionView, UnwatchReason, WatchChange, WatchEvent,
};
pub use runtime::{
    Runtime, RuntimeConfig, RuntimeHandle, WatchSetting, DEFAULT_CAPACITY, SCAN_INTERVAL,
    STREAM_CAPACITY,
};
pub use session::{ACTIVE_INTERVAL, IDLE_INTERVAL, MIN_SNAPSHOT_GAP, PROGRESS_INTERVAL};
pub use structured::{PendingRequest, StructuredSource, StructuredView, TurnErrorClass};
