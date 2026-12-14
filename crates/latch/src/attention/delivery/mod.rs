//! Durable delivery of the attention journal to subscribed destinations.
//!
//! Runs in the gateway owner next to the incident engine. Each `webhook`
//! destination gets one independent task ([`Worker`]) and one outbox (the
//! engine's `outbox/<destinationId>.json` cursor). A task never holds the
//! engine lock across a network wait, so a slow or failing destination
//! delays neither another destination nor the detector.
//!
//! One step of a task:
//! 1. read the destination record; stop when it is gone or revoked, idle
//!    while it is paused or the watchdog is not `on` (`shadow` notifies
//!    nobody);
//! 2. read the journal after the destination's cursor and pick the next
//!    event to send ([`plan`]): filters and the `observeIncidents` grant, no
//!    revision it already has, the incident's *current* state rechecked (a
//!    pending `opened`/`updated` of an incident that has since resolved is
//!    replaced by its single `resolved`, or everything is dropped if the
//!    destination was never told about it), and consecutive `updated`
//!    events of one incident coalesced to the latest;
//! 3. respect the per-destination rate (60 a minute);
//! 4. send, signed; on success advance the cursor, on failure retry after
//!    1 s, 5 s, 30 s, 2 min, then every 10 min, and mark the destination
//!    `failing` after 20 attempts or 24 hours. A `failing` destination keeps
//!    being retried every 10 minutes and returns to `active` on success.
//!
//! A cursor the journal can no longer serve (cleared, or pruned past the
//! 5,000-event cap) is answered with a gap snapshot of the destination's
//! open incidents, then delivery resumes after it.
//!
//! An `mcp_events` destination is delivered the same way, through the same
//! worker, outbox and retry schedule, but only while it holds a live MCP
//! Events subscription ([`mcp_events`]): each body is the MCP Events
//! envelope with the event in `data`, sent to the callback the assistant
//! gave with `X-MCP-Subscription-Id`. A subscription whose refresh deadline
//! passes is marked `lapsed` and delivery stops; a callback answering `410`
//! marks it `gone`. Either way the outbox cursor stays where it was, so when
//! the assistant subscribes again the events it missed are sent, minus
//! those the current-state recheck makes stale. A `413` is never retried.
//! `local_stream` destinations are read, not pushed (see [`stream_read`]).

pub mod files;
pub mod mcp_events;
pub mod plan;
pub mod webhook;

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::task::JoinHandle;

use self::files::{McpSubscription, Progress, SubscriptionStatus, WebhookConfig};
use self::webhook::{HttpTransport, Outgoing, Resolver, SendFailure, SystemResolver};
use super::clock::{rfc3339, Clock};
use super::contract::{
    AttentionCategory, AttentionDeliveryFailure, AttentionDeliveryOutcome, AttentionDeliveryStage,
    AttentionDestination, AttentionDestinationKind, AttentionDestinationState, AttentionEvent,
    AttentionEventType, AttentionEventsResponse, AttentionGapReason, AttentionLastDelivery,
    AttentionStatus, AttentionSummaryCode, AttentionUrgency, ATTENTION_EVENT_SCHEMA,
};
use super::driver::Attention;
use super::store::parse_cursor;

/// Timing and bounds of delivery (plan §6 and §8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryConfig {
    /// Waits after the 1st, 2nd, ... failed attempt; the last repeats.
    pub backoff: Vec<Duration>,
    /// Failed attempts in a row that make a destination `failing`.
    pub failing_after_attempts: u32,
    /// Time since the first failure in a row that makes it `failing`.
    pub failing_after: Duration,
    /// Events sent per destination per minute.
    pub rate_per_minute: usize,
    /// One request's timeout, connection included.
    pub send_timeout: Duration,
    /// Journal events read per step.
    pub batch: usize,
    /// How often an idle task looks again without a wake-up.
    pub idle_poll: Duration,
    /// Write one line per delivery outcome to stderr (ids and classes only).
    pub log: bool,
}

impl Default for DeliveryConfig {
    fn default() -> Self {
        Self {
            backoff: [1, 5, 30, 120, 600]
                .into_iter()
                .map(Duration::from_secs)
                .collect(),
            failing_after_attempts: 20,
            failing_after: Duration::from_secs(24 * 3600),
            rate_per_minute: 60,
            send_timeout: Duration::from_secs(10),
            batch: 100,
            idle_poll: Duration::from_secs(1),
            log: false,
        }
    }
}

