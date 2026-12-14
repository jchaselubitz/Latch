//! Runs the incident engine in the gateway owner: feeds it the watchdog's
//! observation stream, recovers from a lagging receiver by re-reading the
//! runtime's snapshot, and ticks its timers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::sync::broadcast::{self, error::TryRecvError};

use super::clock::{Clock, SystemClock};
use super::config::{EngineConfig, WatchdogMode};
use super::contract::{
    AttentionActorKind, AttentionCursor, AttentionDestination, AttentionEvent,
    AttentionEventsResponse, AttentionHistory, AttentionIncident, AttentionList, AttentionNoteCode,
    AttentionPreferences,
};
use super::engine::{
    AttentionAlert, Engine, EngineError, ListFilter, ObservationSource, StoreStats,
};
use super::store::attention_dir;
use crate::session::paths::LatchHome;
use crate::watchdog::WatchEvent;

/// How often the engine's timers are advanced.
pub const TICK_INTERVAL: Duration = Duration::from_millis(500);
/// How long the driver sleeps when no event is waiting.
const IDLE_SLEEP: Duration = Duration::from_millis(50);

/// A shared handle to the owner's incident engine: the read and write API
/// the query routes, the CLI, push and subscriptions use. Cheap to clone.
#[derive(Clone)]
pub struct Attention {
    engine: Arc<Mutex<Engine>>,
}

