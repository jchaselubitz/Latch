//! The watchdog runtime: which sessions are watched, and the stream of what
//! is seen in them.
//!
//! One runtime runs in the process that owns the Conversation Hub (the
//! gateway or the headless owner; see [`super::owner`]). It finds running
//! sessions when it starts, every [`RuntimeConfig::scan_interval`], and as
//! soon as `latch` reports a new one ([`super::owner::notify_created`]). It
//! watches at most [`RuntimeConfig::capacity`] of them, most recently active
//! first, each with one bounded worker, and says which sessions it does not
//! watch and why.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::sync::broadcast;

use super::kernel::{PassiveKernel, REQUEST_TIMEOUT};
use super::observation::{SessionCoverage, SessionView, UnwatchReason, WatchChange, WatchEvent};
use super::rules::Agent;
use super::session::{self, StopSignal, Target};
use super::structured::StructuredSource;
use crate::attention::contract::{
    AttentionCapacity, AttentionCoverage, AttentionCoverageReason, AttentionObservation,
    AttentionSessionCoverage,
};
use crate::session::paths::{LatchHome, SessionId};

/// Sessions watched at once.
pub const DEFAULT_CAPACITY: usize = 64;
/// How often the session list is re-read.
pub const SCAN_INTERVAL: Duration = Duration::from_secs(10);
/// Events a receiver may fall behind before it must resynchronize.
pub const STREAM_CAPACITY: usize = 1024;
/// Worker stack: the loop holds one screen and small fixed state.
const WORKER_STACK: usize = 256 * 1024;

/// How the runtime runs.
#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    /// Latch state root whose sessions are watched.
    pub home: LatchHome,
    /// Most sessions watched at once.
    pub capacity: usize,
    /// Deadline for each kernel request.
    pub request_timeout: Duration,
    /// How often the session list is re-read.
    pub scan_interval: Duration,
    /// Listen for creation notices from `latch` on the owner socket.
    pub listen_for_creation: bool,
    /// Write one line per confirmed change to stderr: rule ids and hashes,
    /// never screen text.
    pub log: bool,
}

impl RuntimeConfig {
    /// Defaults for `home`.
    pub fn new(home: LatchHome) -> Self {
        Self {
            home,
            capacity: DEFAULT_CAPACITY,
            request_timeout: REQUEST_TIMEOUT,
            scan_interval: SCAN_INTERVAL,
            listen_for_creation: true,
            log: false,
        }
    }
}

/// Per-session watch setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WatchSetting {
    /// The launch says which agent runs; a shell session counts as an agent
    /// session only when a known agent holds its foreground and its screen
    /// matches that agent's signature.
    #[default]
    Auto,
    /// Read the session's screen as this agent's, whatever it launched.
    Agent(Agent),
    /// Do not read the session's screen.
    Off,
}

struct Slot {
    view: SessionView,
    stop: Arc<StopSignal>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Slot>,
    settings: HashMap<String, WatchSetting>,
    /// Running sessions left unwatched for capacity, most active first.
    excess: Vec<String>,
    /// Sessions this runtime saw exit; never watched again.
    finished: HashSet<String>,
    workers: Vec<JoinHandle<()>>,
}

/// State shared by the runtime's threads.
pub(crate) struct Shared {
    pub(crate) config: RuntimeConfig,
    pub(crate) structured: Option<Arc<dyn StructuredSource>>,
    pub(crate) local_zone: Option<String>,
    events: broadcast::Sender<WatchEvent>,
    seq: AtomicU64,
    state: Mutex<State>,
}

impl Shared {
    /// Sends one change and applies it to the session's view, atomically
    /// with respect to [`RuntimeHandle::subscribe`].
    pub(crate) fn emit(&self, session: &str, change: WatchChange) {
        let mut state = self.state.lock().expect("watchdog poisoned");
        if let Some(slot) = state.sessions.get_mut(session) {
            apply(&mut slot.view, &change);
        }
        let event = WatchEvent {
            seq: self.seq.fetch_add(1, Ordering::Relaxed) + 1,
            session: session.to_owned(),
            at_unix_ms: unix_ms(),
            change,
        };
        if self.config.log {
            // Never `eprintln!`: a supervisor that closed our stderr must not
            // turn a log line into a panic while the state lock is held.
            let _ = writeln!(std::io::stderr(), "{}", log_line(&event));
        }
        // No receiver is fine: the views still hold the current state.
        let _ = self.events.send(event);
    }