/// Random bytes from the kernel.
pub(crate) fn random_bytes(count: usize) -> std::io::Result<Vec<u8>> {
    let mut buffer = vec![0u8; count];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buffer)?;
    Ok(buffer)
}

/// What one [`Worker::step`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Sent one request and it was accepted. The `webhook-id`.
    Delivered(String),
    /// Sent one request and it failed; the next attempt is due at the
    /// instant given (Unix ms).
    Failed(AttentionDeliveryFailure, u64),
    /// Nothing is due before this instant (Unix ms): a backoff or the rate.
    WaitUntil(u64),
    /// Nothing to send now.
    Idle,
    /// The destination is gone, revoked, not a webhook or `mcp_events`
    /// destination, has no configuration, or (for `mcp_events`) has no live
    /// subscription: the task ends.
    Stopped,
}

/// Where one step sends.
struct Target {
    config: WebhookConfig,
    /// The MCP Events subscription, for an `mcp_events` destination.
    subscription: Option<McpSubscription>,
}

/// One item to send.
struct Item {
    /// `webhook-id`.
    id: String,
    /// The JSON body.
    body: Vec<u8>,
    /// The cursor to store once it is accepted.
    through: String,
    /// The event, or `None` for a snapshot.
    event: Option<AttentionEvent>,
    /// For a snapshot: the incidents it told, with their revisions.
    told: Vec<(String, u64)>,
    /// Store epoch at the time.
    epoch: String,
}

/// The delivery task of one webhook destination.
pub struct Worker {
    id: String,
    attention: Attention,
    store: PathBuf,
    clock: Arc<dyn Clock>,
    config: Arc<DeliveryConfig>,
    transport: HttpTransport,
    progress: Progress,
    window: VecDeque<u64>,
}

impl Worker {
    /// A task for destination `id`, resuming from its stored progress.
    pub fn new(
        id: &str,
        attention: Attention,
        clock: Arc<dyn Clock>,
        config: Arc<DeliveryConfig>,
        resolver: Arc<dyn Resolver>,
    ) -> Self {
        let store = attention.with(|engine| engine.dir().to_owned());
        let progress = files::read_progress(&store, id);
        Self {
            id: id.to_owned(),
            transport: HttpTransport::new(config.send_timeout, resolver),
            attention,
            store,
            clock,
            config,
            progress,
            window: VecDeque::new(),
        }
    }

    /// The stored retry schedule and delivery memory.
    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    fn log(&self, message: std::fmt::Arguments<'_>) {
        if self.config.log {
            let _ = writeln!(
                std::io::stderr(),
                "latch attention: delivery {}: {message}",
                self.id
            );
        }
    }

    fn record(&self) -> Option<AttentionDestination> {
        self.attention
            .destinations()
            .into_iter()
            .find(|destination| destination.destination_id == self.id)
    }

