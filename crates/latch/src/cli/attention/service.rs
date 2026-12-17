//! The attention operations every surface shares.
//!
//! The gateway routes, the owner's local socket and the `latch attention`
//! commands that run with no owner all call the same [`Service`], so one
//! incident reads the same everywhere and a rule (what a muted incident is,
//! what clearing removes) lives in one place.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::attention::contract::{
    AttentionActorKind, AttentionCursor, AttentionEventsResponse, AttentionExplicitWatch,
    AttentionHistory, AttentionIncident, AttentionList, AttentionNoteCode, AttentionPreferences,
    AttentionSessionSummary, AttentionStatus, AttentionUrgency, AttentionWatchAgent,
    ATTENTION_SCHEMA_VERSION,
};
use crate::attention::{Attention, EngineError, ListFilter, WatchdogMode};
use crate::cli::json::{
    AttentionClearCounts, AttentionClearReport, AttentionClearScope, ATTENTION_CLEAR_REPORT_SCHEMA,
};
use crate::watchdog::{RuntimeHandle, WatchSetting};

/// Longest a single events request may wait for news.
pub const MAX_EVENTS_WAIT: Duration = Duration::from_secs(30);
/// Events returned by one request unless the caller asks for fewer.
pub const DEFAULT_EVENTS_LIMIT: usize = 100;
/// Most events one request returns.
pub const MAX_EVENTS_LIMIT: usize = 500;
/// How often a waiting request looks again even without a wake-up, so a
/// clear (which appends no event) is noticed promptly.
const WAIT_SLICE: Duration = Duration::from_millis(250);

/// Why a request was refused.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ServiceError {
    /// No incident has that id.
    #[error("no incident {0}")]
    NotFound(String),
    /// The incident exists but is resolved, so it can no longer change.
    #[error("incident {0} is already resolved")]
    Resolved(String),
    /// A value is outside the contract.
    #[error("invalid {0}")]
    Invalid(String),
    /// The cursor is not `<epoch>:<seq>`.
    #[error("invalid cursor")]
    InvalidCursor,
    /// The store could not be written.
    #[error("attention store: {0}")]
    Store(String),
    /// No destination has that id.
    #[error("no destination {0}")]
    NoDestination(String),
    /// The destination was revoked; a revoked destination never changes again.
    #[error("destination {0} is revoked")]
    DestinationRevoked(String),
    /// The destination is paused; resume it first.
    #[error("destination {0} is paused")]
    DestinationPaused(String),
    /// An MCP Events callback failed its verification.
    #[error("the callback did not pass verification: {0}")]
    Callback(String),
}

impl ServiceError {
    /// The stable code clients branch on.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::Resolved(_) => "already_resolved",
            Self::Invalid(_) => "invalid_request",
            Self::InvalidCursor => "invalid_cursor",
            Self::Store(_) => "store_error",
            Self::NoDestination(_) => "destination_not_found",
            Self::DestinationRevoked(_) => "destination_revoked",
            Self::DestinationPaused(_) => "destination_paused",
            Self::Callback(_) => "callback_failed",
        }
    }
}

impl From<EngineError> for ServiceError {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::NotOpen(id) => Self::NotFound(id),
            EngineError::Invalid(what) => Self::Invalid(what.to_owned()),
            EngineError::InvalidCursor => Self::InvalidCursor,
            EngineError::TooManyDestinations => Self::Invalid(format!(
                "destination: at most {} destinations",
                crate::attention::MAX_DESTINATIONS
            )),
            EngineError::NoDestination(id) => Self::NoDestination(id),
            EngineError::Store(message) => Self::Store(message),
        }
    }
}

/// Store bounds and their current use, for human output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsReport {
    /// `off`, `shadow` or `on`.
    pub mode: String,
    /// Store epoch.
    pub store_epoch: String,
    /// Open incidents.
    pub open: u64,
    /// Open limit.
    pub open_limit: u64,
    /// Incidents not opened because the open limit was reached.
    pub refused_open: u64,
    /// Resolved incidents held.
    pub history: u64,
    /// History limit.
    pub history_limit: u64,
    /// Journal events held.
    pub journal: u64,
    /// Journal limit.
    pub journal_limit: u64,
    /// Cursor of the newest event.
    pub as_of: AttentionCursor,
}

