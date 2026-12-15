//! One watched session: a bounded worker that reads the session passively
//! and reports what changed.
//!
//! The worker wakes on latchd events (`OutputQuiet`, `AltScreen`,
//! `ChildExited`), on a Hub change, and on a timer: 2 s while a prompt is
//! confirmed or waiting for its confirming read, 10 s while neither the
//! screen nor `bytes_from_child` changes. An evaluation reads `Stat`, and
//! reads the screen only when it can have changed. Screen text lives for one
//! evaluation; only its hash survives.
//!
//! Besides blockers, the worker reports progress ([`WatchChange::Progress`]):
//! the screen changed outside the agent's own status row (compared by a hash
//! that leaves those rows out), the Hub's transcript grew (a count), or a job
//! the agent started has held the terminal's foreground for two reads (a
//! process group, never its name). Progress is sent at most once per
//! [`PROGRESS_INTERVAL`].
//!
//! When an agent identified in a shell session's foreground leaves it and the
//! shell's own process takes the terminal back, the worker waits for output
//! to settle and reads the screen once with the agent's exit rule
//! ([`rules::exit_error`]). An error the agent ended on is reported as one
//! observation of its class only; it clears when an agent is started again
//! in that session or the session ends.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use latchd::protocol::{Event, Exit, Stat, State};
use sha2::Digest;

use super::clock;
use super::confirm::{Candidate, Confirmer, Step};
use super::kernel::{Events, KernelFailure, PassiveKernel};
use super::observation::{
    ClearReason, Evidence, ProgressSignal, RuleRef, SessionCoverage, UnwatchReason, WatchChange,
};
use super::rules::{self, Agent, ExitClass, Screen};
use super::runtime::{Shared, WatchSetting};
use super::structured::{PendingRequest, StructuredView, TurnErrorClass};
use crate::attention::contract::{
    AttentionCategory, AttentionCoverage, AttentionCoverageReason, AttentionKind,
    AttentionObservation, AttentionSource,
};
use crate::session::foreground::{foreground_agent, SystemProcesses};
use crate::session::paths::SessionPaths;

/// Timer while a prompt is confirmed or a read waits for confirmation.
pub const ACTIVE_INTERVAL: Duration = Duration::from_secs(2);
/// Timer while nothing on the session changes.
pub const IDLE_INTERVAL: Duration = Duration::from_secs(10);
/// Least time between two screen reads, except a confirming read.
pub const MIN_SNAPSHOT_GAP: Duration = Duration::from_secs(2);
/// Least time between two progress reports of one session. Shorter than the
/// shortest stall threshold the preferences accept (60 s).
pub const PROGRESS_INTERVAL: Duration = Duration::from_secs(30);
/// Blocker key of structured evidence for a turn that ended in an error.
pub(crate) const TURN_ERROR_KEY: &str = "turn_error";
/// How long output must stay unchanged after an agent left the foreground
/// before the screen it left behind is read.
const EXIT_SETTLE: Duration = super::confirm::CONFIRM_AFTER;
/// How long after the agent left its exit screen may still be read.
const EXIT_WINDOW: Duration = Duration::from_secs(10);
/// Longest single wait, so a stop request and a Hub change are noticed.
const MAX_WAIT: Duration = Duration::from_secs(1);
/// Wait before re-subscribing after the event stream broke.
const RESUBSCRIBE_AFTER: Duration = Duration::from_secs(2);

/// How a worker is asked to stop, and why.
#[derive(Default)]
pub(crate) struct StopSignal {
    requested: AtomicBool,
    reason: std::sync::Mutex<Option<UnwatchReason>>,
}

impl StopSignal {
    pub(crate) fn request(&self, reason: UnwatchReason) {
        *self.reason.lock().expect("stop poisoned") = Some(reason);
        self.requested.store(true, Ordering::Release);
    }

    fn requested(&self) -> Option<UnwatchReason> {
        self.requested.load(Ordering::Acquire).then(|| {
            self.reason
                .lock()
                .expect("stop poisoned")
                .unwrap_or(UnwatchReason::Stopped)
        })
    }
}

/// What a worker needs to know about its session.
pub(crate) struct Target {
    pub session: String,
    pub paths: SessionPaths,
    pub socket: std::path::PathBuf,
    /// `meta.harness`: the agent a direct launch runs.
    pub harness: Option<String>,
}

/// How the agent of a session is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Identity {
    /// No agent the rules know.
    None,
    /// From the launch (`meta.harness`) or an explicit watch setting.
    Declared(Agent),
    /// A shell session whose foreground group `pgid` runs a known agent
    /// executable, confirmed by that agent's screen signature.
    Foreground { agent: Agent, pgid: i32 },
}