    /// Does at most one send.
    pub async fn step(&mut self) -> Step {
        let Some(destination) = self.record() else {
            return Step::Stopped;
        };
        if !matches!(
            destination.kind,
            AttentionDestinationKind::Webhook | AttentionDestinationKind::McpEvents
        ) {
            return Step::Stopped;
        }
        match destination.state {
            AttentionDestinationState::Revoked => return Step::Stopped,
            AttentionDestinationState::Paused => return Step::Idle,
            _ => {}
        }
        let now = self.clock.now_ms();
        let target = match self.target(&destination, now) {
            Ok(target) => target,
            Err(step) => return step,
        };
        if !self.attention.mode().notifies() {
            return Step::Idle;
        }
        if self.progress.next_attempt_ms.is_some()
            && files::read_progress(&self.store, &self.id)
                .next_attempt_ms
                .is_none()
        {
            // A person resumed the destination: retry now.
            self.progress.next_attempt_ms = None;
        }
        if let Some(at) = self.progress.next_attempt_ms {
            if now < at {
                return Step::WaitUntil(at);
            }
        }
        let sees = match &target.subscription {
            Some(subscription) => mcp_events::narrow(&destination, &subscription.arguments),
            None => destination,
        };
        let Some(item) = self.next_item(&sees) else {
            return Step::Idle;
        };
        while self.window.front().is_some_and(|sent| sent + 60_000 <= now) {
            self.window.pop_front();
        }
        if self.window.len() >= self.config.rate_per_minute {
            return Step::WaitUntil(self.window.front().copied().unwrap_or(now) + 60_000);
        }
        let outgoing = Outgoing {
            id: item.id.clone(),
            timestamp: now / 1000,
            body: match &target.subscription {
                Some(_) => {
                    let data: serde_json::Value =
                        serde_json::from_slice(&item.body).unwrap_or_default();
                    let at = item
                        .event
                        .as_ref()
                        .map(|event| event.emitted_at.clone())
                        .unwrap_or_else(|| rfc3339(now));
                    mcp_events::envelope(&item.id, &at, &data)
                }
                None => item.body.clone(),
            },
            subscription_id: target
                .subscription
                .as_ref()
                .map(|subscription| subscription.id.clone()),
        };
        let result = self.transport.send(&target.config, &outgoing).await;
        let now = self.clock.now_ms();
        match result {
            Ok(_) => {
                self.window.push_back(now);
                self.succeeded(&item, now);
                Step::Delivered(item.id)
            }
            Err(failure) => {
                let mcp = target.subscription.is_some();
                if mcp && failure.http_status() == Some(410) {
                    // The assistant dropped the subscription: never retried.
                    self.record_failure(&item, failure.class, now);
                    self.end_subscription(SubscriptionStatus::Gone, now);
                    return Step::Stopped;
                }
                if failure.class == AttentionDeliveryFailure::PayloadTooLarge
                    && (failure.reason.starts_with("body") || mcp)
                {
                    // Our own bound, or a receiver that will never take it
                    // (MCP Events: 413 is not retried). Step over it.
                    self.skip_oversized(&item, now);
                    return Step::Failed(failure.class, now);
                }
                let next = self.failed(&item, &failure, now);
                Step::Failed(failure.class, next)
            }
        }
    }

    /// The configuration to send with, or the step to return instead.
    fn target(&mut self, destination: &AttentionDestination, now: u64) -> Result<Target, Step> {
        if destination.kind == AttentionDestinationKind::Webhook {
            return match files::read_webhook(&self.store, &self.id) {
                Ok(Some(config)) => Ok(Target {
                    config,
                    subscription: None,
                }),
                _ => {
                    self.log(format_args!("no webhook configuration; stopped"));
                    Err(Step::Stopped)
                }
            };
        }
        let Ok(Some(subscription)) = files::read_subscription(&self.store, &self.id) else {
            return Err(Step::Stopped);
        };
        if subscription.status != SubscriptionStatus::Active {
            return Err(Step::Stopped);
        }
        if !subscription.live(now) {
            // Not refreshed in time: stop, keep the cursor for a new one.
            self.end_subscription(SubscriptionStatus::Lapsed, now);
            return Err(Step::Stopped);
        }
        Ok(Target {
            config: subscription.webhook(),
            subscription: Some(subscription),
        })
    }

    /// Ends the current MCP Events subscription, wiping its URL and secret.
    fn end_subscription(&self, status: SubscriptionStatus, now: u64) {
        if let Ok(Some(mut subscription)) = files::read_subscription(&self.store, &self.id) {
            if subscription.status == SubscriptionStatus::Active {
                subscription.end(status, now);
                let _ = files::write_subscription(&self.store, &self.id, &subscription);
                self.log(format_args!(
                    "subscription {} {}",
                    subscription.id,
                    match status {
                        SubscriptionStatus::Lapsed => "lapsed: not refreshed before its deadline",
                        SubscriptionStatus::Gone => "gone: the callback answered 410",
                        _ => "ended",
                    }
                ));
            }
        }
    }

    fn record_failure(&self, item: &Item, failure: AttentionDeliveryFailure, now: u64) {
        let id = self.id.clone();
        self.attention.with(|engine| {
            update_record(engine, &id, |destination| {
                destination.last_delivery = Some(AttentionLastDelivery {
                    event_id: item.id.clone(),
                    at: rfc3339(now),
                    outcome: AttentionDeliveryOutcome::Failed,
                    stage: None,
                    failure: Some(failure),
                });
            })
        });
    }