/// A handle on the owner's incident engine, and the runtime whose per-session
/// settings preferences change. Cheap to clone.
#[derive(Clone)]
pub struct Service {
    attention: Attention,
    runtime: Option<RuntimeHandle>,
    delivery: Option<crate::attention::delivery::Handle>,
    mcp_local_callbacks: bool,
}

impl Service {
    /// Wraps the engine handle. `runtime` is given by an owner that runs the
    /// watchdog, so a `watch` setting takes effect at once.
    pub fn new(attention: Attention, runtime: Option<RuntimeHandle>) -> Self {
        Self {
            attention,
            runtime,
            delivery: None,
            mcp_local_callbacks: false,
        }
    }

    /// Lets MCP Events callbacks use plain HTTP and loopback or private
    /// addresses. For tests against a local fake: no setting, command or
    /// MCP request turns this on.
    pub fn allow_local_mcp_callbacks_for_testing(mut self) -> Self {
        self.mcp_local_callbacks = true;
        self
    }

    /// Whether [`Self::allow_local_mcp_callbacks_for_testing`] was called.
    pub fn mcp_local_callbacks(&self) -> bool {
        self.mcp_local_callbacks
    }

    /// Attaches the owner's delivery engine, so a destination change (pause,
    /// revoke, a new webhook) reaches its delivery task at once.
    pub fn with_delivery(mut self, delivery: crate::attention::delivery::Handle) -> Self {
        self.delivery = Some(delivery);
        self
    }

    /// The delivery engine, when this service runs in an owner that has one.
    pub fn delivery(&self) -> Option<&crate::attention::delivery::Handle> {
        self.delivery.as_ref()
    }

    /// The engine handle.
    pub fn attention(&self) -> &Attention {
        &self.attention
    }

    /// Open incidents (or resolved ones) matching `filter`.
    pub fn list(&self, filter: &ListFilter) -> AttentionList {
        self.attention.list(filter)
    }

    /// One incident, open or resolved.
    pub fn incident(&self, id: &str) -> Result<AttentionIncident, ServiceError> {
        self.attention
            .get(id)
            .ok_or_else(|| ServiceError::NotFound(id.to_owned()))
    }

    /// Resolved incidents, newest first.
    pub fn history(
        &self,
        page: Option<&str>,
        limit: Option<usize>,
    ) -> Result<AttentionHistory, ServiceError> {
        Ok(self
            .attention
            .history(page, limit.unwrap_or(DEFAULT_EVENTS_LIMIT))?)
    }

    /// Journal events after `after`, or a gap with a snapshot. Never waits.
    pub fn events_after(
        &self,
        after: Option<&str>,
        limit: Option<usize>,
    ) -> Result<AttentionEventsResponse, ServiceError> {
        let limit = limit
            .unwrap_or(DEFAULT_EVENTS_LIMIT)
            .clamp(1, MAX_EVENTS_LIMIT);
        Ok(self.attention.events_after(after, limit)?)
    }

    /// Like [`Self::events_after`], but when there is nothing yet waits up
    /// to `wait` for the next event, a gap, or the deadline: a long poll.
    pub async fn events(
        &self,
        after: Option<&str>,
        limit: Option<usize>,
        wait: Duration,
    ) -> Result<AttentionEventsResponse, ServiceError> {
        let wait = wait.min(MAX_EVENTS_WAIT);
        // Subscribe before the first look so nothing slips between them.
        let mut live = self.attention.subscribe_events();
        let deadline = Instant::now() + wait;
        loop {
            let response = self.events_after(after, limit)?;
            let quiet = matches!(&response, AttentionEventsResponse::EventsPage(page) if page.events.is_empty());
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !quiet || remaining.is_zero() {
                return Ok(response);
            }
            let _ = tokio::time::timeout(remaining.min(WAIT_SLICE), live.recv()).await;
        }
    }

