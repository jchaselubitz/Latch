//! The session watchdog: passive observation of blockers an agent cannot
//! report itself, such as a workspace-trust prompt painted before any hook
//! exists. See `docs/DECISION_SESSION_WATCHDOG.md`.
//!
//! Only the screen rules live here so far. They are pure: the runtime that
//! reads latchd snapshots, confirms a candidate on a second read and opens
//! incidents is built on top of them.

pub mod rules;