    /// Picks the next item, advancing the cursor over everything skipped.
    fn next_item(&mut self, destination: &AttentionDestination) -> Option<Item> {
        let batch = self.config.batch.max(1);
        let id = self.id.clone();
        let progress = &mut self.progress;
        let store = &self.store;
        self.attention.with(|engine| loop {
            let epoch = engine.stats().epoch;
            if progress.epoch != epoch && !progress.epoch.is_empty() {
                // Another epoch: nothing this destination was told holds.
                progress.sent.clear();
            }
            let response = match engine.outbox_cursor(&id) {
                None => {
                    let reason = if progress.epoch.is_empty() || progress.epoch == epoch {
                        AttentionGapReason::CursorExpired
                    } else {
                        AttentionGapReason::EpochChanged
                    };
                    AttentionEventsResponse::GapSnapshot(engine.snapshot(reason))
                }
                Some(cursor) => engine.events_after(Some(&cursor), batch).ok()?,
            };
            match response {
                AttentionEventsResponse::GapSnapshot(gap) => {
                    if destination.filters.event_types.is_empty()
                        || !destination.grants.observe_incidents
                    {
                        // Nothing would be sent: just resume after it.
                        engine.set_outbox_cursor(&id, &gap.snapshot.as_of).ok()?;
                        progress.epoch = epoch.clone();
                        progress.sent.clear();
                        let _ = files::write_progress(store, &id, progress);
                        continue;
                    }
                    let gap = plan::filter_snapshot(destination, gap);
                    let through = gap.snapshot.as_of.clone();
                    let body = serde_json::to_vec(&gap).ok()?;
                    return Some(Item {
                        id: format!("evt_gap_{}", through.replace(':', "_")),
                        body,
                        told: gap
                            .snapshot
                            .incidents
                            .iter()
                            .map(|incident| (incident.incident_id.clone(), incident.revision))
                            .collect(),
                        through,
                        event: None,
                        epoch,
                    });
                }
                AttentionEventsResponse::EventsPage(page) => {
                    if progress.epoch != epoch {
                        progress.epoch = epoch.clone();
                        let _ = files::write_progress(store, &id, progress);
                    }
                    let is_open = |incident: &str| {
                        engine
                            .get(incident)
                            .is_some_and(|known| known.status == AttentionStatus::Open)
                    };
                    match plan::first(destination, progress, &page.events, &is_open) {
                        Some(index) => {
                            let event = page.events[index].clone();
                            return Some(Item {
                                id: event.event_id.clone(),
                                body: serde_json::to_vec(&event).ok()?,
                                through: event.cursor.clone(),
                                event: Some(event),
                                told: Vec::new(),
                                epoch,
                            });
                        }
                        None => {
                            let full = page.events.len() >= batch;
                            let moved = engine.outbox_cursor(&id).as_deref() != Some(&page.cursor);
                            if moved {
                                // Skipped resolutions end what was told.
                                for event in &page.events {
                                    if event.event_type == AttentionEventType::Resolved {
                                        progress.sent.remove(&event.incident_id);
                                    }
                                }
                                engine.set_outbox_cursor(&id, &page.cursor).ok()?;
                                let _ = files::write_progress(store, &id, progress);
                            }
                            if !full || !moved {
                                return None;
                            }
                        }
                    }
                }
            }
        })
    }

    fn succeeded(&mut self, item: &Item, now: u64) {
        match &item.event {
            Some(event) => plan::record_sent(&mut self.progress, event),
            None => {
                self.progress.sent = item.told.iter().cloned().collect();
            }
        }
        self.progress.epoch = item.epoch.clone();
        self.progress.attempts = 0;
        self.progress.first_failure_ms = None;
        self.progress.next_attempt_ms = None;
        let id = self.id.clone();
        let through = item.through.clone();
        let progress = &mut self.progress;
        let written = self.attention.with(|engine| {
            if progress.sent.len() > 1024 {
                progress.sent.retain(|incident, _| {
                    engine
                        .get(incident)
                        .is_some_and(|known| known.status == AttentionStatus::Open)
                });
            }
            // The cursor may be from an epoch a clear has since replaced:
            // then the next step starts from the snapshot.
            let _ = engine.set_outbox_cursor(&id, &through);
            update_record(engine, &id, |destination| {
                destination.failure_count = 0;
                destination.last_delivery = Some(AttentionLastDelivery {
                    event_id: item.id.clone(),
                    at: rfc3339(now),
                    outcome: AttentionDeliveryOutcome::Accepted,
                    stage: Some(AttentionDeliveryStage::TransportAccepted),
                    failure: None,
                });
                if destination.state == AttentionDestinationState::Failing {
                    destination.state = AttentionDestinationState::Active;
                }
            })
        });
        if written {
            let _ = files::write_progress(&self.store, &self.id, &self.progress);
            self.log(format_args!("delivered {}", item.id));
        }
    }

