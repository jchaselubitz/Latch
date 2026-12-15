//! The incident engine: the watchdog's observation stream in, incidents
//! with one identity per blocker out.
//!
//! State machine (plan §5): evidence (or a lifecycle fact) makes a
//! *candidate*; a candidate that holds is an **open** incident; resolution
//! evidence makes it **resolved**. While open, an incident changes through
//! `updated` revisions (a source merged, a retry time moved, urgency
//! escalated, observation lost or regained, muting), `acknowledged`
//! revisions, and never resolves by being acknowledged or muted.
//!
//! - **Identity.** `inc_` + digest of `(session, category, blockerKey,
//!   occurrence)`. The blocker key is the structured request id when one
//!   exists, else the rule id; the occurrence counts earlier incidents with
//!   the same key that resolved. Redraws, reconnects and owner restarts keep
//!   the identity; a recurrence after resolution gets a new one.
//! - **Merging.** Evidence of one category on one session is one incident.
//!   A structured request merges with the screen prompt it shows; the
//!   structured action wins. A different request after the first one was
//!   answered is a new incident.
//! - **Priority.** An open actionable incident blocks `possibly_stalled` and
//!   supersedes an open one.
//! - **Unknown.** Lost observation freezes a session's incidents (no
//!   resolution, no escalation) and marks them `unknown`; when observation
//!   returns, nothing is reported until the runtime has rechecked.
//! - **Restart.** Incidents found open in the store are not announced again;
//!   they wait for their evidence to be confirmed, and resolve only if it is
//!   not.
//!
//! Alertability is carried by urgency, the only contract field for it:
//! `waiting` is status only (a connection retry under 60 s, a short rate
//! limit); `action_required` and `advisory` are alertable. An incident
//! becomes alertable at most once; that moment is offered to notifiers as an
//! [`AttentionAlert`] when the mode is `on` and the incident is not muted.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

use sha2::Digest;
use tokio::sync::broadcast;

use super::clock::{rfc3339, Clock};
use super::config::{EngineConfig, WatchdogMode};
use super::contract::{
    AttentionActorKind, AttentionCapacity, AttentionCategory, AttentionCoverage, AttentionCursor,
    AttentionDestination, AttentionEvent, AttentionEventType, AttentionEventsPage,
    AttentionEventsResponse, AttentionGapReason, AttentionGapSnapshot, AttentionHealth,
    AttentionHistory, AttentionIncident, AttentionKind, AttentionList, AttentionNoteCode,
    AttentionObservation, AttentionPreferences, AttentionResolution, AttentionSessionCoverage,
    AttentionSource, AttentionStatus, AttentionSuggestedAction, AttentionSummaryCode,
    AttentionUrgency, ATTENTION_HISTORY_SCHEMA, ATTENTION_LIST_SCHEMA,
    ATTENTION_PREFERENCES_SCHEMA, ATTENTION_SCHEMA_VERSION, ATTENTION_SNAPSHOT_SCHEMA,
};
use super::store::{
    parse_cursor, valid_destination_id, Draft, IncidentMeta, LoadReport, OpenIncident, PruneReport,
    Store,
};
use crate::attention::contract::AttentionAcknowledgement;
use crate::watchdog::rules::Agent;
use crate::watchdog::{
    AgentPhase, ClearReason, Evidence, RetryInstant, SessionView, UnwatchReason, WatchChange,
    WatchEvent,
};

/// An exit this soon after the Hub saw the turn vanish still counts as
/// during work.
const TURN_LOST_WINDOW_MS: u64 = 5_000;

/// Destinations held at once (plan §8).
pub const MAX_DESTINATIONS: usize = 16;
/// Revoked destination records kept readable for history. Revoked records
/// do not count toward [`MAX_DESTINATIONS`]; once more than this many are
/// held, the one revoked longest ago is dropped, so the store stays
/// bounded. A re-put of a revoked id counts as a new revocation.
pub const MAX_REVOKED_DESTINATIONS: usize = 16;
/// Events a reader may fall behind on the live event channel.
pub const EVENT_CHANNEL_CAPACITY: usize = 1024;
/// Default page size of [`Engine::events_after`].
pub const DEFAULT_EVENTS_PAGE: usize = 500;
/// Default page size of [`Engine::history`].
pub const DEFAULT_HISTORY_PAGE: usize = 100;

/// Where the engine reads what the runtime currently knows: the watchdog
/// [`crate::watchdog::RuntimeHandle`] in production, a fake in tests.
pub trait ObservationSource: Send + Sync + 'static {
    /// The observation stream, the snapshot it starts after, and that
    /// snapshot's sequence number.
    fn subscribe(&self) -> (broadcast::Receiver<WatchEvent>, Vec<SessionView>, u64);
    /// Everything held for every watched session.
    fn sessions(&self) -> Vec<SessionView>;
    /// Coverage of every running session, watched or not.
    fn coverage(&self) -> Vec<AttentionSessionCoverage>;
    /// Watch capacity.
    fn capacity(&self) -> AttentionCapacity;
}

impl ObservationSource for crate::watchdog::RuntimeHandle {
    fn subscribe(&self) -> (broadcast::Receiver<WatchEvent>, Vec<SessionView>, u64) {
        crate::watchdog::RuntimeHandle::subscribe(self)
    }
    fn sessions(&self) -> Vec<SessionView> {
        crate::watchdog::RuntimeHandle::sessions(self)
    }
    fn coverage(&self) -> Vec<AttentionSessionCoverage> {
        crate::watchdog::RuntimeHandle::coverage(self)
    }
    fn capacity(&self) -> AttentionCapacity {
        crate::watchdog::RuntimeHandle::capacity(self)
    }
}

/// The moment an incident first became alertable, for notifiers (phone
/// push, Desktop). Offered only in mode `on` and only when not muted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionAlert {
    /// The incident.
    pub incident_id: String,
    /// Its session.
    pub session_ref: String,
    /// Its category.
    pub category: AttentionCategory,
    /// Its urgency when it became alertable.
    pub urgency: AttentionUrgency,
    /// Its revision at that moment. With the incident id it names the
    /// alert, so a notifier can deduplicate it.
    pub revision: u64,
    /// The journal position of the event that made it alertable.
    pub cursor: AttentionCursor,
}

/// Filters of [`Engine::list`]. Empty means everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListFilter {
    /// `open` (the default when `None`) or `resolved` (from history).
    pub status: Option<AttentionStatus>,
    /// Only these categories.
    pub categories: Vec<AttentionCategory>,
    /// Only these urgencies.
    pub urgencies: Vec<AttentionUrgency>,
    /// Only these sessions.
    pub sessions: Vec<String>,
}

/// Bounds and their current use, for `latch attention` to surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreStats {
    /// Mode.
    pub mode: WatchdogMode,
    /// Store epoch.
    pub epoch: String,
    /// Open incidents.
    pub open: usize,
    /// Open limit.
    pub open_limit: usize,
    /// Incidents not opened because the open limit was reached.
    pub refused_open: u64,
    /// Resolved incidents held.
    pub history: usize,
    /// History limit.
    pub history_limit: usize,
    /// Journal events held.
    pub journal: usize,
    /// Journal limit.
    pub journal_limit: usize,
    /// Cursor of the newest event.
    pub as_of: AttentionCursor,
    /// Cursors before this sequence get a gap answer.
    pub removed_through: u64,
    /// Last pruning pass, Unix ms (0: never).
    pub last_prune_ms: u64,
}

/// Why a request to the engine was refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EngineError {
    /// No open incident has that id.
    #[error("no open incident {0}")]
    NotOpen(String),
    /// A value is outside the contract.
    #[error("invalid {0}")]
    Invalid(&'static str),
    /// The cursor is not `<epoch>:<seq>`.
    #[error("invalid cursor")]
    InvalidCursor,
    /// Destination limit reached.
    #[error("at most {MAX_DESTINATIONS} destinations")]
    TooManyDestinations,
    /// No destination has that id.
    #[error("no destination {0}")]
    NoDestination(String),
    /// The store could not be written.
    #[error("attention store: {0}")]
    Store(String),
}