    pub(crate) fn update_view(&self, session: &str, update: impl FnOnce(&mut SessionView)) {
        let mut state = self.state.lock().expect("watchdog poisoned");
        if let Some(slot) = state.sessions.get_mut(session) {
            update(&mut slot.view);
        }
    }

    pub(crate) fn setting(&self, session: &str) -> WatchSetting {
        self.state
            .lock()
            .expect("watchdog poisoned")
            .settings
            .get(session)
            .copied()
            .unwrap_or_default()
    }

    /// A worker ended.
    pub(crate) fn unwatched(&self, session: &str, reason: UnwatchReason) {
        self.emit(session, WatchChange::Unwatched { reason });
        let mut state = self.state.lock().expect("watchdog poisoned");
        state.sessions.remove(session);
        if matches!(reason, UnwatchReason::Exited | UnwatchReason::Removed) {
            state.finished.insert(session.to_owned());
        }
    }
}

/// One log line per change: ids, codes and hashes only, never screen text.
fn log_line(event: &WatchEvent) -> String {
    let detail = match &event.change {
        WatchChange::Observed { evidence } => format!(
            "observed {:?} {} {:?}/{:?} screen={}",
            evidence.source,
            evidence.key,
            evidence.category,
            evidence.kind,
            evidence.screen_hash.as_deref().unwrap_or("-")
        ),
        WatchChange::Cleared {
            source,
            key,
            reason,
        } => format!("cleared {source:?} {key} {reason:?}"),
        WatchChange::Watching { coverage } | WatchChange::Coverage { coverage } => {
            format!("coverage {:?} {:?}", coverage.coverage, coverage.reason)
        }
        WatchChange::Observation { observation } => format!("observation {observation:?}"),
        WatchChange::Phase { phase } => format!("phase {phase:?}"),
        WatchChange::Progress { signal } => format!("progress {signal:?}"),
        WatchChange::Foreground { agent } => format!("foreground {agent:?}"),
        WatchChange::Exited { status, signal } => format!("exited {status:?} {signal:?}"),
        WatchChange::StopRequested => "stop requested".to_owned(),
        WatchChange::Unwatched { reason } => format!("unwatched {reason:?}"),
    };
    format!("latch watchdog: {} #{} {detail}", event.session, event.seq)
}