    fn failed(&mut self, item: &Item, failure: &SendFailure, now: u64) -> u64 {
        self.progress.attempts = self.progress.attempts.saturating_add(1);
        let first = *self.progress.first_failure_ms.get_or_insert(now);
        let schedule = &self.config.backoff;
        let delay = schedule
            .get(self.progress.attempts as usize - 1)
            .or(schedule.last())
            .copied()
            .unwrap_or(Duration::from_secs(600));
        let next = now + delay.as_millis() as u64;
        self.progress.next_attempt_ms = Some(next);
        let failing = self.progress.attempts >= self.config.failing_after_attempts
            || now.saturating_sub(first) >= self.config.failing_after.as_millis() as u64;
        let attempts = self.progress.attempts;
        let id = self.id.clone();
        let written = self.attention.with(|engine| {
            update_record(engine, &id, |destination| {
                destination.failure_count = u64::from(attempts);
                destination.last_delivery = Some(AttentionLastDelivery {
                    event_id: item.id.clone(),
                    at: rfc3339(now),
                    outcome: AttentionDeliveryOutcome::Failed,
                    stage: None,
                    failure: Some(failure.class),
                });
                if failing && destination.state == AttentionDestinationState::Active {
                    destination.state = AttentionDestinationState::Failing;
                }
            })
        });
        if written {
            let _ = files::write_progress(&self.store, &self.id, &self.progress);
            self.log(format_args!(
                "{} failed ({}), attempt {attempts}, next in {} s{}",
                item.id,
                failure.reason,
                delay.as_secs(),
                if failing { "; failing" } else { "" }
            ));
        }
        next
    }

    fn skip_oversized(&mut self, item: &Item, now: u64) {
        let id = self.id.clone();
        let through = item.through.clone();
        if item.event.is_none() {
            self.progress.sent.clear();
        }
        self.progress.attempts = 0;
        self.progress.first_failure_ms = None;
        self.progress.next_attempt_ms = None;
        self.attention.with(|engine| {
            let _ = engine.set_outbox_cursor(&id, &through);
        });
        self.record_failure(item, AttentionDeliveryFailure::PayloadTooLarge, now);
        let _ = files::write_progress(&self.store, &self.id, &self.progress);
        self.log(format_args!("{} too large; skipped", item.id));
    }
}

/// Changes a destination record unless it is gone or revoked. A state a
/// person set meanwhile (paused) is kept. Returns whether it was written.
fn update_record(
    engine: &mut super::Engine,
    id: &str,
    change: impl FnOnce(&mut AttentionDestination),
) -> bool {
    let Some(mut destination) = engine
        .destinations()
        .into_iter()
        .find(|destination| destination.destination_id == id)
    else {
        return false;
    };
    if destination.state == AttentionDestinationState::Revoked {
        return false;
    }
    change(&mut destination);
    engine.put_destination(destination).is_ok()
}

/// Runs one worker until its destination stops it.
async fn run_worker(mut worker: Worker, clock: Arc<dyn Clock>, poll: Duration, wake: Arc<Notify>) {
    let mut live = worker.attention.subscribe_events();
    loop {
        let wait = match worker.step().await {
            Step::Stopped => return,
            Step::Delivered(_) => continue,
            Step::Failed(_, at) | Step::WaitUntil(at) => {
                Duration::from_millis(at.saturating_sub(clock.now_ms()).max(1))
            }
            Step::Idle => poll,
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            received = live.recv() => {
                if matches!(received, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                    return;
                }
            }
            _ = wake.notified() => {}
        }
    }
}

/// A running worker and the signal that cuts its wait short.
type Task = (JoinHandle<()>, Arc<Notify>);

struct Inner {
    attention: Attention,
    clock: Arc<dyn Clock>,
    config: Arc<DeliveryConfig>,
    resolver: Arc<dyn Resolver>,
    tasks: Mutex<HashMap<String, Task>>,
    changed: Notify,
}

