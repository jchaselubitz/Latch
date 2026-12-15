//! Session attention: the published contract for incidents, and the
//! incident engine that produces them from the watchdog's observations.
//!
//! - [`contract`]: the generated `schemas/attention/v1` types.
//! - [`Engine`]: observations in, incidents with one identity per blocker
//!   out, under the timing policy of decision D9, kept in a durable store
//!   with an ordered journal under `~/.latch/attention/` (decision D4).
//! - [`Attention`] and [`start`]: the engine running in the gateway owner
//!   next to the watchdog runtime, and the handle the query routes, CLI,
//!   push and subscriptions read and write through.
//! - [`delivery`]: subscriptions: the durable, per-destination delivery of
//!   journal events to webhooks, and the `local_stream` reader.
//!
//! See `docs/DECISION_ATTENTION_INBOX.md` and
//! `docs/DECISION_SESSION_WATCHDOG.md`.

pub mod clock;
pub mod config;
pub mod contract;
pub mod delivery;
mod driver;
mod engine;
pub mod store;

pub use clock::{Clock, FakeClock, SystemClock};
pub use config::{Bounds, EngineConfig, Timing, WatchdogMode};
pub use driver::{start, start_in, Attention, Driver, Running, TICK_INTERVAL};
pub use engine::{
    AttentionAlert, Engine, EngineError, ListFilter, ObservationSource, StoreStats,
    DEFAULT_EVENTS_PAGE, DEFAULT_HISTORY_PAGE, EVENT_CHANNEL_CAPACITY, MAX_DESTINATIONS,
    MAX_REVOKED_DESTINATIONS,
};
pub use store::{attention_dir, LoadReport, PruneReport};