    /// Records who is looking at an open incident. Never changes status.
    pub fn acknowledge(
        &self,
        id: &str,
        actor_kind: AttentionActorKind,
        actor_ref: &str,
        note: Option<AttentionNoteCode>,
    ) -> Result<AttentionIncident, ServiceError> {
        match self.attention.acknowledge(id, actor_kind, actor_ref, note) {
            Err(EngineError::NotOpen(id)) => {
                if self.attention.get(&id).is_some() {
                    Err(ServiceError::Resolved(id))
                } else {
                    Err(ServiceError::NotFound(id))
                }
            }
            other => Ok(other?),
        }
    }

    /// The stored preferences.
    pub fn preferences(&self) -> AttentionPreferences {
        self.attention.preferences()
    }

    /// Replaces the preferences and applies the explicit watches that
    /// changed to the running watchdog.
    pub fn set_preferences(
        &self,
        preferences: AttentionPreferences,
    ) -> Result<AttentionPreferences, ServiceError> {
        let (previous, stored) = self.attention.with(|engine| {
            let previous = engine.preferences();
            engine
                .set_preferences(preferences)
                .map(|stored| (previous, stored))
        })?;
        self.apply_watches(&previous.explicit_watches, &stored.explicit_watches);
        Ok(stored)
    }

    /// Updates completion pushes without replacing the other alert settings.
    pub fn set_completion_alerts(
        &self,
        enabled: bool,
    ) -> Result<AttentionPreferences, ServiceError> {
        Ok(self
            .attention
            .with(|engine| engine.set_completion_alerts(enabled))?)
    }

    /// Mutes or unmutes one session. A muted incident stays open and
    /// visible; only notifications stop.
    pub fn mute_session(
        &self,
        session: &str,
        muted: bool,
    ) -> Result<AttentionPreferences, ServiceError> {
        Ok(self.attention.with(|engine| {
            let mut preferences = engine.preferences();
            preferences.muted_sessions.retain(|known| known != session);
            if muted {
                preferences.muted_sessions.push(session.to_owned());
            }
            engine.set_preferences(preferences)
        })?)
    }

    /// Makes the watchdog read one session's screen as `agent`'s, or, with
    /// `None`, goes back to the automatic setting.
    pub fn watch_session(
        &self,
        session: &str,
        agent: Option<AttentionWatchAgent>,
    ) -> Result<AttentionPreferences, ServiceError> {
        let (previous, stored) = self.attention.with(|engine| {
            let previous = engine.preferences();
            let mut preferences = previous.clone();
            preferences
                .explicit_watches
                .retain(|watch| watch.session_ref != session);
            if let Some(agent) = agent {
                preferences.explicit_watches.push(AttentionExplicitWatch {
                    session_ref: session.to_owned(),
                    agent,
                });
            }
            engine
                .set_preferences(preferences)
                .map(|stored| (previous, stored))
        })?;
        self.apply_watches(&previous.explicit_watches, &stored.explicit_watches);
        Ok(stored)
    }

    fn apply_watches(&self, before: &[AttentionExplicitWatch], after: &[AttentionExplicitWatch]) {
        let Some(runtime) = &self.runtime else { return };
        for watch in before {
            if !after
                .iter()
                .any(|kept| kept.session_ref == watch.session_ref)
            {
                runtime.set_watch(&watch.session_ref, WatchSetting::Auto);
            }
        }
        for watch in after {
            let agent = match watch.agent {
                AttentionWatchAgent::Claude => crate::watchdog::rules::Agent::ClaudeCode,
                AttentionWatchAgent::Codex => crate::watchdog::rules::Agent::Codex,
            };
            runtime.set_watch(&watch.session_ref, WatchSetting::Agent(agent));
        }
    }