impl Inner {
    /// Starts a task for every deliverable webhook destination and ends the
    /// task of every destination that is paused, revoked or gone.
    fn sync(&self) {
        let destinations = self.attention.destinations();
        let store = self.attention.with(|engine| engine.dir().to_owned());
        let wants_task = |destination: &AttentionDestination| wants_task(&store, destination);
        let mut tasks = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        tasks.retain(|id, (task, _)| {
            let keep = !task.is_finished()
                && destinations.iter().any(|destination| {
                    destination.destination_id == *id && wants_task(destination)
                });
            if !keep {
                task.abort();
            }
            keep
        });
        for destination in destinations
            .iter()
            .filter(|destination| wants_task(destination))
        {
            if tasks.contains_key(&destination.destination_id) {
                continue;
            }
            let wake = Arc::new(Notify::new());
            let worker = Worker::new(
                &destination.destination_id,
                self.attention.clone(),
                self.clock.clone(),
                self.config.clone(),
                self.resolver.clone(),
            );
            let task = tokio::spawn(run_worker(
                worker,
                self.clock.clone(),
                self.config.idle_poll,
                wake.clone(),
            ));
            tasks.insert(destination.destination_id.clone(), (task, wake));
        }
    }

    fn abort_all(&self) {
        let mut tasks = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (_, (task, _)) in tasks.drain() {
            task.abort();
        }
    }
}

fn wants_task(store: &Path, destination: &AttentionDestination) -> bool {
    let deliverable = matches!(
        destination.state,
        AttentionDestinationState::Active | AttentionDestinationState::Failing
    );
    match destination.kind {
        AttentionDestinationKind::Webhook => deliverable,
        // A subscription past its deadline still gets a task: its first
        // step marks it lapsed and ends.
        AttentionDestinationKind::McpEvents => {
            deliverable
                && files::read_subscription(store, &destination.destination_id)
                    .ok()
                    .flatten()
                    .is_some_and(|subscription| subscription.status == SubscriptionStatus::Active)
        }
        _ => false,
    }
}

/// A handle on the running delivery engine. Cheap to clone.
#[derive(Clone)]
pub struct Handle {
    inner: Arc<Inner>,
}

impl Handle {
    /// Says a destination record changed: tasks of paused, revoked or
    /// removed destinations end at once (an in-flight request is
    /// abandoned), new ones start.
    pub fn changed(&self) {
        self.inner.sync();
        self.inner.changed.notify_one();
        let tasks = self
            .inner
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (_, wake) in tasks.values() {
            wake.notify_one();
        }
    }

    /// Destinations that have a running task.
    pub fn running(&self) -> Vec<String> {
        let tasks = self
            .inner
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut ids: Vec<String> = tasks
            .iter()
            .filter(|(_, (task, _))| !task.is_finished())
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }
}

/// The delivery engine running in the owner. Dropping it ends every task.
pub struct Running {
    handle: Handle,
    supervisor: JoinHandle<()>,
}

impl Running {
    /// The handle.
    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.supervisor.abort();
        self.handle.inner.abort_all();
    }
}

/// Starts delivery for the engine behind `attention` with the system clock
/// and resolver. Must run inside a tokio runtime.
pub fn start(attention: Attention) -> Running {
    start_with(
        attention,
        Arc::new(super::SystemClock),
        DeliveryConfig {
            log: true,
            ..DeliveryConfig::default()
        },
        Arc::new(SystemResolver),
    )
}

/// Starts delivery with an explicit clock, configuration and resolver.
pub fn start_with(
    attention: Attention,
    clock: Arc<dyn Clock>,
    config: DeliveryConfig,
    resolver: Arc<dyn Resolver>,
) -> Running {
    let inner = Arc::new(Inner {
        attention,
        clock,
        config: Arc::new(config),
        resolver,
        tasks: Mutex::new(HashMap::new()),
        changed: Notify::new(),
    });
    let supervising = inner.clone();
    let supervisor = tokio::spawn(async move {
        loop {
            supervising.sync();
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                _ = supervising.changed.notified() => {}
            }
        }
    });
    Running {
        handle: Handle { inner },
        supervisor,
    }
}