fn apply(view: &mut SessionView, change: &WatchChange) {
    match change {
        WatchChange::Watching { coverage } | WatchChange::Coverage { coverage } => {
            view.coverage = *coverage;
        }
        WatchChange::Observed { evidence } => {
            match view
                .evidence
                .iter_mut()
                .find(|known| known.id() == evidence.id())
            {
                Some(known) => *known = evidence.clone(),
                None => view.evidence.push(evidence.clone()),
            }
            view.evidence.sort_by_key(|evidence| evidence.source as u8);
        }
        WatchChange::Cleared { source, key, .. } => {
            view.evidence
                .retain(|evidence| (evidence.source, evidence.key.as_str()) != (*source, key));
        }
        WatchChange::Observation { observation } => view.observation = *observation,
        WatchChange::Phase { phase } => view.phase = Some(*phase),
        WatchChange::Progress { .. }
        | WatchChange::Foreground { .. }
        | WatchChange::Exited { .. }
        | WatchChange::StopRequested
        | WatchChange::Unwatched { .. } => {}
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

/// A running watchdog. Dropping it without [`Runtime::stop`] stops it too.
pub struct Runtime {
    handle: RuntimeHandle,
    threads: Vec<JoinHandle<()>>,
}

/// A cloneable view of a running watchdog: its stream, coverage, capacity
/// and per-session settings.
#[derive(Clone)]
pub struct RuntimeHandle {
    shared: Arc<Shared>,
    stopping: Arc<AtomicBool>,
    wake: mpsc::Sender<String>,
}

impl Runtime {
    /// Starts watching every running session under `config.home`.
    /// `structured` supplies Hub evidence; without it coverage is at best
    /// `limited` (screen only).
    pub fn start(
        config: RuntimeConfig,
        structured: Option<Arc<dyn StructuredSource>>,
    ) -> anyhow::Result<Self> {
        let (sender, _) = broadcast::channel(STREAM_CAPACITY);
        let shared = Arc::new(Shared {
            local_zone: super::clock::local_zone(),
            config,
            structured,
            events: sender,
            seq: AtomicU64::new(0),
            state: Mutex::new(State::default()),
        });
        let stopping = Arc::new(AtomicBool::new(false));
        let (wake, woken) = mpsc::channel();
        let handle = RuntimeHandle {
            shared: shared.clone(),
            stopping: stopping.clone(),
            wake,
        };
        let mut threads = Vec::new();
        if shared.config.listen_for_creation {
            if let Some(listener) = super::owner::bind_creation_socket(&shared.config.home) {
                let wake = handle.wake.clone();
                let stopping = stopping.clone();
                let notices = shared.clone();
                threads.push(
                    std::thread::Builder::new()
                        .name("latch-watchdog-notices".into())
                        .stack_size(WORKER_STACK)
                        .spawn(move || listen(listener, wake, stopping, notices))?,
                );
            }
        }
        let discovery = handle.clone();
        threads.push(
            std::thread::Builder::new()
                .name("latch-watchdog-scan".into())
                .stack_size(WORKER_STACK)
                .spawn(move || discovery.scan_loop(woken))?,
        );
        Ok(Self { handle, threads })
    }

    /// The handle to this runtime.
    pub fn handle(&self) -> RuntimeHandle {
        self.handle.clone()
    }

    /// Stops every worker and waits for them. Each watched session reports
    /// `unwatched` with reason `stopped`.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.handle.stopping.store(true, Ordering::Release);
        let _ = self.handle.wake.send(String::new());
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        let workers = {
            let mut state = self.handle.shared.state.lock().expect("watchdog poisoned");
            for slot in state.sessions.values() {
                slot.stop.request(UnwatchReason::Stopped);
            }
            std::mem::take(&mut state.workers)
        };
        for worker in workers {
            let _ = worker.join();
        }
        if self.handle.shared.config.listen_for_creation {
            super::owner::remove_creation_socket(&self.handle.shared.config.home);
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if !self.threads.is_empty() {
            self.shutdown();
        }
    }
}

impl RuntimeHandle {
    /// The observation stream. A receiver that falls more than
    /// [`STREAM_CAPACITY`] events behind gets `Lagged` and resynchronizes
    /// from [`RuntimeHandle::subscribe`]'s snapshot.
    pub fn subscribe(&self) -> (broadcast::Receiver<WatchEvent>, Vec<SessionView>, u64) {
        let state = self.shared.state.lock().expect("watchdog poisoned");
        let receiver = self.shared.events.subscribe();
        let views = sorted_views(&state);
        let seq = self.shared.seq.load(Ordering::Relaxed);
        (receiver, views, seq)
    }

    /// Everything currently held for every watched session.
    pub fn sessions(&self) -> Vec<SessionView> {
        sorted_views(&self.shared.state.lock().expect("watchdog poisoned"))
    }

    /// Coverage of every running session the runtime knows, watched or not.
    pub fn coverage(&self) -> Vec<AttentionSessionCoverage> {
        let state = self.shared.state.lock().expect("watchdog poisoned");
        let mut coverage: Vec<_> = sorted_views(&state)
            .into_iter()
            .map(|view| AttentionSessionCoverage {
                session_ref: view.session,
                coverage: view.coverage.coverage,
                reason: view.coverage.reason,
            })
            .collect();
        coverage.extend(state.excess.iter().map(|session| AttentionSessionCoverage {
            session_ref: session.clone(),
            coverage: AttentionCoverage::Unavailable,
            reason: Some(AttentionCoverageReason::Capacity),
        }));
        coverage
    }

    /// How many sessions are watched, the limit, and how many running
    /// sessions the limit left unwatched.
    pub fn capacity(&self) -> AttentionCapacity {
        let state = self.shared.state.lock().expect("watchdog poisoned");
        AttentionCapacity {
            watched: state.sessions.len() as u64,
            limit: self.shared.config.capacity as u64,
            dropped: state.excess.len() as u64,
        }
    }

    /// Sets how one session is read. Takes effect within a second.
    pub fn set_watch(&self, session: &str, setting: WatchSetting) {
        let mut state = self.shared.state.lock().expect("watchdog poisoned");
        if setting == WatchSetting::Auto {
            state.settings.remove(session);
        } else {
            state.settings.insert(session.to_owned(), setting);
        }
    }

    /// Asks the runtime to look for `session` now rather than at the next
    /// scan.
    pub fn notify_created(&self, session: &str) {
        let _ = self.wake.send(session.to_owned());
    }

    /// Running sessions at the last scan, watched or not.
    pub fn running(&self) -> usize {
        let state = self.shared.state.lock().expect("watchdog poisoned");
        state.sessions.len() + state.excess.len()
    }

    fn scan_loop(&self, woken: mpsc::Receiver<String>) {
        let interval = self.shared.config.scan_interval;
        loop {
            if self.stopping.load(Ordering::Acquire) {
                return;
            }
            self.scan();
            match woken.recv_timeout(interval) {
                Ok(_) => {
                    // Coalesce a burst of notices into one scan.
                    while woken.try_recv().is_ok() {}
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Re-reads the session list and adjusts what is watched.
    fn scan(&self) {
        let home = &self.shared.config.home;
        let ids = home.session_ids().unwrap_or_default();
        let (watched, finished): (HashMap<String, u64>, HashSet<String>) = {
            let state = self.shared.state.lock().expect("watchdog poisoned");
            (
                state
                    .sessions
                    .iter()
                    .map(|(id, slot)| (id.clone(), slot.view.activity))
                    .collect(),
                state.finished.clone(),
            )
        };
        let mut running: Vec<(String, u64, Option<Target>)> = Vec::new();
        for id in ids {
            let session = id.as_str().to_owned();
            if finished.contains(&session) {
                continue;
            }
            if let Some(activity) = watched.get(&session) {
                running.push((session, *activity, None));
                continue;
            }
            if let Some((activity, target)) = self.probe(&id) {
                running.push((session, activity, Some(target)));
            }
        }
        // Most recently active first; ties by id so the order is stable.
        running.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let capacity = self.shared.config.capacity;
        let keep: HashSet<String> = running
            .iter()
            .take(capacity)
            .map(|(session, ..)| session.clone())
            .collect();
        let mut state = self.shared.state.lock().expect("watchdog poisoned");
        for (session, slot) in &state.sessions {
            if !keep.contains(session) && watched.contains_key(session) {
                slot.stop.request(UnwatchReason::Capacity);
            }
        }
        state.excess = running
            .iter()
            .skip(capacity)
            .map(|(session, ..)| session.clone())
            .collect();
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        for (session, activity, target) in running.into_iter().take(capacity) {
            let Some(target) = target else { continue };
            if state.sessions.contains_key(&session) {
                continue;
            }
            let stop = Arc::new(StopSignal::default());
            state.sessions.insert(
                session.clone(),
                Slot {
                    view: SessionView {
                        session: session.clone(),
                        coverage: SessionCoverage::new(AttentionCoverage::Unavailable, None),
                        observation: AttentionObservation::Live,
                        evidence: Vec::new(),
                        phase: None,
                        agent: None,
                        agent_from_foreground: false,
                        activity,
                    },
                    stop: stop.clone(),
                },
            );
            let shared = self.shared.clone();
            let spawned = std::thread::Builder::new()
                .name("latch-watchdog-session".into())
                .stack_size(WORKER_STACK)
                .spawn(move || session::run(shared, stop, target));
            match spawned {
                Ok(worker) => state.workers.push(worker),
                Err(_) => {
                    state.sessions.remove(&session);
                }
            }
        }
        state.workers.retain(|worker| !worker.is_finished());
    }

    /// A session not yet watched: running, and when it was last active.
    fn probe(&self, id: &SessionId) -> Option<(u64, Target)> {
        let paths = self.shared.config.home.session(id);
        let record = latchd::paths::KernelRecord::read(paths.dir()).ok()??;
        if record.kernel != latchd::paths::KERNEL_NAME {
            return None;
        }
        if matches!(crate::engine::retained_exit(&paths), Ok(Some(_))) {
            return None;
        }
        let mut kernel = PassiveKernel::new(&record.socket, self.shared.config.request_timeout);
        let stat = kernel.stat().ok()?;
        if stat.state != latchd::protocol::State::Running {
            return None;
        }
        let harness = crate::session::meta::read(&paths)
            .ok()
            .and_then(|meta| meta.harness);
        Some((
            stat.activity,
            Target {
                session: id.as_str().to_owned(),
                paths,
                socket: record.socket,
                harness,
            },
        ))
    }
}

fn sorted_views(state: &State) -> Vec<SessionView> {
    let mut views: Vec<_> = state
        .sessions
        .values()
        .map(|slot| slot.view.clone())
        .collect();
    views.sort_by(|a, b| {
        b.activity
            .cmp(&a.activity)
            .then_with(|| a.session.cmp(&b.session))
    });
    views
}

/// Receives notices, one per datagram: a session id when `latch` created
/// the session, or `stop <id>` when Latch is about to stop it. The id only
/// says where to look; nothing is trusted until the session's own kernel
/// answers, and a stop notice only marks the next exit as intentional.
fn listen(
    socket: UnixDatagram,
    wake: mpsc::Sender<String>,
    stopping: Arc<AtomicBool>,
    shared: Arc<Shared>,
) {
    let _ = socket.set_read_timeout(Some(Duration::from_secs(1)));
    let mut buffer = [0u8; 128];
    while !stopping.load(Ordering::Acquire) {
        let Ok(length) = socket.recv(&mut buffer) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&buffer[..length]) else {
            continue;
        };
        if let Some(stopped) = text.trim().strip_prefix(super::owner::STOP_NOTICE_PREFIX) {
            if let Ok(id) = SessionId::parse(stopped) {
                shared.emit(id.as_str(), WatchChange::StopRequested);
            }
            continue;
        }
        if let Ok(id) = SessionId::parse(text.trim()) {
            if wake.send(id.as_str().to_owned()).is_err() {
                return;
            }
        }
    }
}

/// Where the owner listens for creation notices.
pub(crate) fn creation_socket(home: &LatchHome) -> PathBuf {
    super::owner::watchdog_dir(home).join("owner.sock")
}

/// Whether any session under `home` is running, probed passively and cheaply:
/// a latchd kernel record, no retained exit, and a `Stat` answered as
/// running. Looks at no more than `limit` sessions and stops at the first
/// running one.
pub(crate) fn any_session_running(home: &LatchHome, limit: usize) -> bool {
    let Ok(ids) = home.session_ids() else {
        return false;
    };
    ids.iter().take(limit).any(|id| {
        let paths = home.session(id);
        let Ok(Some(record)) = latchd::paths::KernelRecord::read(paths.dir()) else {
            return false;
        };
        if record.kernel != latchd::paths::KERNEL_NAME
            || matches!(crate::engine::retained_exit(&paths), Ok(Some(_)))
        {
            return false;
        }
        PassiveKernel::new(&record.socket, REQUEST_TIMEOUT)
            .stat()
            .is_ok_and(|stat| stat.state == latchd::protocol::State::Running)
    })
}