impl From<std::io::Error> for EngineError {
    fn from(error: std::io::Error) -> Self {
        Self::Store(error.to_string())
    }
}

/// Categories that open from evidence; the others come from lifecycle.
const EVIDENCE_CATEGORIES: [AttentionCategory; 4] = [
    AttentionCategory::NeedsInput,
    AttentionCategory::SignInRequired,
    AttentionCategory::ConnectionProblem,
    AttentionCategory::RateLimited,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingExit {
    at_ms: u64,
    kind: AttentionKind,
}

/// What the engine holds in memory for one session. Rebuilt from the
/// runtime after a restart; never persisted.
#[derive(Debug, Clone)]
struct Track {
    evidence: Vec<Evidence>,
    phase: Option<AgentPhase>,
    work_since_ms: Option<u64>,
    /// When the Hub last reported the turn ending in `exited` or
    /// `unavailable`: the Hub can see the agent go before the kernel
    /// reports the exit.
    turn_lost_ms: Option<u64>,
    last_progress_ms: u64,
    /// Observation as reported to clients; `Unknown` until a recheck after
    /// observation returned.
    observation: AttentionObservation,
    /// Observation returned at this time; the recheck is under way.
    live_pending_since: Option<u64>,
    /// Incidents found open (restart, re-watch) are not resolved for lack
    /// of evidence before this time.
    recheck_until: Option<u64>,
    coverage: AttentionCoverage,
    foreground: Option<Agent>,
    stop_requested_ms: Option<u64>,
    pending_exit: Option<PendingExit>,
    exited: bool,
    unwatched: bool,
}

impl Track {
    fn new(now_ms: u64) -> Self {
        Self {
            evidence: Vec::new(),
            phase: None,
            work_since_ms: None,
            turn_lost_ms: None,
            last_progress_ms: now_ms,
            observation: AttentionObservation::Live,
            live_pending_since: None,
            recheck_until: None,
            coverage: AttentionCoverage::Full,
            foreground: None,
            stop_requested_ms: None,
            pending_exit: None,
            exited: false,
            unwatched: false,
        }
    }

    fn frozen(&self) -> bool {
        self.observation == AttentionObservation::Unknown || self.live_pending_since.is_some()
    }

    fn turn_active(&self) -> bool {
        matches!(
            self.phase,
            Some(AgentPhase::Working | AgentPhase::AwaitingInput)
        )
    }

    /// Whether an exit at `at_ms` happened during work: the turn is still
    /// active, or the Hub saw it vanish just before.
    fn working_at(&self, at_ms: u64) -> bool {
        self.turn_active()
            || self
                .turn_lost_ms
                .is_some_and(|lost| at_ms.saturating_sub(lost) <= TURN_LOST_WINDOW_MS)
    }
}

/// The attributes evidence or a lifecycle fact gives an incident.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shape {
    kind: AttentionKind,
    urgency: AttentionUrgency,
    human_action: bool,
    summary: AttentionSummaryCode,
    suggested: AttentionSuggestedAction,
    retry_at: Option<String>,
    sources: Vec<AttentionSource>,
}

fn code<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn digest(parts: &[&str]) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"latch-attention-identity/v1");
    for part in parts {
        hasher.update([0]);
        hasher.update(part.as_bytes());
    }
    crate::hex::encode(&hasher.finalize()[..16])
}