impl Identity {
    fn agent(self) -> Option<Agent> {
        match self {
            Identity::None => None,
            Identity::Declared(agent) | Identity::Foreground { agent, .. } => Some(agent),
        }
    }
}

/// The one read of the screen an agent left behind when it left a shell
/// session's foreground.
struct ExitCheck {
    agent: Agent,
    /// `bytes_from_child` at the last look, and since when it is unchanged.
    bytes: u64,
    since: Instant,
    /// The read is dropped after this.
    until: Instant,
    /// The agent's confirmed screen evidence, cleared only after the read so
    /// that the error it showed and the error it ended on stay one incident.
    held: Option<Candidate>,
}

struct Worker {
    shared: Arc<Shared>,
    stop: Arc<StopSignal>,
    target: Target,
    kernel: PassiveKernel,
    events: Option<Events>,
    resubscribe_at: Instant,
    next_eval: Instant,
    live: bool,
    confirmer: Confirmer,
    identity: Identity,
    last_bytes: Option<u64>,
    last_geometry: Option<(u16, u16, bool)>,
    last_hash: Option<String>,
    last_snapshot: Option<Instant>,
    /// Hash of the last screen read without the agent's status rows.
    last_progress_hash: Option<String>,
    /// When progress was last reported.
    last_progress_sent: Option<Instant>,
    /// The foreground job (process group) seen on the last read, when a job
    /// other than the agent held the terminal.
    foreground_job: Option<i32>,
    structured_on: bool,
    structured: Option<StructuredView>,
    coverage: SessionCoverage,
    exit_check: Option<ExitCheck>,
    /// Rule id of the exit-error evidence open now.
    exit_error: Option<&'static str>,
}

/// Runs one session's worker until the session ends or the runtime stops it.
pub(crate) fn run(shared: Arc<Shared>, stop: Arc<StopSignal>, target: Target) {
    let now = Instant::now();
    let kernel = PassiveKernel::new(&target.socket, shared.config.request_timeout);
    let mut worker = Worker {
        coverage: SessionCoverage::new(
            AttentionCoverage::Unavailable,
            Some(AttentionCoverageReason::UnsupportedAgent),
        ),
        shared,
        stop,
        target,
        kernel,
        events: None,
        resubscribe_at: now,
        next_eval: now,
        live: true,
        confirmer: Confirmer::default(),
        identity: Identity::None,
        last_bytes: None,
        last_geometry: None,
        last_hash: None,
        last_snapshot: None,
        last_progress_hash: None,
        last_progress_sent: None,
        foreground_job: None,
        structured_on: false,
        structured: None,
        exit_check: None,
        exit_error: None,
    };
    worker.identity = worker.declared_identity();
    let agent = worker.identity.agent();
    worker
        .shared
        .update_view(&worker.target.session, |view| view.agent = agent);
    worker.coverage = worker.compute_coverage();
    worker.emit(WatchChange::Watching {
        coverage: worker.coverage,
    });
    let reason = worker.run_loop();
    worker.finish(reason);
}

impl Worker {
    fn emit(&self, change: WatchChange) {
        self.shared.emit(&self.target.session, change);
    }

    fn setting(&self) -> WatchSetting {
        self.shared.setting(&self.target.session)
    }

    fn declared_identity(&self) -> Identity {
        match self.setting() {
            WatchSetting::Off => Identity::None,
            WatchSetting::Agent(agent) => Identity::Declared(agent),
            WatchSetting::Auto => match self.target.harness.as_deref().and_then(Agent::from_id) {
                Some(agent) => Identity::Declared(agent),
                None => match self.identity {
                    keep @ Identity::Foreground { .. } => keep,
                    _ => Identity::None,
                },
            },
        }
    }