    /// Removes resolved incidents and their events (`History`), or
    /// everything under a new store epoch (`All`), and says what went.
    pub fn clear(&self, scope: AttentionClearScope) -> Result<AttentionClearReport, ServiceError> {
        self.attention.with(|engine| {
            let before = engine.stats();
            let outboxes = engine
                .destinations()
                .iter()
                .filter(|destination| engine.outbox_cursor(&destination.destination_id).is_some())
                .count() as u64;
            match scope {
                AttentionClearScope::History => engine.clear_history()?,
                AttentionClearScope::All => engine.clear_all()?,
            }
            let after = engine.stats();
            let removed = match scope {
                AttentionClearScope::History => AttentionClearCounts {
                    open_incidents: 0,
                    resolved_incidents: before.history as u64,
                    events: (before.journal as u64).saturating_sub(after.journal as u64),
                    outbox_cursors: 0,
                },
                AttentionClearScope::All => AttentionClearCounts {
                    open_incidents: before.open as u64,
                    resolved_incidents: before.history as u64,
                    events: before.journal as u64,
                    outbox_cursors: outboxes,
                },
            };
            Ok::<_, ServiceError>(AttentionClearReport {
                schema: ATTENTION_CLEAR_REPORT_SCHEMA.to_owned(),
                protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
                scope,
                removed,
                open_remaining: after.open as u64,
                epoch_changed: before.epoch != after.epoch,
                as_of: after.as_of,
            })
        })
    }

    /// Bounds and use.
    pub fn stats(&self) -> StatsReport {
        let stats = self.attention.stats();
        StatsReport {
            mode: stats.mode.as_str().to_owned(),
            store_epoch: stats.epoch,
            open: stats.open as u64,
            open_limit: stats.open_limit as u64,
            refused_open: stats.refused_open,
            history: stats.history as u64,
            history_limit: stats.history_limit as u64,
            journal: stats.journal as u64,
            journal_limit: stats.journal_limit as u64,
            as_of: stats.as_of,
        }
    }

    /// The configured mode.
    pub fn mode(&self) -> WatchdogMode {
        self.attention.mode()
    }

    /// The most urgent open incident of each session, for session list rows.
    pub fn session_summaries(&self) -> HashMap<String, AttentionSessionSummary> {
        let list = self.attention.list(&ListFilter {
            status: Some(AttentionStatus::Open),
            ..ListFilter::default()
        });
        let mut best: HashMap<String, &AttentionIncident> = HashMap::new();
        for incident in &list.incidents {
            let replace = best
                .get(&incident.session_ref)
                .is_none_or(|current| more_urgent(incident, current));
            if replace {
                best.insert(incident.session_ref.clone(), incident);
            }
        }
        best.into_iter()
            .map(|(session, incident)| (session, session_summary(incident)))
            .collect()
    }
}

/// Rank of an urgency, most urgent first.
pub fn urgency_rank(urgency: AttentionUrgency) -> u8 {
    match urgency {
        AttentionUrgency::ActionRequired => 0,
        AttentionUrgency::Waiting => 1,
        AttentionUrgency::Advisory => 2,
    }
}

/// Whether `incident` should stand for its session ahead of `current`: a
/// more urgent incident wins, and the earlier-opened one breaks a tie.
pub fn more_urgent(incident: &AttentionIncident, current: &AttentionIncident) -> bool {
    (urgency_rank(incident.urgency), &incident.opened_at)
        < (urgency_rank(current.urgency), &current.opened_at)
}

/// The session-list summary of the incident that stands for a session.
pub fn session_summary(incident: &AttentionIncident) -> AttentionSessionSummary {
    AttentionSessionSummary {
        incident_id: incident.incident_id.clone(),
        category: incident.category,
        summary_code: incident.summary_code,
        since: incident.opened_at.clone(),
    }
}

/// The actor reference recorded for a device that is not already a valid
/// one (at most 64 characters of letters, digits, `_` and `-`).
pub fn actor_ref_for_device(device: &str) -> String {
    use sha2::{Digest, Sha256};
    let plain = !device.is_empty()
        && device.len() <= 64
        && device
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if plain {
        return device.to_owned();
    }
    let digest = Sha256::digest(device.as_bytes());
    format!("dev_{}", crate::hex::encode(&digest[..16]))
}

/// The actor reference of the person at this Mac's terminal.
pub const LOCAL_ACTOR: &str = "local";