impl Attention {
    /// Wraps an engine.
    pub fn new(engine: Engine) -> Self {
        Self {
            engine: Arc::new(Mutex::new(engine)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Engine> {
        // A panic inside the engine leaves the store as last committed;
        // carrying on with that state is safe.
        self.engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Runs `f` with the engine locked.
    pub fn with<R>(&self, f: impl FnOnce(&mut Engine) -> R) -> R {
        f(&mut self.lock())
    }

    /// The configured mode.
    pub fn mode(&self) -> WatchdogMode {
        self.lock().mode()
    }

    /// See [`Engine::list`].
    pub fn list(&self, filter: &ListFilter) -> AttentionList {
        self.lock().list(filter)
    }

    /// See [`Engine::get`].
    pub fn get(&self, incident_id: &str) -> Option<AttentionIncident> {
        self.lock().get(incident_id)
    }

    /// See [`Engine::history`].
    pub fn history(
        &self,
        page: Option<&str>,
        limit: usize,
    ) -> Result<AttentionHistory, EngineError> {
        self.lock().history(page, limit)
    }

    /// See [`Engine::events_after`].
    pub fn events_after(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AttentionEventsResponse, EngineError> {
        self.lock().events_after(cursor, limit)
    }

    /// See [`Engine::subscribe_events`].
    pub fn subscribe_events(&self) -> broadcast::Receiver<AttentionEvent> {
        self.lock().subscribe_events()
    }

    /// See [`Engine::subscribe_alerts`].
    pub fn subscribe_alerts(&self) -> broadcast::Receiver<AttentionAlert> {
        self.lock().subscribe_alerts()
    }

    /// See [`Engine::stats`].
    pub fn stats(&self) -> StoreStats {
        self.lock().stats()
    }

    /// See [`Engine::preferences`].
    pub fn preferences(&self) -> AttentionPreferences {
        self.lock().preferences()
    }

    /// See [`Engine::set_preferences`].
    pub fn set_preferences(
        &self,
        preferences: AttentionPreferences,
    ) -> Result<AttentionPreferences, EngineError> {
        self.lock().set_preferences(preferences)
    }

    /// See [`Engine::acknowledge`].
    pub fn acknowledge(
        &self,
        incident_id: &str,
        actor_kind: AttentionActorKind,
        actor_ref: &str,
        note: Option<AttentionNoteCode>,
    ) -> Result<AttentionIncident, EngineError> {
        self.lock()
            .acknowledge(incident_id, actor_kind, actor_ref, note)
    }

    /// See [`Engine::clear_history`].
    pub fn clear_history(&self) -> Result<(), EngineError> {
        self.lock().clear_history()
    }

    /// See [`Engine::clear_all`].
    pub fn clear_all(&self) -> Result<(), EngineError> {
        self.lock().clear_all()
    }

    /// See [`Engine::destinations`].
    pub fn destinations(&self) -> Vec<AttentionDestination> {
        self.lock().destinations()
    }

    /// See [`Engine::put_destination`].
    pub fn put_destination(&self, destination: AttentionDestination) -> Result<(), EngineError> {
        self.lock().put_destination(destination)
    }

    /// See [`Engine::remove_destination`].
    pub fn remove_destination(&self, destination_id: &str) -> Result<(), EngineError> {
        self.lock().remove_destination(destination_id)
    }

    /// See [`Engine::outbox_cursor`].
    pub fn outbox_cursor(&self, destination_id: &str) -> Option<AttentionCursor> {
        self.lock().outbox_cursor(destination_id)
    }

    /// See [`Engine::set_outbox_cursor`].
    pub fn set_outbox_cursor(&self, destination_id: &str, cursor: &str) -> Result<(), EngineError> {
        self.lock().set_outbox_cursor(destination_id, cursor)
    }
}

/// Feeds one engine from one observation source.
pub struct Driver {
    attention: Attention,
    source: Arc<dyn ObservationSource>,
    receiver: broadcast::Receiver<WatchEvent>,
    resyncs: u64,
}

impl Driver {
    /// Subscribes to `source` and hands the engine the runtime's snapshot:
    /// incidents found open in the store are rechecked, not re-announced.
    pub fn new(attention: Attention, source: Arc<dyn ObservationSource>) -> Self {
        let (receiver, views, _) = source.subscribe();
        attention.with(|engine| engine.start_from(&views));
        Self {
            attention,
            source,
            receiver,
            resyncs: 0,
        }
    }

    /// The engine handle.
    pub fn attention(&self) -> &Attention {
        &self.attention
    }

    /// How many times a lag forced a resync from the runtime's snapshot.
    pub fn resyncs(&self) -> u64 {
        self.resyncs
    }

    /// Applies every event waiting now. A receiver that lagged lost events:
    /// it subscribes again and takes the runtime's snapshot as the truth.
    /// Returns how many events were applied, or `None` once the stream
    /// closed.
    pub fn pump(&mut self) -> Option<usize> {
        let mut applied = 0;
        loop {
            match self.receiver.try_recv() {
                Ok(event) => {
                    self.attention.with(|engine| engine.apply(&event));
                    applied += 1;
                }
                Err(TryRecvError::Lagged(_)) => {
                    let (receiver, views, _) = self.source.subscribe();
                    self.receiver = receiver;
                    let running = self.source.coverage();
                    self.attention
                        .with(|engine| engine.resync(&views, &running));
                    self.resyncs += 1;
                }
                Err(TryRecvError::Empty) => return Some(applied),
                Err(TryRecvError::Closed) => return None,
            }
        }
    }

    /// Advances the engine's timers.
    pub fn tick(&self) {
        self.attention.with(Engine::tick);
    }
}

/// The incident engine running on its own thread in the gateway owner.
/// Dropping it stops the thread.
pub struct Running {
    attention: Attention,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Running {
    /// The engine handle.
    pub fn attention(&self) -> Attention {
        self.attention.clone()
    }

    /// Stops the driver thread and waits for it.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Starts the engine for `home` in the owner process, reading the mode from
/// `~/.latch/config.toml`. Returns `None` in mode `off`, having created and
/// written nothing.
pub fn start(
    home: &LatchHome,
    source: Arc<dyn ObservationSource>,
) -> std::io::Result<Option<Running>> {
    let config = EngineConfig {
        mode: WatchdogMode::read(home),
        log: true,
        ..EngineConfig::default()
    };
    if !config.mode.records() {
        return Ok(None);
    }
    start_in(&attention_dir(home), config, Arc::new(SystemClock), source).map(Some)
}

/// Starts the engine on the store in `dir` with an explicit configuration
/// and clock.
pub fn start_in(
    dir: &std::path::Path,
    config: EngineConfig,
    clock: Arc<dyn Clock>,
    source: Arc<dyn ObservationSource>,
) -> std::io::Result<Running> {
    if !config.mode.records() {
        return Err(std::io::Error::other("the watchdog is off"));
    }
    let engine = Engine::open(dir, config, clock, Some(source.clone()))?;
    let attention = Attention::new(engine);
    let mut driver = Driver::new(attention.clone(), source);
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let thread = std::thread::Builder::new()
        .name("latch-attention".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut next_tick = Instant::now();
            while !stopping.load(Ordering::Acquire) {
                let Some(applied) = driver.pump() else {
                    return;
                };
                if Instant::now() >= next_tick {
                    driver.tick();
                    next_tick = Instant::now() + TICK_INTERVAL;
                }
                if applied == 0 {
                    std::thread::sleep(IDLE_SLEEP);
                }
            }
        })?;
    Ok(Running {
        attention,
        stop,
        thread: Some(thread),
    })
}