    fn run_loop(&mut self) -> UnwatchReason {
        loop {
            if let Some(reason) = self.stop.requested() {
                return reason;
            }
            let now = Instant::now();
            if self.events.is_none() && now >= self.resubscribe_at {
                match self.kernel.subscribe() {
                    Ok(events) => {
                        self.events = Some(events);
                        // Events before the subscription were missed.
                        self.next_eval = now;
                    }
                    Err(failure) => {
                        self.resubscribe_at = now + RESUBSCRIBE_AFTER;
                        if let Some(reason) = self.failed(failure) {
                            return reason;
                        }
                    }
                }
            }
            let wait = self
                .next_eval
                .saturating_duration_since(Instant::now())
                .min(MAX_WAIT);
            match self.events.as_mut() {
                Some(events) => match events.next(wait) {
                    Ok(Some(event)) => self.on_event(event),
                    Ok(None) => {}
                    Err(failure) => {
                        self.events = None;
                        self.resubscribe_at = Instant::now() + RESUBSCRIBE_AFTER;
                        if let Some(reason) = self.failed(failure) {
                            return reason;
                        }
                    }
                },
                None => std::thread::sleep(wait),
            }
            self.refresh_setting();
            self.poll_structured();
            if Instant::now() >= self.next_eval {
                if let Some(reason) = self.evaluate() {
                    return reason;
                }
            }
        }
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::OutputQuiet { .. } | Event::AltScreen { .. } | Event::ChildExited { .. } => {
                self.next_eval = Instant::now();
            }
            // A viewer coming or going changes nothing the watchdog reads;
            // a resize it causes makes the child redraw, which is output.
            Event::SurfaceAttached { .. }
            | Event::SurfaceDetached { .. }
            | Event::TitleChanged { .. } => {}
        }
    }

    /// Applies an explicit watch setting changed since the last pass.
    fn refresh_setting(&mut self) {
        let identity = self.declared_identity();
        if identity != self.identity {
            self.change_identity(identity);
            self.next_eval = Instant::now();
        }
    }

    fn change_identity(&mut self, identity: Identity) {
        self.change_identity_holding(identity, false);
    }

    /// [`Self::change_identity`]; with `hold`, the leaving agent's confirmed
    /// screen evidence is returned instead of cleared.
    fn change_identity_holding(&mut self, identity: Identity, hold: bool) -> Option<Candidate> {
        let was_foreground = matches!(self.identity, Identity::Foreground { .. });
        let is_foreground = matches!(identity, Identity::Foreground { .. });
        self.identity = identity;
        // Progress is measured against the new agent's screen.
        self.last_progress_hash = None;
        self.foreground_job = None;
        // What the previous agent ended on no longer stands.
        self.end_exit_check();
        self.clear_exit_error(ClearReason::Gone);
        // Screen evidence belongs to the agent that drew it.
        let mut held = None;
        if let Some(confirmed) = self.confirmer.take() {
            if hold {
                held = Some(confirmed);
            } else {
                self.emit(WatchChange::Cleared {
                    source: AttentionSource::Screen,
                    key: confirmed.rule_id.to_owned(),
                    reason: ClearReason::Gone,
                });
            }
        }
        if was_foreground || is_foreground {
            self.emit(WatchChange::Foreground {
                agent: is_foreground.then(|| identity.agent()).flatten(),
            });
        }
        self.shared.update_view(&self.target.session, |view| {
            view.agent = identity.agent();
            view.agent_from_foreground = is_foreground;
        });
        self.update_coverage();
        held
    }

    /// Ends a pending exit read, clearing the evidence it held.
    fn end_exit_check(&mut self) {
        if let Some(held) = self.exit_check.take().and_then(|check| check.held) {
            self.emit(WatchChange::Cleared {
                source: AttentionSource::Screen,
                key: held.rule_id.to_owned(),
                reason: ClearReason::Gone,
            });
        }
    }

    fn clear_exit_error(&mut self, reason: ClearReason) {
        if let Some(key) = self.exit_error.take() {
            self.emit(WatchChange::Cleared {
                source: AttentionSource::Screen,
                key: key.to_owned(),
                reason,
            });
        }
    }

    /// Whether the Hub reports that the newest turn ended in an error: then
    /// it, not the screen, is the evidence of that failure.
    fn hub_turn_error(&self) -> bool {
        self.structured
            .as_ref()
            .is_some_and(|view| view.turn_error.is_some())
    }

    fn poll_structured(&mut self) {
        let Some(source) = self.shared.structured.clone() else {
            return;
        };
        if self.target.harness.is_none() {
            return;
        }
        if !self.structured_on {
            self.structured_on = source.observe(&self.target.session);
            if !self.structured_on {
                return;
            }
            self.update_coverage();
        }
        let view = source.view(&self.target.session);
        if view == self.structured {
            return;
        }
        let previous = std::mem::replace(&mut self.structured, view.clone());
        let old_turn_error = previous.as_ref().and_then(|view| view.turn_error);
        let new_turn_error = view.as_ref().and_then(|view| view.turn_error);
        if old_turn_error != new_turn_error {
            if old_turn_error.is_some() {
                self.emit(WatchChange::Cleared {
                    source: AttentionSource::Structured,
                    key: TURN_ERROR_KEY.to_owned(),
                    reason: ClearReason::Gone,
                });
            }
            if let Some(class) = new_turn_error {
                // The same failure read from the screen gives way to the Hub.
                self.clear_exit_error(ClearReason::Gone);
                self.emit(WatchChange::Observed {
                    evidence: turn_error_evidence(class, self.identity.agent()),
                });
            }
        }
        let old_changes = previous.as_ref().map(|view| view.transcript_changes);
        let new_changes = view.as_ref().map(|view| view.transcript_changes);
        if let (Some(old), Some(new)) = (old_changes, new_changes) {
            if new > old {
                self.note_progress(ProgressSignal::Transcript, Instant::now());
            }
        }
        let old_pending = previous.as_ref().and_then(|view| view.pending.clone());
        let new_pending = view.as_ref().and_then(|view| view.pending.clone());
        if old_pending != new_pending {
            if let Some(old) = old_pending {
                self.emit(WatchChange::Cleared {
                    source: AttentionSource::Structured,
                    key: old.request_id,
                    reason: ClearReason::Gone,
                });
            }
            if let Some(new) = new_pending {
                self.emit(WatchChange::Observed {
                    evidence: structured_evidence(new, self.identity.agent()),
                });
            }
        }
        let old_phase = previous.map(|view| view.phase);
        if let Some(phase) = view.map(|view| view.phase) {
            if old_phase != Some(phase) {
                self.emit(WatchChange::Phase { phase });
            }
        }
        // A Hub change is a reason to look at the screen again.
        self.next_eval = Instant::now();
    }

    /// One evaluation. Returns a reason when the worker should end.
    fn evaluate(&mut self) -> Option<UnwatchReason> {
        let at = Instant::now();
        let stat = match self.kernel.stat() {
            Ok(stat) => stat,
            Err(failure) => {
                self.next_eval = at + ACTIVE_INTERVAL;
                return self.failed(failure);
            }
        };
        self.mark_live();
        let activity = stat.activity;
        self.shared
            .update_view(&self.target.session, |view| view.activity = activity);
        if stat.state == State::Exited {
            return Some(self.exited(stat.exit));
        }
        let foreground = self.foreground_candidate(&stat);
        self.check_foreground_job(&stat, at);
        let geometry = (stat.cols, stat.rows, stat.alternate_screen);
        let unchanged = self.last_bytes == Some(stat.bytes_from_child)
            && self.last_geometry == Some(geometry)
            && self.last_hash.is_some();
        // A shell session whose foreground is not a known agent has no screen
        // the rules may read: shell output alone never makes it an agent. An
        // agent identified earlier lasts only while its own job holds the
        // foreground.
        if let Identity::Foreground { agent, pgid } = self.identity {
            if foreground != Some((agent, pgid)) {
                // Back at the shell: read once what the agent ended on.
                let returned = foreground.is_none() && shell_holds_foreground(&stat);
                let held = self.change_identity_holding(Identity::None, returned);
                if returned {
                    self.exit_check = Some(ExitCheck {
                        agent,
                        bytes: stat.bytes_from_child,
                        since: at,
                        until: at + EXIT_WINDOW,
                        held,
                    });
                }
            }
        }
        if self.exit_check.is_some() {
            if let Some(next) = self.check_exit(&stat, foreground.is_some(), at) {
                self.next_eval = next;
                return None;
            }
        }
        let wants_screen = self.identity.agent().is_some() || foreground.is_some();
        if !wants_screen {
            self.last_bytes = Some(stat.bytes_from_child);
            self.last_geometry = Some(geometry);
            self.next_eval = at + IDLE_INTERVAL;
            return None;
        }
        if unchanged && !self.confirmer.has_pending() {
            self.next_eval = at
                + if self.confirmer.confirmed().is_some() {
                    ACTIVE_INTERVAL
                } else {
                    IDLE_INTERVAL
                };
            return None;
        }
        if let Some(last) = self.last_snapshot {
            let gap = if self.confirmer.has_pending() {
                super::confirm::CONFIRM_AFTER
            } else {
                MIN_SNAPSHOT_GAP
            };
            if at.duration_since(last) < gap {
                self.next_eval = last + gap;
                return None;
            }
        }
        let text = match self.kernel.screen_text() {
            Ok(text) => text,
            Err(failure) => {
                self.next_eval = at + ACTIVE_INTERVAL;
                return self.failed(failure);
            }
        };
        self.last_snapshot = Some(at);
        let read_at = crate::util::unix_secs();
        let hash = screen_hash(&text, stat.alternate_screen);
        let same_geometry = self.last_geometry == Some(geometry);
        let seen = {
            // The text is held only for this block.
            let screen = Screen::from_text(&text, stat.alternate_screen);
            if let Some((agent, pgid)) = foreground {
                let confirmed = matches!(
                    self.identity,
                    Identity::Foreground { agent: known, pgid: known_pgid }
                        if known == agent && known_pgid == pgid
                );
                if !confirmed && rules::signature(agent, &screen).is_some() {
                    self.change_identity(Identity::Foreground { agent, pgid });
                }
            }
            if let Some(agent) = self.identity.agent() {
                let progress = progress_hash(agent, &screen);
                let previous = self.last_progress_hash.replace(progress);
                // A resize redraws everything: not progress.
                if same_geometry
                    && previous
                        .is_some_and(|previous| Some(&previous) != self.last_progress_hash.as_ref())
                {
                    self.note_progress(ProgressSignal::Screen, at);
                }
            }
            self.identity.agent().and_then(|agent| {
                rules::evaluate(agent, &screen).map(|observation| Candidate {
                    rule_id: observation.rule_id,
                    rule_version: observation.rule_version,
                    category: observation.category,
                    kind: observation.kind,
                    retry_at: observation.retry_at.as_ref().map(|shown| {
                        clock::resolve(shown, read_at, self.shared.local_zone.as_deref())
                    }),
                    screen_hash: hash.clone(),
                })
            })
        };
        drop(text);
        let step = self.confirmer.step(seen, at);
        let hash_unchanged = self.last_hash.as_deref() == Some(hash.as_str());
        let bytes_unchanged = self.last_bytes == Some(stat.bytes_from_child);
        self.last_hash = Some(hash);
        self.last_bytes = Some(stat.bytes_from_child);
        self.last_geometry = Some(geometry);
        match step {
            Step::Pending { due } => {
                self.next_eval = due;
                return None;
            }
            Step::Unchanged => {}
            Step::Changed { from, to } => self.report(from, to),
        }
        self.next_eval = at
            + if self.confirmer.confirmed().is_some() || !(hash_unchanged && bytes_unchanged) {
                ACTIVE_INTERVAL
            } else {
                IDLE_INTERVAL
            };
        None
    }

    fn report(&mut self, from: Option<Candidate>, to: Option<Candidate>) {
        let same_key = matches!((&from, &to), (Some(a), Some(b)) if a.rule_id == b.rule_id);
        if let Some(old) = from.filter(|_| !same_key) {
            self.emit(WatchChange::Cleared {
                source: AttentionSource::Screen,
                key: old.rule_id.to_owned(),
                reason: ClearReason::Gone,
            });
        }
        if let Some(new) = to {
            self.emit(WatchChange::Observed {
                evidence: Evidence {
                    source: AttentionSource::Screen,
                    key: new.rule_id.to_owned(),
                    category: new.category,
                    kind: new.kind,
                    retry_at: new.retry_at,
                    rule: Some(RuleRef {
                        id: new.rule_id,
                        version: new.rule_version,
                    }),
                    request_kind: None,
                    agent: self.identity.agent(),
                    screen_hash: Some(new.screen_hash),
                },
            });
        }
    }

    /// Advances the pending exit read. Returns when to evaluate next while it
    /// is still pending; `None` once it is over.
    fn check_exit(&mut self, stat: &Stat, agent_back: bool, at: Instant) -> Option<Instant> {
        let check = self.exit_check.as_mut()?;
        // Another job (or the agent again) took the terminal, or too late:
        // what is on screen now is not what the agent left behind.
        if agent_back || !shell_holds_foreground(stat) || at >= check.until {
            self.end_exit_check();
            return None;
        }
        if check.bytes != stat.bytes_from_child {
            check.bytes = stat.bytes_from_child;
            check.since = at;
        }
        if at.saturating_duration_since(check.since) < EXIT_SETTLE {
            return Some(check.since + EXIT_SETTLE);
        }
        let agent = check.agent;
        let text = match self.kernel.screen_text() {
            Ok(text) => text,
            Err(_) => {
                // One read only: an unreadable screen reports nothing.
                self.end_exit_check();
                return None;
            }
        };
        self.last_snapshot = Some(at);
        let found = rules::exit_error(agent, &Screen::from_text(&text, stat.alternate_screen));
        drop(text);
        if let Some(observation) = found.filter(|_| !self.hub_turn_error()) {
            if let Some(class) = observation.class {
                self.emit(WatchChange::Observed {
                    evidence: exit_error_evidence(
                        observation.rule_id,
                        observation.rule_version,
                        class,
                        agent,
                    ),
                });
                self.exit_error = Some(observation.rule_id);
            }
        }
        // Cleared after the new evidence, so one failure stays one incident.
        self.end_exit_check();
        None
    }

    /// Reports progress, at most once per [`PROGRESS_INTERVAL`].
    fn note_progress(&mut self, signal: ProgressSignal, at: Instant) {
        if self
            .last_progress_sent
            .is_some_and(|sent| at.saturating_duration_since(sent) < PROGRESS_INTERVAL)
        {
            return;
        }
        self.last_progress_sent = Some(at);
        self.emit(WatchChange::Progress { signal });
    }

    /// A job the agent started holding the terminal's foreground, on two
    /// reads in a row, is a command running in the foreground: progress,
    /// however quiet. Only for a session whose agent is declared; in a shell
    /// session the agent itself is such a job.
    fn check_foreground_job(&mut self, stat: &Stat, at: Instant) {
        let job = match (self.identity, stat.foreground) {
            (Identity::Declared(_), Some(foreground)) if !foreground.is_leader => {
                // The agent itself in another group is not a command.
                foreground_agent(&SystemProcesses, stat.child_pid, foreground)
                    .is_none()
                    .then_some(foreground.pgid)
            }
            _ => None,
        };
        let held = job.is_some() && job == self.foreground_job;
        self.foreground_job = job;
        if held {
            self.note_progress(ProgressSignal::ForegroundCommand, at);
        }
    }

    /// The known agent leading a shell session's foreground job, if any.
    fn foreground_candidate(&self, stat: &Stat) -> Option<(Agent, i32)> {
        if self.target.harness.is_some() || self.setting() != WatchSetting::Auto {
            return None;
        }
        let foreground = stat.foreground?;
        if foreground.is_leader {
            return None;
        }
        let agent = foreground_agent(&SystemProcesses, stat.child_pid, foreground)
            .and_then(Agent::from_id)?;
        Some((agent, foreground.pgid))
    }

    fn mark_live(&mut self) {
        if !self.live {
            self.live = true;
            self.emit(WatchChange::Observation {
                observation: AttentionObservation::Live,
            });
            self.update_coverage();
        }
    }

    /// A kernel request failed. Returns a reason when the session is over.
    fn failed(&mut self, failure: KernelFailure) -> Option<UnwatchReason> {
        self.kernel.reset();
        if matches!(failure, KernelFailure::Unreachable) {
            match crate::engine::retained_exit(&self.target.paths) {
                Ok(Some(exit)) => return Some(self.exited(Some(exit))),
                Ok(None) if !self.target.paths.dir().exists() => {
                    return Some(UnwatchReason::Removed)
                }
                _ => {}
            }
        }
        // Unknown is not resolved: confirmed evidence stands, frozen, and
        // nothing new is reported until a read succeeds again.
        self.confirmer.forget_pending();
        if self.live {
            self.live = false;
            self.emit(WatchChange::Observation {
                observation: AttentionObservation::Unknown,
            });
            self.update_coverage();
        }
        None
    }

    fn exited(&mut self, exit: Option<Exit>) -> UnwatchReason {
        self.emit(WatchChange::Exited {
            status: exit.as_ref().and_then(|exit| exit.status),
            signal: exit.as_ref().and_then(|exit| exit.signal),
        });
        self.clear_all(ClearReason::SessionExited);
        UnwatchReason::Exited
    }

    fn clear_all(&mut self, reason: ClearReason) {
        if let Some(held) = self.exit_check.take().and_then(|check| check.held) {
            self.emit(WatchChange::Cleared {
                source: AttentionSource::Screen,
                key: held.rule_id.to_owned(),
                reason,
            });
        }
        self.clear_exit_error(reason);
        if let Some(confirmed) = self.confirmer.take() {
            self.emit(WatchChange::Cleared {
                source: AttentionSource::Screen,
                key: confirmed.rule_id.to_owned(),
                reason,
            });
        }
        if let Some(view) = self.structured.take() {
            if let Some(pending) = view.pending {
                self.emit(WatchChange::Cleared {
                    source: AttentionSource::Structured,
                    key: pending.request_id,
                    reason,
                });
            }
            if view.turn_error.is_some() {
                self.emit(WatchChange::Cleared {
                    source: AttentionSource::Structured,
                    key: TURN_ERROR_KEY.to_owned(),
                    reason,
                });
            }
        }
    }

    fn finish(&mut self, reason: UnwatchReason) {
        if reason != UnwatchReason::Exited {
            self.clear_all(ClearReason::Unwatched);
        }
        if self.structured_on {
            if let Some(source) = self.shared.structured.as_ref() {
                source.release(&self.target.session);
            }
        }
        self.shared.unwatched(&self.target.session, reason);
    }

    fn compute_coverage(&self) -> SessionCoverage {
        if !self.live {
            return SessionCoverage::new(
                AttentionCoverage::Unavailable,
                Some(AttentionCoverageReason::ObservationLost),
            );
        }
        if self.setting() == WatchSetting::Off {
            return SessionCoverage::new(AttentionCoverage::Unavailable, None);
        }
        match (self.identity.agent(), self.structured_on) {
            (Some(_), true) => SessionCoverage::new(AttentionCoverage::Full, None),
            (Some(_), false) => SessionCoverage::new(
                AttentionCoverage::Limited,
                Some(AttentionCoverageReason::ScreenOnly),
            ),
            (None, true) => SessionCoverage::new(
                AttentionCoverage::Limited,
                Some(AttentionCoverageReason::UnsupportedAgent),
            ),
            (None, false) => SessionCoverage::new(
                AttentionCoverage::Unavailable,
                Some(AttentionCoverageReason::UnsupportedAgent),
            ),
        }
    }

    fn update_coverage(&mut self) {
        let coverage = self.compute_coverage();
        if coverage != self.coverage {
            self.coverage = coverage;
            self.emit(WatchChange::Coverage { coverage });
        }
    }
}