/// `ses_` followed by 1–64 ASCII letters or digits: the contract's
/// session reference.
fn valid_session(session: &str) -> bool {
    session.strip_prefix("ses_").is_some_and(|rest| {
        !rest.is_empty() && rest.len() <= 64 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn valid_actor(actor: &str) -> bool {
    !actor.is_empty()
        && actor.len() <= 64
        && actor
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn alertable(urgency: AttentionUrgency) -> bool {
    urgency != AttentionUrgency::Waiting
}

fn retry_ms(evidence: &Evidence) -> Option<Option<u64>> {
    match &evidence.retry_at {
        Some(RetryInstant::At { unix_seconds }) => Some(Some(unix_seconds.saturating_mul(1000))),
        Some(RetryInstant::Unresolved { .. }) => Some(None),
        None => None,
    }
}

fn needs_input_summary(kind: AttentionKind) -> AttentionSummaryCode {
    match kind {
        AttentionKind::WorkspaceTrust => AttentionSummaryCode::WaitingForDirectoryTrust,
        AttentionKind::Permission => AttentionSummaryCode::WaitingForPermission,
        AttentionKind::Choice => AttentionSummaryCode::WaitingForChoice,
        AttentionKind::Question => AttentionSummaryCode::WaitingForAnswer,
        AttentionKind::PlanApproval => AttentionSummaryCode::WaitingForPlanApproval,
        AttentionKind::Elicitation => AttentionSummaryCode::WaitingForInformation,
        _ => AttentionSummaryCode::WaitingForConfirmation,
    }
}

/// Kinds the contract lists for `needs_input`; anything else (an
/// unclassified Hub request) is shown as a confirmation, the most generic
/// one, because the closed schema has no "unknown" kind.
fn needs_input_kind(kind: AttentionKind) -> AttentionKind {
    match kind {
        AttentionKind::WorkspaceTrust
        | AttentionKind::Permission
        | AttentionKind::Choice
        | AttentionKind::Confirmation
        | AttentionKind::Question
        | AttentionKind::PlanApproval
        | AttentionKind::Elicitation => kind,
        _ => AttentionKind::Confirmation,
    }
}

fn evidence_shape(
    category: AttentionCategory,
    evidence: &[&Evidence],
    first_seen_ms: u64,
    now_ms: u64,
    config: &EngineConfig,
) -> Shape {
    let structured = evidence
        .iter()
        .find(|evidence| evidence.source == AttentionSource::Structured);
    let screen = evidence
        .iter()
        .find(|evidence| evidence.source == AttentionSource::Screen);
    let mut sources: Vec<AttentionSource> = Vec::new();
    for evidence in evidence {
        if !sources.contains(&evidence.source) {
            sources.push(evidence.source);
        }
    }
    sources.sort_by_key(|source| *source as u8);
    let waited = now_ms.saturating_sub(first_seen_ms);
    match category {
        AttentionCategory::SignInRequired => Shape {
            kind: AttentionKind::SignIn,
            urgency: AttentionUrgency::ActionRequired,
            human_action: true,
            summary: AttentionSummaryCode::SignInRequired,
            suggested: AttentionSuggestedAction::SignIn,
            retry_at: None,
            sources,
        },
        AttentionCategory::ConnectionProblem => {
            let exhausted = evidence
                .iter()
                .any(|evidence| evidence.kind == AttentionKind::RetriesExhausted);
            let retry_at = evidence
                .iter()
                .filter_map(|evidence| retry_ms(evidence).flatten())
                .max()
                .map(rfc3339);
            if exhausted {
                Shape {
                    kind: AttentionKind::RetriesExhausted,
                    urgency: AttentionUrgency::ActionRequired,
                    human_action: true,
                    summary: AttentionSummaryCode::ConnectionRetriesExhausted,
                    suggested: AttentionSuggestedAction::OpenTerminal,
                    retry_at: None,
                    sources,
                }
            } else {
                let sustained = waited >= config.timing.connection_alert_after.as_millis() as u64;
                Shape {
                    kind: AttentionKind::Retrying,
                    urgency: if sustained {
                        AttentionUrgency::ActionRequired
                    } else {
                        AttentionUrgency::Waiting
                    },
                    human_action: false,
                    summary: AttentionSummaryCode::ConnectionRetrying,
                    suggested: AttentionSuggestedAction::Wait,
                    retry_at,
                    sources,
                }
            }
        }
        AttentionCategory::RateLimited => {
            let over = config.timing.rate_limit_alert_over.as_millis() as u64;
            // A known reset time; `None` inside means shown but not
            // resolvable on this host; no time at all means the agent asks
            // for a decision (manual action).
            let reset: Option<Option<u64>> = evidence
                .iter()
                .filter_map(|evidence| retry_ms(evidence))
                .max();
            match reset {
                None => Shape {
                    kind: AttentionKind::RateLimit,
                    urgency: AttentionUrgency::ActionRequired,
                    human_action: true,
                    summary: AttentionSummaryCode::RateLimitActionRequired,
                    suggested: AttentionSuggestedAction::OpenTerminal,
                    retry_at: None,
                    sources,
                },
                Some(reset) => {
                    let long = reset.is_none_or(|at| at.saturating_sub(first_seen_ms) > over)
                        || waited > over;
                    Shape {
                        kind: AttentionKind::RateLimit,
                        urgency: if long {
                            AttentionUrgency::ActionRequired
                        } else {
                            AttentionUrgency::Waiting
                        },
                        human_action: false,
                        summary: AttentionSummaryCode::RateLimitWaiting,
                        suggested: AttentionSuggestedAction::Wait,
                        retry_at: reset.map(rfc3339),
                        sources,
                    }
                }
            }
        }
        _ => {
            let kind = needs_input_kind(
                structured
                    .map(|evidence| evidence.kind)
                    .filter(|kind| *kind != AttentionKind::Unknown)
                    .or(screen.map(|evidence| evidence.kind))
                    .unwrap_or(AttentionKind::Confirmation),
            );
            Shape {
                kind,
                urgency: AttentionUrgency::ActionRequired,
                human_action: true,
                summary: needs_input_summary(kind),
                // The structured action wins: the request can be answered
                // in the conversation.
                suggested: if structured.is_some() {
                    AttentionSuggestedAction::OpenConversation
                } else {
                    AttentionSuggestedAction::OpenTerminal
                },
                retry_at: None,
                sources,
            }
        }
    }
}

fn lifecycle_shape(kind: AttentionKind) -> Shape {
    let (urgency, human_action, summary) = match kind {
        AttentionKind::NoProgress => (
            AttentionUrgency::Advisory,
            false,
            AttentionSummaryCode::PossiblyStalled,
        ),
        AttentionKind::ReturnedToShell => (
            AttentionUrgency::ActionRequired,
            true,
            AttentionSummaryCode::AgentReturnedToShell,
        ),
        _ => (
            AttentionUrgency::ActionRequired,
            true,
            AttentionSummaryCode::AgentExitedUnexpectedly,
        ),
    };
    Shape {
        kind,
        urgency,
        human_action,
        summary,
        suggested: AttentionSuggestedAction::OpenTerminal,
        retry_at: None,
        sources: vec![AttentionSource::Lifecycle],
    }
}

fn resolution_for(category: AttentionCategory) -> AttentionResolution {
    match category {
        AttentionCategory::NeedsInput | AttentionCategory::SignInRequired => {
            AttentionResolution::Answered
        }
        _ => AttentionResolution::Resumed,
    }
}

/// The incident engine and its store. One per gateway owner: the only
/// writer of `~/.latch/attention/`.
pub struct Engine {
    store: Store,
    clock: Arc<dyn Clock>,
    config: EngineConfig,
    source: Option<Arc<dyn ObservationSource>>,
    sessions: HashMap<String, Track>,
    drafts: Vec<Draft>,
    alerts_pending: Vec<String>,
    dirty: bool,
    events: broadcast::Sender<AttentionEvent>,
    alerts: broadcast::Sender<AttentionAlert>,
    load_report: LoadReport,
}

impl Engine {
    /// Opens the store in `dir`, prunes it (the startup pass), and holds
    /// every incident it finds open for a recheck instead of announcing it
    /// again. `config.mode` must record (`shadow` or `on`).
    pub fn open(
        dir: &Path,
        config: EngineConfig,
        clock: Arc<dyn Clock>,
        source: Option<Arc<dyn ObservationSource>>,
    ) -> std::io::Result<Self> {
        let (store, load_report) = Store::open(dir, config.bounds.clone())?;
        let now = clock.now_ms();
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let (alerts, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let mut engine = Self {
            store,
            clock,
            config,
            source,
            sessions: HashMap::new(),
            drafts: Vec::new(),
            alerts_pending: Vec::new(),
            dirty: false,
            events,
            alerts,
            load_report,
        };
        let recheck_until = now + engine.config.timing.restart_recheck.as_millis() as u64;
        for open in &engine.store.state.open {
            let track = engine
                .sessions
                .entry(open.incident.session_ref.clone())
                .or_insert_with(|| Track::new(now));
            track.recheck_until = Some(recheck_until);
            if open.meta.session_ended {
                track.exited = true;
            }
        }
        engine.store.prune(now)?;
        engine.log(format_args!(
            "store opened (epoch {}, {} open, {:?})",
            engine.store.epoch(),
            engine.store.state.open.len(),
            engine.load_report
        ));
        Ok(engine)
    }

    /// What opening the store had to repair.
    pub fn load_report(&self) -> &LoadReport {
        &self.load_report
    }

    /// The configured mode.
    pub fn mode(&self) -> WatchdogMode {
        self.config.mode
    }

    /// The live event channel: every journal event as it is appended.
    pub fn subscribe_events(&self) -> broadcast::Receiver<AttentionEvent> {
        self.events.subscribe()
    }

    /// Alerts for notifiers (mode `on`, unmuted, once per incident).
    pub fn subscribe_alerts(&self) -> broadcast::Receiver<AttentionAlert> {
        self.alerts.subscribe()
    }

    fn now(&self) -> u64 {
        self.clock.now_ms()
    }

    /// The engine's clock, Unix ms.
    pub fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    fn ms(duration: std::time::Duration) -> u64 {
        duration.as_millis() as u64
    }

    fn log(&self, message: std::fmt::Arguments<'_>) {
        if self.config.log {
            let _ = writeln!(std::io::stderr(), "latch attention: {message}");
        }
    }

    // ----- observation input -------------------------------------------

    /// Applies one observation-stream event.
    pub fn apply(&mut self, event: &WatchEvent) {
        if !valid_session(&event.session) {
            return;
        }
        let at = event.at_unix_ms;
        let now = self.now();
        let session = event.session.as_str();
        self.sessions
            .entry(session.to_owned())
            .or_insert_with(|| Track::new(now));
        match &event.change {
            WatchChange::Watching { coverage } => {
                let recheck = now + Self::ms(self.config.timing.restart_recheck);
                let track = self.track(session);
                if track.unwatched {
                    // Watched again: what was frozen is rechecked before
                    // anything is reported about it.
                    track.unwatched = false;
                    track.recheck_until = Some(recheck);
                    track.live_pending_since = Some(now);
                }
                self.set_coverage(session, coverage.coverage, at);
            }
            WatchChange::Coverage { coverage } => self.set_coverage(session, coverage.coverage, at),
            WatchChange::Observed { evidence } => {
                // New evidence is not progress: a prompt that appears
                // supersedes a stall advisory instead of answering it.
                let track = self.track(session);
                track.last_progress_ms = at;
                match track
                    .evidence
                    .iter_mut()
                    .find(|known| known.id() == evidence.id())
                {
                    Some(known) => *known = evidence.clone(),
                    None => track.evidence.push(evidence.clone()),
                }
                self.reconcile(session, at);
            }
            WatchChange::Cleared {
                source,
                key,
                reason,
            } => {
                // Evidence cleared because the runtime stopped watching is
                // not resolution: it stays, frozen, until watched again.
                if *reason != ClearReason::Unwatched {
                    self.progress(session, at);
                    let track = self.track(session);
                    track.evidence.retain(|evidence| {
                        (evidence.source, evidence.key.as_str()) != (*source, key)
                    });
                    self.reconcile(session, at);
                }
            }
            WatchChange::Observation { observation } => {
                self.set_observation(session, *observation, at)
            }
            WatchChange::Phase { phase } => {
                self.progress(session, at);
                let track = self.track(session);
                let was_active = track.turn_active();
                track.phase = Some(*phase);
                track.turn_lost_ms = (was_active
                    && matches!(phase, AgentPhase::Exited | AgentPhase::Unavailable))
                .then_some(at);
                if *phase == AgentPhase::Working {
                    track.work_since_ms.get_or_insert(at);
                } else {
                    track.work_since_ms = None;
                }
            }
            // Content-free progress evidence (screen hash outside the status
            // row, transcript growth, a foreground command): it holds off
            // and answers a stall advisory.
            WatchChange::Progress { .. } => self.progress(session, at),
            WatchChange::Foreground { agent } => self.foreground(session, *agent, at),
            WatchChange::Exited { status, signal } => self.exited(session, *status, *signal, at),
            WatchChange::StopRequested => {
                let track = self.track(session);
                track.stop_requested_ms = Some(at);
                track.pending_exit = None;
            }
            WatchChange::Unwatched { reason } => self.unwatched(session, *reason, at),
        }
        self.flush();
    }

    /// Takes the runtime's snapshot as the truth for every session in it,
    /// after a receiver lag lost events. Sessions the snapshot no longer
    /// holds are gone unless the runtime lists them as running but not
    /// watched.
    pub fn resync(&mut self, views: &[SessionView], running: &[AttentionSessionCoverage]) {
        let now = self.now();
        for view in views {
            self.adopt_view(view, now);
            self.reconcile(&view.session, now);
            self.report_observation(&view.session, now);
        }
        let watched: std::collections::HashSet<&str> =
            views.iter().map(|view| view.session.as_str()).collect();
        let mut tracked: Vec<String> = self.sessions.keys().cloned().collect();
        tracked.sort();
        for session in tracked {
            if watched.contains(session.as_str()) {
                continue;
            }
            if running
                .iter()
                .any(|coverage| coverage.session_ref == session)
            {
                self.unwatched(&session, UnwatchReason::Capacity, now);
            } else if !self.track(&session).exited {
                self.session_gone(&session, now, false);
            }
        }
        self.flush();
    }

    /// Takes the runtime's snapshot at engine start. Incidents found open
    /// are rechecked, never re-announced.
    pub fn start_from(&mut self, views: &[SessionView]) {
        let now = self.now();
        for view in views {
            self.adopt_view(view, now);
            self.reconcile(&view.session, now);
        }
        self.flush();
    }

    fn adopt_view(&mut self, view: &SessionView, now: u64) {
        if !valid_session(&view.session) {
            return;
        }
        let track = self
            .sessions
            .entry(view.session.clone())
            .or_insert_with(|| Track::new(now));
        if track.phase != view.phase {
            track.last_progress_ms = now;
            if view.phase == Some(AgentPhase::Working) {
                track.work_since_ms.get_or_insert(now);
            } else {
                track.work_since_ms = None;
            }
        }
        track.phase = view.phase;
        track.evidence = view.evidence.clone();
        track.unwatched = false;
        if view.agent_from_foreground {
            track.foreground = view.agent;
        }
        let coverage = view.coverage.coverage;
        let observation = view.observation;
        self.set_coverage(&view.session, coverage, now);
        if observation == AttentionObservation::Unknown {
            self.set_observation(&view.session, observation, now);
        }
    }

    /// Advances timers: rechecks, escalation thresholds, exit grace, the
    /// stall advisory, expiry and the hourly pruning pass.
    pub fn tick(&mut self) {
        let now = self.now();
        let timing = self.config.timing.clone();
        let mut sessions: Vec<String> = self.sessions.keys().cloned().collect();
        sessions.sort();
        let mut source_views: Option<(Vec<SessionView>, Vec<AttentionSessionCoverage>)> = None;
        for session in &sessions {
            // Observation came back: report it once the runtime rechecked.
            let track = self.track(session);
            if let Some(since) = track.live_pending_since {
                if now.saturating_sub(since) >= Self::ms(timing.live_recheck) {
                    track.live_pending_since = None;
                    track.observation = AttentionObservation::Live;
                    // Resolve what the recheck no longer shows first, so a
                    // cleared blocker is never reported live again.
                    self.reconcile(session, now);
                    self.set_incident_observation(session, AttentionObservation::Live, now);
                }
            }
            // Recheck of incidents found open.
            let track = self.track(session);
            if track.recheck_until.is_some_and(|until| now >= until) {
                track.recheck_until = None;
                if let Some(source) = self.source.clone() {
                    let (views, running) = source_views
                        .get_or_insert_with(|| (source.sessions(), source.coverage()))
                        .clone();
                    if let Some(view) = views.iter().find(|view| &view.session == session) {
                        self.adopt_view(view, now);
                        self.recheck_lifecycle(session, view, now);
                        self.reconcile(session, now);
                        self.report_observation(session, now);
                    } else if running.iter().any(|row| &row.session_ref == session) {
                        self.unwatched(session, UnwatchReason::Capacity, now);
                    } else {
                        self.session_gone(session, now, false);
                    }
                }
            }
            self.reconcile(session, now);
            self.confirm_exit(session, now);
            self.check_stall(session, now);
        }
        // `agent_stopped` of an ended session ages out as history.
        let expiry = Self::ms(timing.stopped_expiry);
        let expired: Vec<usize> = self
            .store
            .state
            .open
            .iter()
            .enumerate()
            .filter(|(_, open)| {
                open.meta.session_ended && now.saturating_sub(open.meta.first_seen_ms) >= expiry
            })
            .map(|(index, _)| index)
            .collect();
        for index in expired.into_iter().rev() {
            self.resolve_at(index, AttentionResolution::Expired, now);
        }
        // Forget sessions with nothing left to decide.
        self.sessions.retain(|session, track| {
            !(track.exited && track.pending_exit.is_none())
                || self
                    .store
                    .state
                    .open
                    .iter()
                    .any(|open| &open.incident.session_ref == session)
        });
        self.flush();
        if self.store.prune_due_on_time(now) {
            self.prune_now();
        }
    }

    /// After a recheck, open incidents show the session's observation as
    /// it is now (an incident stored as `unknown` comes back `live`).
    fn report_observation(&mut self, session: &str, now: u64) {
        let Some(track) = self.sessions.get(session) else {
            return;
        };
        if track.frozen() || track.recheck_until.is_some() {
            return;
        }
        let observation = track.observation;
        self.set_incident_observation(session, observation, now);
    }

    fn recheck_lifecycle(&mut self, session: &str, view: &SessionView, now: u64) {
        let phase = view.phase;
        let agent_back = view.agent_from_foreground && view.agent.is_some();
        let indices: Vec<usize> = self
            .open_indices(session)
            .into_iter()
            .filter(|index| {
                let incident = &self.store.state.open[*index].incident;
                match incident.kind {
                    AttentionKind::NoProgress => phase != Some(AgentPhase::Working),
                    AttentionKind::ReturnedToShell => agent_back,
                    _ => false,
                }
            })
            .collect();
        for index in indices.into_iter().rev() {
            self.resolve_at(index, AttentionResolution::Resumed, now);
        }
    }

    // ----- engine internals ---------------------------------------------

    fn track(&mut self, session: &str) -> &mut Track {
        let now = self.clock.now_ms();
        self.sessions
            .entry(session.to_owned())
            .or_insert_with(|| Track::new(now))
    }

    fn open_indices(&self, session: &str) -> Vec<usize> {
        self.store
            .state
            .open
            .iter()
            .enumerate()
            .filter(|(_, open)| open.incident.session_ref == session)
            .map(|(index, _)| index)
            .collect()
    }

    fn open_index(&self, session: &str, category: AttentionCategory) -> Option<usize> {
        self.store.state.open.iter().position(|open| {
            open.incident.session_ref == session && open.incident.category == category
        })
    }

    fn open_kind(&self, session: &str, kind: AttentionKind) -> Option<usize> {
        self.store
            .state
            .open
            .iter()
            .position(|open| open.incident.session_ref == session && open.incident.kind == kind)
    }

    fn muted(&self, session: &str, category: AttentionCategory) -> bool {
        let preferences = &self.store.state.preferences;
        preferences.muted_categories.contains(&category)
            || preferences
                .muted_sessions
                .iter()
                .any(|muted| muted == session)
    }

    fn occurrence_key(session: &str, identity: &str) -> String {
        format!("{session}.{identity}")
    }

    fn incident_id(&self, session: &str, identity: &str) -> String {
        let mut occurrence = self
            .store
            .state
            .occurrences
            .get(&Self::occurrence_key(session, identity))
            .copied()
            .unwrap_or_default();
        loop {
            let id = format!("inc_{}", digest(&[identity, &occurrence.to_string()]));
            let taken = self
                .store
                .state
                .open
                .iter()
                .any(|open| open.incident.incident_id == id)
                || self
                    .store
                    .state
                    .history
                    .iter()
                    .any(|incident| incident.incident_id == id);
            if !taken {
                return id;
            }
            occurrence += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open_incident(
        &mut self,
        session: &str,
        category: AttentionCategory,
        blocker_key: &str,
        structured_keys: Vec<String>,
        shape: Shape,
        first_seen_ms: u64,
        at_ms: u64,
    ) {
        if self.store.state.open.len() >= self.config.bounds.max_open {
            self.store.state.refused_open += 1;
            self.dirty = true;
            self.log(format_args!(
                "open limit {} reached; {session} {} not opened",
                self.config.bounds.max_open,
                code(&category)
            ));
            return;
        }
        let identity = digest(&[session, &code(&category), blocker_key]);
        let incident_id = self.incident_id(session, &identity);
        let (coverage, observation) = {
            let track = self.track(session);
            (track.coverage, track.observation)
        };
        let incident = AttentionIncident {
            incident_id,
            session_ref: session.to_owned(),
            category,
            kind: shape.kind,
            urgency: shape.urgency,
            human_action: shape.human_action,
            status: AttentionStatus::Open,
            observation,
            revision: 1,
            opened_at: rfc3339(at_ms),
            updated_at: rfc3339(at_ms),
            resolved_at: None,
            resolution: None,
            retry_at: shape.retry_at,
            sources: shape.sources,
            summary_code: shape.summary,
            suggested_action: shape.suggested,
            acknowledgements: Vec::new(),
            muted: self.muted(session, category),
            coverage,
            synthetic: None,
        };
        self.log(format_args!(
            "opened {} {session} {}/{} {}",
            incident.incident_id,
            code(&incident.category),
            code(&incident.kind),
            code(&incident.urgency)
        ));
        let meta = IncidentMeta {
            identity,
            structured: structured_keys,
            first_seen_ms,
            alerted: false,
            session_ended: false,
        };
        self.store.state.open.push(OpenIncident {
            incident: incident.clone(),
            meta,
        });
        self.note_alert(self.store.state.open.len() - 1);
        self.drafts.push(Draft {
            event_type: AttentionEventType::Opened,
            incident: self
                .store
                .state
                .open
                .last()
                .expect("pushed")
                .incident
                .clone(),
            occurred_ms: at_ms,
        });
        self.dirty = true;
    }

    /// Marks the first alertable moment.
    fn note_alert(&mut self, index: usize) {
        let notifies = self.config.mode.notifies();
        let open = &mut self.store.state.open[index];
        if open.meta.alerted || !alertable(open.incident.urgency) {
            return;
        }
        open.meta.alerted = true;
        if notifies && !open.incident.muted {
            self.alerts_pending.push(open.incident.incident_id.clone());
        }
    }

    /// Applies `change` to an open incident; emits `updated` when anything
    /// a reader sees changed.
    fn update_at(&mut self, index: usize, at_ms: u64, change: impl FnOnce(&mut AttentionIncident)) {
        let before = self.store.state.open[index].incident.clone();
        let incident = &mut self.store.state.open[index].incident;
        change(incident);
        if *incident == before {
            return;
        }
        incident.revision = before.revision + 1;
        incident.updated_at = rfc3339(at_ms);
        let snapshot = incident.clone();
        self.log(format_args!(
            "updated {} rev {} {}",
            snapshot.incident_id,
            snapshot.revision,
            code(&snapshot.urgency)
        ));
        self.note_alert(index);
        self.drafts.push(Draft {
            event_type: AttentionEventType::Updated,
            incident: snapshot,
            occurred_ms: at_ms,
        });
        self.dirty = true;
    }

    fn apply_shape(&mut self, index: usize, shape: Shape, at_ms: u64) {
        self.update_at(index, at_ms, |incident| {
            incident.kind = shape.kind;
            incident.urgency = shape.urgency;
            incident.human_action = shape.human_action;
            incident.summary_code = shape.summary;
            incident.suggested_action = shape.suggested;
            incident.retry_at = shape.retry_at;
            incident.sources = shape.sources;
        });
    }

    fn resolve_at(&mut self, index: usize, resolution: AttentionResolution, at_ms: u64) {
        let OpenIncident { mut incident, meta } = self.store.state.open.remove(index);
        incident.status = AttentionStatus::Resolved;
        incident.resolution = Some(resolution);
        incident.resolved_at = Some(rfc3339(at_ms));
        incident.updated_at = rfc3339(at_ms);
        incident.revision += 1;
        let key = Self::occurrence_key(&incident.session_ref, &meta.identity);
        *self.store.state.occurrences.entry(key).or_default() += 1;
        self.log(format_args!(
            "resolved {} {}",
            incident.incident_id,
            code(&resolution)
        ));
        self.drafts.push(Draft {
            event_type: AttentionEventType::Resolved,
            incident: incident.clone(),
            occurred_ms: at_ms,
        });
        self.store.state.history.insert(0, incident);
        self.dirty = true;
    }

    fn progress(&mut self, session: &str, at_ms: u64) {
        self.track(session).last_progress_ms = at_ms;
        if let Some(index) = self.open_kind(session, AttentionKind::NoProgress) {
            self.resolve_at(index, AttentionResolution::Resumed, at_ms);
        }
    }

    fn set_coverage(&mut self, session: &str, coverage: AttentionCoverage, at_ms: u64) {
        self.track(session).coverage = coverage;
        for index in self.open_indices(session) {
            self.update_at(index, at_ms, |incident| incident.coverage = coverage);
        }
    }

    fn set_incident_observation(
        &mut self,
        session: &str,
        observation: AttentionObservation,
        at_ms: u64,
    ) {
        for index in self.open_indices(session) {
            if self.store.state.open[index].meta.session_ended {
                continue;
            }
            self.update_at(index, at_ms, |incident| incident.observation = observation);
        }
    }

    fn set_observation(&mut self, session: &str, observation: AttentionObservation, at_ms: u64) {
        let now = self.now();
        let track = self.track(session);
        match observation {
            AttentionObservation::Unknown => {
                track.live_pending_since = None;
                track.observation = AttentionObservation::Unknown;
                self.set_incident_observation(session, AttentionObservation::Unknown, at_ms);
            }
            AttentionObservation::Live => {
                if track.observation == AttentionObservation::Unknown
                    && track.live_pending_since.is_none()
                {
                    track.live_pending_since = Some(now);
                }
            }
        }
    }

    /// Brings the evidence categories of `session` in line with its
    /// evidence.
    fn reconcile(&mut self, session: &str, at_ms: u64) {
        let now = self.now();
        let Some(track) = self.sessions.get(session) else {
            return;
        };
        if track.frozen() {
            return;
        }
        let exited = track.exited;
        let rechecking = track.recheck_until.is_some();
        let evidence = track.evidence.clone();
        for category in EVIDENCE_CATEGORIES {
            let group: Vec<&Evidence> = evidence
                .iter()
                .filter(|evidence| evidence.category == category)
                .collect();
            let index = self.open_index(session, category);
            match (group.is_empty(), index) {
                (true, None) => {}
                (true, Some(index)) => {
                    if !rechecking {
                        self.resolve_at(index, resolution_for(category), at_ms);
                    }
                }
                (false, None) => {
                    if !exited {
                        self.open_from_evidence(session, category, &group, at_ms, now);
                    }
                }
                (false, Some(index)) => {
                    self.merge_evidence(session, category, index, &group, at_ms, now);
                }
            }
        }
        // An actionable incident supersedes a stall advisory.
        let actionable = self.store.state.open.iter().any(|open| {
            open.incident.session_ref == session
                && open.incident.category != AttentionCategory::PossiblyStalled
        });
        if actionable {
            if let Some(index) = self.open_kind(session, AttentionKind::NoProgress) {
                self.resolve_at(index, AttentionResolution::Superseded, at_ms);
            }
        }
    }

    fn structured_digests(group: &[&Evidence]) -> Vec<String> {
        group
            .iter()
            .filter(|evidence| evidence.source == AttentionSource::Structured)
            .map(|evidence| digest(&["structured", &evidence.key]))
            .collect()
    }

    fn open_from_evidence(
        &mut self,
        session: &str,
        category: AttentionCategory,
        group: &[&Evidence],
        at_ms: u64,
        now: u64,
    ) {
        let blocker = group
            .iter()
            .find(|evidence| evidence.source == AttentionSource::Structured)
            .or(group.first())
            .map(|evidence| evidence.key.clone())
            .unwrap_or_default();
        let first_seen = at_ms.min(now);
        let shape = evidence_shape(category, group, first_seen, now, &self.config);
        self.open_incident(
            session,
            category,
            &blocker,
            Self::structured_digests(group),
            shape,
            first_seen,
            at_ms,
        );
    }

    fn merge_evidence(
        &mut self,
        session: &str,
        category: AttentionCategory,
        index: usize,
        group: &[&Evidence],
        at_ms: u64,
        now: u64,
    ) {
        let current = Self::structured_digests(group);
        let meta = &self.store.state.open[index].meta;
        // A request the incident never held, after every request it held is
        // gone: the earlier one was answered and this is a new blocker,
        // even if the screen still shows a prompt of the same kind.
        let new_request = current.iter().any(|key| !meta.structured.contains(key))
            && !meta.structured.is_empty()
            && !meta.structured.iter().any(|key| current.contains(key));
        if new_request {
            self.resolve_at(index, AttentionResolution::Answered, at_ms);
            self.open_from_evidence(session, category, group, at_ms, now);
            return;
        }
        let open = &mut self.store.state.open[index];
        for key in current {
            if !open.meta.structured.contains(&key) {
                open.meta.structured.push(key);
                self.dirty = true;
            }
        }
        let first_seen = open.meta.first_seen_ms;
        let shape = evidence_shape(category, group, first_seen, now, &self.config);
        self.apply_shape(index, shape, at_ms);
    }

    fn foreground(&mut self, session: &str, agent: Option<Agent>, at_ms: u64) {
        self.progress(session, at_ms);
        let track = self.track(session);
        let previous = std::mem::replace(&mut track.foreground, agent);
        let left_during_work = previous.is_some() && agent.is_none() && track.turn_active();
        let exited = track.exited;
        if agent.is_some() {
            if let Some(index) = self.open_kind(session, AttentionKind::ReturnedToShell) {
                self.resolve_at(index, AttentionResolution::Resumed, at_ms);
            }
        } else if left_during_work
            && !exited
            && self
                .open_kind(session, AttentionKind::ReturnedToShell)
                .is_none()
        {
            let now = self.now();
            self.open_incident(
                session,
                AttentionCategory::AgentStopped,
                "foreground",
                Vec::new(),
                lifecycle_shape(AttentionKind::ReturnedToShell),
                at_ms.min(now),
                at_ms,
            );
        }
    }

    fn exited(&mut self, session: &str, status: Option<i32>, signal: Option<i32>, at_ms: u64) {
        let window = Self::ms(self.config.timing.stop_request_window);
        let track = self.track(session);
        track.exited = true;
        let kind = if signal.is_some() {
            Some(AttentionKind::Crashed)
        } else if status.is_some_and(|status| status != 0) {
            Some(AttentionKind::ExitedError)
        } else {
            None
        };
        let requested = track
            .stop_requested_ms
            .is_some_and(|requested| at_ms.saturating_sub(requested) <= window);
        let working = track.working_at(at_ms);
        track.pending_exit = kind
            .filter(|_| working && !requested)
            .map(|kind| PendingExit { at_ms, kind });
        self.session_gone(session, at_ms, true);
    }

    /// Resolves what a session's end resolves. `agent_stopped` stays open
    /// (it is the terminal state) and ages out after `stopped_expiry`; with
    /// `keep_stopped` false it resolves too.
    fn session_gone(&mut self, session: &str, at_ms: u64, keep_stopped: bool) {
        self.track(session).exited = true;
        let indices = self.open_indices(session);
        for index in indices.into_iter().rev() {
            let open = &mut self.store.state.open[index];
            let terminal = matches!(
                open.incident.kind,
                AttentionKind::Crashed | AttentionKind::ExitedError
            );
            if terminal && keep_stopped {
                if !open.meta.session_ended {
                    open.meta.session_ended = true;
                    self.dirty = true;
                }
                continue;
            }
            self.resolve_at(index, AttentionResolution::SessionExited, at_ms);
        }
    }

    fn unwatched(&mut self, session: &str, reason: UnwatchReason, at_ms: u64) {
        match reason {
            // The exit itself was reported first.
            UnwatchReason::Exited => {}
            UnwatchReason::Removed => {
                self.track(session).pending_exit = None;
                self.session_gone(session, at_ms, false);
            }
            UnwatchReason::Capacity => {
                let track = self.track(session);
                track.unwatched = true;
                track.live_pending_since = None;
                track.observation = AttentionObservation::Unknown;
                self.set_coverage(session, AttentionCoverage::Unavailable, at_ms);
                self.set_incident_observation(session, AttentionObservation::Unknown, at_ms);
            }
            // The owner is stopping: incidents stay as they are and are
            // rechecked by the next owner.
            UnwatchReason::Stopped => {}
        }
    }

    fn confirm_exit(&mut self, session: &str, now: u64) {
        let grace = Self::ms(self.config.timing.exit_grace);
        let Some(track) = self.sessions.get_mut(session) else {
            return;
        };
        let Some(pending) = track.pending_exit else {
            return;
        };
        if now.saturating_sub(pending.at_ms) < grace {
            return;
        }
        track.pending_exit = None;
        self.open_incident(
            session,
            AttentionCategory::AgentStopped,
            "exit",
            Vec::new(),
            lifecycle_shape(pending.kind),
            pending.at_ms,
            pending.at_ms,
        );
        if let Some(index) = self.open_kind(session, pending.kind) {
            if !self.store.state.open[index].meta.session_ended {
                self.store.state.open[index].meta.session_ended = true;
                self.dirty = true;
            }
        }
    }

    fn check_stall(&mut self, session: &str, now: u64) {
        let stall = self.store.state.preferences.stall.clone();
        if !stall.enabled {
            return;
        }
        let Some(track) = self.sessions.get(session) else {
            return;
        };
        if track.phase != Some(AgentPhase::Working)
            || track.frozen()
            || track.recheck_until.is_some()
            || track.exited
            || track.unwatched
            || !track.evidence.is_empty()
        {
            return;
        }
        let Some(work_since) = track.work_since_ms else {
            return;
        };
        let since = work_since.max(track.last_progress_ms);
        if now.saturating_sub(since) < stall.after_seconds.saturating_mul(1000) {
            return;
        }
        if !self.open_indices(session).is_empty() {
            return;
        }
        self.open_incident(
            session,
            AttentionCategory::PossiblyStalled,
            "stall",
            Vec::new(),
            lifecycle_shape(AttentionKind::NoProgress),
            now,
            now,
        );
    }

    /// Commits accumulated changes: state, journal, then the live channels.
    fn flush(&mut self) {
        let now = self.now();
        let drafts = std::mem::take(&mut self.drafts);
        let alerts = std::mem::take(&mut self.alerts_pending);
        if drafts.is_empty() {
            if self.dirty {
                self.dirty = false;
                if let Err(error) = self.store.save() {
                    self.log(format_args!("cannot save: {error}"));
                }
            }
            return;
        }
        self.dirty = false;
        match self.store.commit(drafts, now) {
            Ok(events) => {
                for event in &events {
                    if alerts.contains(&event.incident_id)
                        && matches!(
                            event.event_type,
                            AttentionEventType::Opened | AttentionEventType::Updated
                        )
                        && alertable(event.urgency)
                    {
                        let _ = self.alerts.send(AttentionAlert {
                            incident_id: event.incident_id.clone(),
                            session_ref: event.session_ref.clone(),
                            category: event.category,
                            urgency: event.urgency,
                            revision: event.revision,
                            cursor: event.cursor.clone(),
                        });
                    }
                    let _ = self.events.send(event.clone());
                }
            }
            Err(error) => self.log(format_args!("cannot commit: {error}")),
        }
        if self.store.prune_due_on_appends() {
            self.prune_now();
        }
    }

    fn prune_now(&mut self) {
        let now = self.now();
        match self.store.prune(now) {
            Ok(report) if report != PruneReport::default() => self.log(format_args!(
                "pruned {} resolved incidents and {} events",
                report.history_removed, report.journal_removed
            )),
            Ok(_) => {}
            Err(error) => self.log(format_args!("cannot prune: {error}")),
        }
    }

    /// Runs a pruning pass now and reports what it removed.
    pub fn prune(&mut self) -> Result<PruneReport, EngineError> {
        let now = self.now();
        Ok(self.store.prune(now)?)
    }

    // ----- reads --------------------------------------------------------

    fn coverage_and_capacity(&self) -> (Vec<AttentionSessionCoverage>, AttentionCapacity) {
        match &self.source {
            Some(source) => (source.coverage(), source.capacity()),
            None => (
                Vec::new(),
                AttentionCapacity {
                    watched: 0,
                    limit: crate::watchdog::DEFAULT_CAPACITY as u64,
                    dropped: 0,
                },
            ),
        }
    }

    /// Open incidents (or, with `status: resolved`, history) matching
    /// `filter`, with coverage and capacity.
    pub fn list(&self, filter: &ListFilter) -> AttentionList {
        let matches = |incident: &&AttentionIncident| {
            (filter.categories.is_empty() || filter.categories.contains(&incident.category))
                && (filter.urgencies.is_empty() || filter.urgencies.contains(&incident.urgency))
                && (filter.sessions.is_empty() || filter.sessions.contains(&incident.session_ref))
        };
        let incidents: Vec<AttentionIncident> = match filter.status {
            Some(AttentionStatus::Resolved) => self
                .store
                .state
                .history
                .iter()
                .filter(matches)
                .cloned()
                .collect(),
            _ => self
                .store
                .state
                .open
                .iter()
                .map(|open| &open.incident)
                .filter(matches)
                .cloned()
                .collect(),
        };
        let (coverage, capacity) = self.coverage_and_capacity();
        AttentionList {
            schema: ATTENTION_LIST_SCHEMA.to_owned(),
            protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
            incidents,
            as_of: self.store.as_of(),
            coverage,
            capacity,
            // An engine with a coverage source runs inside the watchdog
            // owner; one without is a reader that took the gateway lock
            // because no owner was running.
            health: Some(AttentionHealth {
                owner_running: self.source.is_some(),
                refused_open: self.store.state.refused_open,
                open_limit: self.config.bounds.max_open as u64,
            }),
        }
    }

    /// One incident, open or in history.
    pub fn get(&self, incident_id: &str) -> Option<AttentionIncident> {
        self.store
            .state
            .open
            .iter()
            .map(|open| &open.incident)
            .chain(self.store.state.history.iter())
            .find(|incident| incident.incident_id == incident_id)
            .cloned()
    }

    /// Resolved incidents, newest resolution first. `page` is the
    /// `nextPage` token of the previous answer.
    pub fn history(
        &self,
        page: Option<&str>,
        limit: usize,
    ) -> Result<AttentionHistory, EngineError> {
        let offset = match page {
            None => 0,
            Some(token) => token
                .strip_prefix("h")
                .and_then(|offset| offset.parse::<usize>().ok())
                .ok_or(EngineError::Invalid("page"))?,
        };
        let limit = limit.clamp(1, 500);
        let history = &self.store.state.history;
        let incidents: Vec<_> = history.iter().skip(offset).take(limit).cloned().collect();
        let next = offset + incidents.len();
        Ok(AttentionHistory {
            schema: ATTENTION_HISTORY_SCHEMA.to_owned(),
            protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
            incidents,
            as_of: self.store.as_of(),
            next_page: (next < history.len()).then(|| format!("h{next}")),
        })
    }

    /// The snapshot a reader replaces its state with after a gap.
    pub fn snapshot(&self, reason: AttentionGapReason) -> AttentionGapSnapshot {
        AttentionGapSnapshot {
            schema: ATTENTION_SNAPSHOT_SCHEMA.to_owned(),
            protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
            gap: true,
            gap_reason: reason,
            snapshot: self.list(&ListFilter::default()),
        }
    }

    /// Journal events after `cursor` (at most `limit`), or a snapshot of
    /// every open incident when the cursor is from another epoch or older
    /// than retention. `None` starts from the oldest retained event, which
    /// is a gap when anything was ever removed.
    pub fn events_after(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AttentionEventsResponse, EngineError> {
        let seq = match cursor {
            None => 0,
            Some(cursor) => {
                let (epoch, seq) = parse_cursor(cursor).ok_or(EngineError::InvalidCursor)?;
                if epoch != self.store.epoch() {
                    return Ok(AttentionEventsResponse::GapSnapshot(
                        self.snapshot(AttentionGapReason::EpochChanged),
                    ));
                }
                seq
            }
        };
        if seq < self.store.state.removed_through || seq > self.store.last_seq() {
            return Ok(AttentionEventsResponse::GapSnapshot(
                self.snapshot(AttentionGapReason::CursorExpired),
            ));
        }
        let events = self.store.events_after(seq, limit.max(1));
        let cursor = events.last().map_or_else(
            || format!("{}:{seq}", self.store.epoch()),
            |event| event.cursor.clone(),
        );
        Ok(AttentionEventsResponse::EventsPage(AttentionEventsPage {
            schema: ATTENTION_SNAPSHOT_SCHEMA.to_owned(),
            protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
            gap: false,
            events,
            cursor,
        }))
    }

    /// Bounds and use.
    pub fn stats(&self) -> StoreStats {
        StoreStats {
            mode: self.config.mode,
            epoch: self.store.epoch().to_owned(),
            open: self.store.state.open.len(),
            open_limit: self.config.bounds.max_open,
            refused_open: self.store.state.refused_open,
            history: self.store.state.history.len(),
            history_limit: self.config.bounds.max_history,
            journal: self.store.journal_len(),
            journal_limit: self.config.bounds.max_journal,
            as_of: self.store.as_of(),
            removed_through: self.store.state.removed_through,
            last_prune_ms: self.store.state.last_prune_ms,
        }
    }

    /// The owner's preferences.
    pub fn preferences(&self) -> AttentionPreferences {
        let mut preferences = self.store.state.preferences.clone();
        preferences.completion_alerts_enabled.get_or_insert(true);
        preferences
    }

    /// Commits the setting before reporting success to a paired device.
    pub(crate) fn set_completion_alerts(
        &mut self,
        enabled: bool,
    ) -> Result<AttentionPreferences, EngineError> {
        let previous = self.store.state.preferences.completion_alerts_enabled;
        self.store.state.preferences.completion_alerts_enabled = Some(enabled);
        if let Err(error) = self.store.save() {
            self.store.state.preferences.completion_alerts_enabled = previous;
            return Err(error.into());
        }
        Ok(self.preferences())
    }

    // ----- writes for W7 / W12 ------------------------------------------

    /// Records who is looking. Never changes status, never approves.
    pub fn acknowledge(
        &mut self,
        incident_id: &str,
        actor_kind: AttentionActorKind,
        actor_ref: &str,
        note: Option<AttentionNoteCode>,
    ) -> Result<AttentionIncident, EngineError> {
        if !valid_actor(actor_ref) {
            return Err(EngineError::Invalid("actorRef"));
        }
        let index = self
            .store
            .state
            .open
            .iter()
            .position(|open| open.incident.incident_id == incident_id)
            .ok_or_else(|| EngineError::NotOpen(incident_id.to_owned()))?;
        let now = self.now();
        let limit = self.config.bounds.max_acknowledgements;
        let incident = &mut self.store.state.open[index].incident;
        incident
            .acknowledgements
            .retain(|ack| !(ack.actor_kind == actor_kind && ack.actor_ref == actor_ref));
        incident.acknowledgements.push(AttentionAcknowledgement {
            actor_kind,
            actor_ref: actor_ref.to_owned(),
            at: rfc3339(now),
            note,
        });
        let excess = incident.acknowledgements.len().saturating_sub(limit);
        incident.acknowledgements.drain(..excess);
        incident.revision += 1;
        incident.updated_at = rfc3339(now);
        let snapshot = incident.clone();
        self.drafts.push(Draft {
            event_type: AttentionEventType::Acknowledged,
            incident: snapshot.clone(),
            occurred_ms: now,
        });
        self.dirty = true;
        self.flush();
        Ok(snapshot)
    }

    /// Replaces the preferences. Muting changes the `muted` flag of open
    /// incidents (an `updated` revision) and never resolves them.
    pub fn set_preferences(
        &mut self,
        mut preferences: AttentionPreferences,
    ) -> Result<AttentionPreferences, EngineError> {
        if preferences.schema != ATTENTION_PREFERENCES_SCHEMA
            || preferences.protocol_version != u64::from(ATTENTION_SCHEMA_VERSION)
        {
            return Err(EngineError::Invalid("preferences schema"));
        }
        if preferences.stall.after_seconds < 60 {
            return Err(EngineError::Invalid("stall.afterSeconds"));
        }
        if preferences
            .muted_categories
            .contains(&AttentionCategory::Unknown)
        {
            return Err(EngineError::Invalid("mutedCategories"));
        }
        if !preferences
            .muted_sessions
            .iter()
            .chain(
                preferences
                    .explicit_watches
                    .iter()
                    .map(|watch| &watch.session_ref),
            )
            .all(|session| valid_session(session))
        {
            return Err(EngineError::Invalid("sessionRef"));
        }
        if preferences.completion_alerts_enabled.is_none() {
            // Older clients replace the document without this field.
            preferences.completion_alerts_enabled = self.preferences().completion_alerts_enabled;
        }
        self.store.state.preferences = preferences.clone();
        self.dirty = true;
        let now = self.now();
        for index in 0..self.store.state.open.len() {
            let (session, category) = {
                let incident = &self.store.state.open[index].incident;
                (incident.session_ref.clone(), incident.category)
            };
            let muted = self.muted(&session, category);
            self.update_at(index, now, |incident| incident.muted = muted);
        }
        self.flush();
        Ok(preferences)
    }

    /// Removes resolved incidents and their events; open incidents stay.
    pub fn clear_history(&mut self) -> Result<(), EngineError> {
        self.flush();
        self.store.clear_history()?;
        self.log(format_args!("history cleared"));
        Ok(())
    }

    /// Removes every incident, outbox and destination cursor and starts a
    /// new store epoch, so every reader resyncs from a snapshot. A blocker
    /// still present may open again as a new incident.
    pub fn clear_all(&mut self) -> Result<(), EngineError> {
        self.flush();
        let removed = self.store.clear_all()?;
        for open in removed {
            let key = Self::occurrence_key(&open.incident.session_ref, &open.meta.identity);
            *self.store.state.occurrences.entry(key).or_default() += 1;
        }
        self.store.save()?;
        self.log(format_args!("store cleared; epoch {}", self.store.epoch()));
        Ok(())
    }

    /// Destination records.
    pub fn destinations(&self) -> Vec<AttentionDestination> {
        self.store.state.destinations.clone()
    }

    /// Adds or replaces a destination record. Reserved grants must be off.
    pub fn put_destination(
        &mut self,
        destination: AttentionDestination,
    ) -> Result<(), EngineError> {
        if !valid_destination_id(&destination.destination_id) {
            return Err(EngineError::Invalid("destinationId"));
        }
        if destination.grants.inspect_terminal || destination.grants.control_session {
            return Err(EngineError::Invalid("grants"));
        }
        use super::contract::AttentionDestinationState::Revoked;
        let destinations = &mut self.store.state.destinations;
        let position = destinations
            .iter()
            .position(|known| known.destination_id == destination.destination_id);
        // Revoked records are history and do not hold a slot. A record that
        // is not revoked takes one unless it already has one.
        let holds_slot = position.is_some_and(|index| destinations[index].state != Revoked);
        if destination.state != Revoked && !holds_slot {
            let active = destinations
                .iter()
                .filter(|known| known.state != Revoked)
                .count();
            if active >= MAX_DESTINATIONS {
                return Err(EngineError::TooManyDestinations);
            }
        }
        let newly_revoked = destination.state == Revoked
            && !position.is_some_and(|i| destinations[i].state == Revoked);
        match position {
            Some(index) if newly_revoked => {
                // Kept in revocation order, so the oldest revoked is first.
                destinations.remove(index);
                destinations.push(destination.clone());
            }
            Some(index) => destinations[index] = destination.clone(),
            None => destinations.push(destination.clone()),
        }
        // Bound the history: drop the revoked records revoked longest ago.
        let mut excess = destinations
            .iter()
            .filter(|known| known.state == Revoked)
            .count()
            .saturating_sub(MAX_REVOKED_DESTINATIONS);
        let mut dropped = Vec::new();
        if excess > 0 {
            destinations.retain(|known| {
                if excess > 0 && known.state == Revoked {
                    excess -= 1;
                    dropped.push(known.destination_id.clone());
                    false
                } else {
                    true
                }
            });
        }
        for id in dropped {
            self.store.remove_outbox(&id)?;
        }
        if destination.state == super::contract::AttentionDestinationState::Revoked {
            self.store.remove_outbox(&destination.destination_id)?;
        }
        self.store.save()?;
        Ok(())
    }

    /// Deletes a destination and its outbox.
    pub fn remove_destination(&mut self, destination_id: &str) -> Result<(), EngineError> {
        let before = self.store.state.destinations.len();
        self.store
            .state
            .destinations
            .retain(|destination| destination.destination_id != destination_id);
        if before == self.store.state.destinations.len() {
            return Err(EngineError::NoDestination(destination_id.to_owned()));
        }
        self.store.remove_outbox(destination_id)?;
        self.store.save()?;
        Ok(())
    }

    /// The cursor a destination has been sent through, in this epoch.
    /// `None` after `clear_all` or before the first delivery.
    pub fn outbox_cursor(&self, destination_id: &str) -> Option<AttentionCursor> {
        self.store.outbox_cursor(destination_id)
    }

    /// Records that a destination has been sent everything through
    /// `cursor`. Events after it are kept past the age bound (not past the
    /// count bound) until it advances.
    pub fn set_outbox_cursor(
        &mut self,
        destination_id: &str,
        cursor: &str,
    ) -> Result<(), EngineError> {
        if !self
            .store
            .state
            .destinations
            .iter()
            .any(|destination| destination.destination_id == destination_id)
        {
            return Err(EngineError::NoDestination(destination_id.to_owned()));
        }
        let (epoch, seq) = parse_cursor(cursor).ok_or(EngineError::InvalidCursor)?;
        if epoch != self.store.epoch() || seq > self.store.last_seq() {
            return Err(EngineError::InvalidCursor);
        }
        self.store.set_outbox(destination_id, seq)?;
        Ok(())
    }

    /// The store directory.
    pub fn dir(&self) -> &Path {
        self.store.dir()
    }
}