/// The synthetic event `destinations test` sends: marked `synthetic`, with
/// an incident id no real incident has, and the session, category and
/// urgency the destination's filters name first.
pub fn synthetic_event(
    destination: &AttentionDestination,
    as_of: &str,
    now_ms: u64,
) -> std::io::Result<AttentionEvent> {
    let nonce = crate::hex::encode(&random_bytes(8)?);
    let filters = &destination.filters;
    let at = rfc3339(now_ms);
    Ok(AttentionEvent {
        schema: ATTENTION_EVENT_SCHEMA.to_owned(),
        event_id: format!("evt_test_{nonce}"),
        event_type: filters
            .event_types
            .first()
            .copied()
            .unwrap_or(AttentionEventType::Opened),
        incident_id: format!("inc_test_{nonce}"),
        session_ref: filters
            .sessions
            .first()
            .cloned()
            .unwrap_or_else(|| "ses_test".to_owned()),
        revision: 1,
        occurred_at: at.clone(),
        emitted_at: at,
        category: filters
            .categories
            .first()
            .copied()
            .filter(|category| *category != AttentionCategory::Unknown)
            .unwrap_or(AttentionCategory::NeedsInput),
        urgency: filters
            .urgencies
            .first()
            .copied()
            .unwrap_or(AttentionUrgency::ActionRequired),
        human_action: true,
        summary: AttentionSummaryCode::WaitingForPermission,
        cursor: as_of.to_owned(),
        synthetic: Some(true),
    })
}

/// Sends `event` to a webhook destination, or to an `mcp_events`
/// destination's live subscription, once, now, outside its outbox and its
/// retry schedule. For `destinations test`.
pub async fn send_once(
    store: &Path,
    destination_id: &str,
    event: &AttentionEvent,
    clock: &dyn Clock,
    timeout: Duration,
    resolver: Arc<dyn Resolver>,
) -> Result<u16, SendFailure> {
    let body = serde_json::to_vec(event).map_err(|_| SendFailure {
        class: AttentionDeliveryFailure::PayloadTooLarge,
        reason: "body".to_owned(),
    })?;
    let now = clock.now_ms();
    let (config, body, subscription_id) = match files::read_subscription(store, destination_id) {
        Ok(Some(subscription)) => {
            // The caller checks the deadline against the store's clock.
            if subscription.status != SubscriptionStatus::Active || subscription.url.is_empty() {
                return Err(SendFailure {
                    class: AttentionDeliveryFailure::ConnectionFailed,
                    reason: "no live subscription".to_owned(),
                });
            }
            let data: serde_json::Value = serde_json::to_value(event).unwrap_or_default();
            (
                subscription.webhook(),
                mcp_events::envelope(&event.event_id, &event.emitted_at, &data),
                Some(subscription.id),
            )
        }
        _ => {
            let config: WebhookConfig = files::read_webhook(store, destination_id)
                .ok()
                .flatten()
                .ok_or_else(|| SendFailure {
                class: AttentionDeliveryFailure::ConnectionFailed,
                reason: "no webhook configuration".to_owned(),
            })?;
            (config, body, None)
        }
    };
    HttpTransport::new(timeout, resolver)
        .send(
            &config,
            &Outgoing {
                id: event.event_id.clone(),
                timestamp: now / 1000,
                body,
                subscription_id,
            },
        )
        .await
}

/// What a `local_stream` reader gets: the events `latch attention watch
/// --json` prints, cut to the destination's filters, from the cursor the
/// destination last acknowledged. `ack` stores a cursor the reader has
/// finished with; reading again without it repeats from the stored one
/// (at least once: readers deduplicate by `eventId`). A queued test event
/// comes first.
pub fn stream_read(
    attention: &Attention,
    destination: &AttentionDestination,
    ack: Option<&str>,
    limit: usize,
) -> Result<(Option<AttentionEvent>, AttentionEventsResponse), super::EngineError> {
    let id = &destination.destination_id;
    let store = attention.with(|engine| engine.dir().to_owned());
    let test = files::take_test_event(&store, id).ok().flatten();
    let response = attention.with(|engine| {
        if let Some(ack) = ack {
            let (epoch, _) = parse_cursor(ack).ok_or(super::EngineError::InvalidCursor)?;
            // An acknowledgement from before a clear is simply stale.
            if epoch == engine.stats().epoch {
                engine.set_outbox_cursor(id, ack)?;
            }
        }
        let response = match engine.outbox_cursor(id) {
            None => AttentionEventsResponse::GapSnapshot(
                engine.snapshot(AttentionGapReason::EpochChanged),
            ),
            Some(cursor) => engine.events_after(Some(&cursor), limit)?,
        };
        Ok::<_, super::EngineError>(match response {
            AttentionEventsResponse::GapSnapshot(gap) => {
                AttentionEventsResponse::GapSnapshot(plan::filter_snapshot(destination, gap))
            }
            AttentionEventsResponse::EventsPage(mut page) => {
                page.events
                    .retain(|event| plan::event_matches(destination, event));
                AttentionEventsResponse::EventsPage(page)
            }
        })
    })?;
    Ok((test, response))
}