/// Category and kind for a Hub request classification.
pub(crate) fn request_attention(kind: Option<&str>) -> (AttentionCategory, AttentionKind) {
    match kind {
        Some("sign_in") => (AttentionCategory::SignInRequired, AttentionKind::SignIn),
        Some("question") => (AttentionCategory::NeedsInput, AttentionKind::Question),
        Some("plan_approval") => (AttentionCategory::NeedsInput, AttentionKind::PlanApproval),
        Some("elicitation_form" | "elicitation_url") => {
            (AttentionCategory::NeedsInput, AttentionKind::Elicitation)
        }
        Some(
            "command" | "file_change" | "network" | "sandbox_escalation" | "permissions"
            | "mcp_tool" | "app_access" | "browser",
        ) => (AttentionCategory::NeedsInput, AttentionKind::Permission),
        _ => (AttentionCategory::NeedsInput, AttentionKind::Unknown),
    }
}

fn structured_evidence(pending: PendingRequest, agent: Option<Agent>) -> Evidence {
    let (category, kind) = request_attention(pending.request_kind.as_deref());
    Evidence {
        source: AttentionSource::Structured,
        key: pending.request_id,
        category,
        kind,
        retry_at: None,
        rule: None,
        request_kind: pending.request_kind,
        agent,
        screen_hash: None,
    }
}

/// Structured evidence for a turn the Hub saw end in an error: the error's
/// class only. A rate limit is a rate limit with no known reset (manual
/// action); any other failed turn means the agent stopped trying, which the
/// contract calls retries exhausted.
pub(crate) fn turn_error_evidence(class: TurnErrorClass, agent: Option<Agent>) -> Evidence {
    let (category, kind) = match class {
        TurnErrorClass::RateLimit => (AttentionCategory::RateLimited, AttentionKind::RateLimit),
        TurnErrorClass::Billing | TurnErrorClass::Api | TurnErrorClass::Unclassified => (
            AttentionCategory::ConnectionProblem,
            AttentionKind::RetriesExhausted,
        ),
    };
    Evidence {
        source: AttentionSource::Structured,
        key: TURN_ERROR_KEY.to_owned(),
        category,
        kind,
        retry_at: None,
        rule: None,
        request_kind: Some(class.code().to_owned()),
        agent,
        screen_hash: None,
    }
}

/// Screen evidence for the error an agent ended on: the rule and the error's
/// class only. No screen hash: the screen it was read from is a shell's.
pub(crate) fn exit_error_evidence(
    rule_id: &'static str,
    rule_version: u32,
    class: ExitClass,
    agent: Agent,
) -> Evidence {
    let (category, kind) = class.attention();
    Evidence {
        source: AttentionSource::Screen,
        key: rule_id.to_owned(),
        category,
        kind,
        retry_at: None,
        rule: Some(RuleRef {
            id: rule_id,
            version: rule_version,
        }),
        request_kind: Some(class.code().to_owned()),
        agent: Some(agent),
        screen_hash: None,
    }
}

/// Whether the session's own process (the shell) holds the terminal's
/// foreground.
fn shell_holds_foreground(stat: &Stat) -> bool {
    stat.foreground
        .is_some_and(|foreground| foreground.is_leader)
}

/// A hash of the screen without the agent's own status rows, so that a
/// spinner, an elapsed-time counter or a retry countdown never counts as
/// progress. Like [`screen_hash`], it names the screen without carrying it.
pub(crate) fn progress_hash(agent: Agent, screen: &Screen<'_>) -> String {
    let mut digest = sha2::Sha256::new();
    digest.update(b"latch-watchdog-progress/v1\0");
    digest.update([u8::from(screen.alternate_screen())]);
    for row in screen.rows() {
        if rules::is_status_row(agent, row) {
            digest.update(b"\x01");
        } else {
            digest.update(row.as_bytes());
        }
        digest.update(b"\n");
    }
    crate::hex::encode(&digest.finalize()[..8])
}

/// A short, stable name for one screen: never the text itself.
pub(crate) fn screen_hash(text: &str, alternate_screen: bool) -> String {
    let mut digest = sha2::Sha256::new();
    digest.update(b"latch-watchdog-screen/v1\0");
    digest.update([u8::from(alternate_screen)]);
    digest.update(text.as_bytes());
    crate::hex::encode(&digest.finalize()[..8])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_kinds_map_to_contract_categories() {
        assert_eq!(
            request_attention(Some("command")),
            (AttentionCategory::NeedsInput, AttentionKind::Permission)
        );
        assert_eq!(
            request_attention(Some("sign_in")),
            (AttentionCategory::SignInRequired, AttentionKind::SignIn)
        );
        assert_eq!(
            request_attention(Some("elicitation_url")),
            (AttentionCategory::NeedsInput, AttentionKind::Elicitation)
        );
        assert_eq!(
            request_attention(None),
            (AttentionCategory::NeedsInput, AttentionKind::Unknown)
        );
    }

    #[test]
    fn a_status_row_redraw_is_not_progress_and_other_output_is() {
        let screen = |rows: &[&'static str]| Screen::new(rows.iter().copied(), true);
        let claude = |status: &'static str, line: &'static str| {
            progress_hash(
                Agent::ClaudeCode,
                &screen(&["❯ make the build pass", "", line, "", status, "", "────"]),
            )
        };
        let a = claude("✻ Thinking… (1s · esc to interrupt)", "● Reading files");
        let b = claude(
            "✶ Pondering… (9s · ↓ 300 tokens · esc to interrupt)",
            "● Reading files",
        );
        let c = claude(
            "✶ Pondering… (9s · esc to interrupt)",
            "● Writing src/lib.rs",
        );
        assert_eq!(a, b, "a spinner and token counter are not progress");
        assert_ne!(b, c, "new transcript output is progress");

        let codex = |status: &'static str, line: &'static str| {
            progress_hash(
                Agent::Codex,
                &screen(&["› run the tests", "", line, status, "", "› Ask Codex"]),
            )
        };
        let a = codex("• Working (1s • esc to interrupt)", "• Ran cargo test");
        let b = codex("◦ Working (14s • esc to interrupt)", "• Ran cargo test");
        let c = codex("◦ Working (14s • esc to interrupt)", "• Edited src/lib.rs");
        assert_eq!(a, b);
        assert_ne!(b, c);
        assert_eq!(a.len(), 16);
        assert!(!a.contains("Ran"));
    }

    #[test]
    fn a_turn_error_is_evidence_of_its_class_only() {
        let evidence = turn_error_evidence(TurnErrorClass::Api, Some(Agent::ClaudeCode));
        assert_eq!(evidence.source, AttentionSource::Structured);
        assert_eq!(evidence.key, TURN_ERROR_KEY);
        assert_eq!(evidence.category, AttentionCategory::ConnectionProblem);
        assert_eq!(evidence.kind, AttentionKind::RetriesExhausted);
        assert_eq!(evidence.request_kind.as_deref(), Some("api_error"));
        let limit = turn_error_evidence(TurnErrorClass::RateLimit, None);
        assert_eq!(limit.category, AttentionCategory::RateLimited);
        assert_eq!(limit.kind, AttentionKind::RateLimit);
        assert_eq!(limit.retry_at, None, "no reset time: manual action");
        // Every field is a code, a key or a class: nothing the agent wrote.
        let json = serde_json::to_string(&evidence).unwrap();
        assert_eq!(
            json,
            r#"{"source":"structured","key":"turn_error","category":"connection_problem","kind":"retries_exhausted","request_kind":"api_error","agent":"claude"}"#
        );
    }

    #[test]
    fn an_exit_error_is_evidence_of_its_class_only() {
        let evidence =
            exit_error_evidence("codex.exit_error", 1, ExitClass::RetryLimit, Agent::Codex);
        // The rule, the class and the agent: no screen text, command,
        // directory or hash of the shell screen it was read from.
        assert_eq!(
            serde_json::to_string(&evidence).unwrap(),
            r#"{"source":"screen","key":"codex.exit_error","category":"connection_problem","kind":"retries_exhausted","rule":{"id":"codex.exit_error","version":1},"request_kind":"retry_limit","agent":"codex"}"#
        );
        let limit = exit_error_evidence("codex.exit_error", 1, ExitClass::RateLimit, Agent::Codex);
        assert_eq!(
            (limit.category, limit.kind, limit.retry_at),
            (
                AttentionCategory::RateLimited,
                AttentionKind::RateLimit,
                None
            )
        );
        let auth = exit_error_evidence("codex.exit_error", 1, ExitClass::Auth, Agent::Codex);
        assert_eq!(
            (auth.category, auth.kind),
            (AttentionCategory::SignInRequired, AttentionKind::SignIn)
        );
        for class in [ExitClass::ApiError, ExitClass::Fatal] {
            let other = exit_error_evidence("codex.exit_error", 1, class, Agent::Codex);
            assert_eq!(
                (other.category, other.kind),
                (
                    AttentionCategory::ConnectionProblem,
                    AttentionKind::RetriesExhausted
                )
            );
        }
    }

    #[test]
    fn a_screen_hash_names_the_screen_without_carrying_it() {
        let hash = screen_hash("Yes, I trust this folder", false);
        assert_eq!(hash.len(), 16);
        assert!(!hash.contains("trust"));
        assert_ne!(hash, screen_hash("Yes, I trust this folder", true));
        assert_eq!(hash, screen_hash("Yes, I trust this folder", false));
    }
}
