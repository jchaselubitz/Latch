//! Host-local, bounded Conversation Hub.
//!
//! This module intentionally exposes no wire protocol.  The gateway in Phase 4
//! subscribes to this actor boundary; every state change remains serialized here.
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::{
    ActionDescriptor, ApplyResult, Connector, ConnectorAction, ConversationCache, ConversationId,
    ConversationItem, ConversationItemId, ConversationPhase, ConversationSnapshot,
    ConversationState, Detection, GatewayLock, GenerationId, MutationEffect, ObservationWake,
    OperationEpoch, Ordinal, PollBudget, Projection, QueueDelivery, Revision,
};
use crate::cli::serve::routes::Grant;

pub const MAX_SUBSCRIBER_MESSAGES: usize = 128;
pub const MAX_SUBSCRIBER_BYTES: usize = 256 * 1024;
/// One aggregate budget vocabulary is used from wire validation through
/// fanout and persistence. Individual items fit comfortably in a transition
/// batch; snapshots/pages are byte-bounded rather than count-only.
pub const MAX_MESSAGE_TEXT_BYTES: usize = 16 * 1024;
pub const MAX_CONVERSATION_ITEM_BYTES: usize = 32 * 1024;
pub const MAX_CONVERSATION_BATCH_BYTES: usize = 256 * 1024;
pub const MAX_CONVERSATION_SNAPSHOT_BYTES: usize = 512 * 1024;
pub const MAX_OPERATION_RECORDS: usize = 512;
/// Live receipts retain their immutable prompt for recovery beyond a bounded
/// snapshot page. Reserve space for both those receipts and projected rows.
const MAX_RETAINED_ACTION_BYTES: usize = MAX_CONVERSATION_BATCH_BYTES / 2;
pub const OPERATION_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
/// The horizon inside which a client may automatically retry an operation id
/// (`OPERATION_RETENTION_SECONDS` on the wire). A record younger than this
/// must never be evicted silently: the id could then be replayed as new.
pub const CLIENT_RETRY_HORIZON: Duration = Duration::from_secs(10 * 60);
/// Retained mutation history a reconnecting subscriber can replay instead of
/// paying for a snapshot. Exceeding either bound downgrades resume to snapshot.
pub const MAX_RETAINED_MUTATIONS: usize = 512;
pub const MAX_RETAINED_BYTES: usize = 512 * 1024;
/// Snapshot page size served on subscribe, resync, and overflow recovery.
pub const SNAPSHOT_PAGE: usize = 100;
/// Compact-cache page size. Larger than a wire page so a warm restart keeps
/// enough scrollback to answer the first history request from memory.
const CACHE_PAGE: usize = 1000;

/// Why the Hub had to send a whole snapshot instead of resuming.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotCause {
    /// The subscriber supplied no usable resume position.
    Initial,
    /// The subscriber's generation is not the live one.
    Generation,
    /// Queued operations were minted against a replaced operation epoch.
    OperationEpoch,
    /// Retained history no longer covers the subscriber's revision, or its
    /// queue overflowed.
    Overflow,
}

/// A resolved, revisioned change that a subscriber can apply directly.
#[derive(Clone, Debug)]
pub struct RetainedMutation {
    pub generation: GenerationId,
    pub revision: Revision,
    pub effect: MutationEffect,
}

/// Position a client claims to already hold, from the upgrade URL or a
/// mid-connection `resume`.
#[derive(Clone, Debug, Default)]
pub struct ResumePosition {
    pub generation: Option<GenerationId>,
    pub after_revision: Option<Revision>,
    /// Checked only when the client actually holds queued operations.
    pub operation_epoch: Option<OperationEpoch>,
}

/// How much transcript a connection's first snapshot carries. It is chosen
/// once, at the upgrade, and never applies to a retained mutation replay, a
/// mid-connection resync, history pages, or later recovery snapshots.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InitialSnapshot {
    /// The newest bounded page of items, as every client has always received.
    #[default]
    Full,
    /// Authoritative generation, revision, operation epoch and state with no
    /// items, for clients that only reconcile operations and read readiness.
    /// The same atomic decision picks the snapshot's position, so it is
    /// exactly the position the full snapshot would have carried.
    StateOnly,
}

/// What the Hub decided to send first.
// Built once per subscription and consumed immediately, so boxing the
// snapshot would only add an allocation to the common path.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum SubscribeOutcome {
    Resumed(Vec<RetainedMutation>),
    Snapshot {
        snapshot: ConversationSnapshot,
        cause: SnapshotCause,
        /// True when items were left out by request rather than because the
        /// transcript is empty.
        items_omitted: bool,
    },
}

/// Builds the connector for one watched session. Keeping it behind a factory is
/// what stops the gateway from ever naming an agent.
pub type ConnectorFactory = Arc<dyn Fn(&ConversationId) -> Box<dyn Connector> + Send + Sync>;

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub enum OperationOutcome {
    Queued {
        correlation: Option<ConversationItemId>,
    },
    Started,
    Accepted {
        correlation: Option<ConversationItemId>,
    },
    Refused {
        reason: String,
    },
    Ambiguous,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperationRecord {
    pub id: String,
    pub epoch: OperationEpoch,
    pub at_ms: u64,
    pub outcome: OperationOutcome,
    #[serde(default)]
    pub action: Option<ConnectorAction>,
    #[serde(default)]
    pub reconciled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_delivery: Option<QueueDelivery>,
    /// Opaque device that submitted the operation. Only that device may reuse
    /// the id or read the outcome; a local (non-proxied) client records none.
    #[serde(default)]
    pub device: Option<String>,
    /// Digest of the exact action so a reused id with a different payload is
    /// a conflict rather than a silent replay of the first request.
    #[serde(default)]
    pub payload_digest: Option<String>,
    /// Admitted as an orchestrator's wake alert, not a person's message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wake: bool,
    /// The transcript row this became, kept for an alert and for a person's
    /// message that reads exactly like one, so reading the source again after
    /// a rebuild labels the row the same way. Any send has it when its row was
    /// observed before its outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_item_id: Option<ConversationItemId>,
}
#[derive(Clone, Debug)]
pub enum SubscriberEvent {
    Mutation(RetainedMutation),
    Snapshot(ConversationSnapshot, SnapshotCause),
    /// Tier-two overflow recovery: current state without an item page. It
    /// carries the live position so the client stays resumable.
    StateOnly {
        generation: GenerationId,
        revision: Revision,
        state: ConversationState,
    },
}

#[derive(Clone, Debug)]
struct Subscriber {
    grant: Grant,
    /// Opaque device identity proved by the loopback proxy, when remote.
    device: Option<String>,
    queue: VecDeque<SubscriberEvent>,
    bytes: usize,
    last_snapshot: Option<Instant>,
    overflowed: bool,
}
struct SessionActor {
    projection: Projection,
    observation_connector: Arc<Mutex<Box<dyn Connector>>>,
    action_connector: Option<Arc<Mutex<Box<dyn Connector>>>>,
    latest_connector_checkpoint: Vec<u8>,
    observation_needs_resync: bool,
    actions: Vec<ActionDescriptor>,
    cache: ConversationCache,
    subscribers: HashMap<u64, Subscriber>,
    operations: VecDeque<OperationRecord>,
    retained: VecDeque<RetainedMutation>,
    retained_bytes: usize,
    next_subscriber: u64,
    last_active: Instant,
    /// Set while one task owns this session's observation loop, so polling
    /// stays O(1) per session rather than per subscriber.
    observation: Option<Observation>,
}

impl SessionActor {
    fn add_subscriber(&mut self, grant: Grant, device: Option<String>) -> u64 {
        let key = self.next_subscriber;
        self.next_subscriber += 1;
        self.subscribers.insert(
            key,
            Subscriber {
                grant,
                device,
                queue: VecDeque::new(),
                bytes: 0,
                last_snapshot: None,
                overflowed: false,
            },
        );
        self.last_active = Instant::now();
        key
    }
}

struct Observation {
    wake: Arc<ObservationWake>,
    refresh_pending: bool,
}

/// One process-local Hub.  `Mutex` is used only to serialize state transitions;
/// callers must invoke `poll`/`apply` from bounded worker tasks in production.
#[derive(Clone)]
pub struct ConversationHub {
    inner: Arc<Mutex<HubInner>>,
    connector_factory: ConnectorFactory,
    _lock: Arc<GatewayLock>,
}
struct HubInner {
    root: PathBuf,
    sessions: HashMap<ConversationId, SessionActor>,
}

impl ConversationHub {
    /// A Hub whose every session stays pending, for tests of the Hub itself.
    #[cfg(test)]
    pub fn new(cache_root: impl Into<PathBuf>) -> Result<Self> {
        Self::with_connector_factory(
            cache_root,
            Arc::new(|_| Box::new(super::PendingConnector::new())),
        )
    }
    /// A Hub that builds each session's connector with `connector_factory`.
    pub fn with_connector_factory(
        cache_root: impl Into<PathBuf>,
        connector_factory: ConnectorFactory,
    ) -> Result<Self> {
        let root = cache_root.into();
        let lock = GatewayLock::acquire(&root)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(HubInner {
                root,
                sessions: HashMap::new(),
            })),
            connector_factory,
            _lock: Arc::new(lock),
        })
    }
    /// Starts (or reuses) the actor for a session using the configured factory.
    pub fn ensure_watched(&self, id: &ConversationId) -> Result<()> {
        if self
            .inner
            .lock()
            .expect("hub poisoned")
            .sessions
            .contains_key(id)
        {
            return Ok(());
        }
        let observation_connector = (self.connector_factory)(id);
        let action_connector = (self.connector_factory)(id);
        let state = initial_state(observation_connector.detect());
        self.watch_with_connectors(
            id.clone(),
            observation_connector,
            Some(action_connector),
            state,
        )
    }
    /// Starts one lazy actor for a session. Additional subscribers reuse it.
    #[cfg(test)]
    pub fn watch(
        &self,
        id: ConversationId,
        connector: Box<dyn Connector>,
        state: ConversationState,
    ) -> Result<()> {
        self.watch_with_connectors(id, connector, None, state)
    }

    fn watch_with_connectors(
        &self,
        id: ConversationId,
        connector: Box<dyn Connector>,
        mut action_connector: Option<Box<dyn Connector>>,
        state: ConversationState,
    ) -> Result<()> {
        let mut hub = self.inner.lock().expect("hub poisoned");
        if hub.sessions.contains_key(&id) {
            return Ok(());
        }
        let cache = ConversationCache::new(&hub.root, id.as_str());
        let mut connector = connector;
        let restored: Result<Option<(Projection, VecDeque<OperationRecord>)>> = (|| {
            let Some((snapshot, records, checkpoint, batches)) = cache.load()? else {
                return Ok(None);
            };
            connector.restore_checkpoint(&checkpoint)?;
            if let Some(action) = action_connector.as_mut() {
                action.restore_checkpoint(&checkpoint)?;
            }
            let mut projection = Projection::from_snapshot(snapshot);
            let mut operations = VecDeque::new();
            restore_operations(&mut operations, records);
            for batch in batches {
                if let Some(delta) = batch.checkpoint_delta.as_ref() {
                    connector.apply_checkpoint_delta(delta)?;
                    if let Some(action) = action_connector.as_mut() {
                        action.apply_checkpoint_delta(delta)?;
                    }
                }
                for mutation in batch.mutations {
                    projection.apply_stamped(mutation)?;
                }
                restore_operations(&mut operations, batch.operation_records);
            }
            for record in &mut operations {
                if let Some(source) = record.source_item_id.as_ref().filter(|_| !record.wake) {
                    projection.note_personal_alert_row(source.clone());
                }
                if record.outcome == OperationOutcome::Started {
                    record.outcome = match &record.queue_delivery {
                        Some(delivery) => queue_outcome(queue_item_id(record), delivery),
                        None => OperationOutcome::Ambiguous,
                    };
                }
            }
            Ok(Some((projection, operations)))
        })();
        let (projection, operations) = match restored {
            Ok(Some(restored)) => restored,
            Ok(None) => (
                Projection::new(OperationEpoch::fresh(), state),
                VecDeque::new(),
            ),
            Err(_) => {
                cache.discard()?;
                (
                    Projection::new(OperationEpoch::fresh(), state),
                    VecDeque::new(),
                )
            }
        };
        let actions = connector.actions();
        // A persisted temporary degradation must recover even when the source
        // has not changed since the last successful observation.
        if projection.state().phase == super::ConversationPhase::Unavailable {
            connector.invalidate_state();
        }
        // Establish a compact base before the first append-only batch.  Later
        // restarts replay only the bounded journal after this base.
        let persisted = operations
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()?;
        let connector_checkpoint = connector.checkpoint_snapshot()?;
        cache.compact(
            &projection.snapshot_bounded(CACHE_PAGE, MAX_CONVERSATION_SNAPSHOT_BYTES),
            &persisted,
            &connector_checkpoint,
        )?;
        hub.sessions.insert(
            id,
            SessionActor {
                projection,
                observation_connector: Arc::new(Mutex::new(connector)),
                action_connector: action_connector.map(|connector| Arc::new(Mutex::new(connector))),
                latest_connector_checkpoint: connector_checkpoint,
                observation_needs_resync: false,
                actions,
                cache,
                subscribers: HashMap::new(),
                operations,
                retained: VecDeque::new(),
                retained_bytes: 0,
                next_subscriber: 1,
                last_active: Instant::now(),
                observation: None,
            },
        );
        Ok(())
    }
    #[cfg(test)]
    fn subscribe(&self, id: &ConversationId, grant: Grant) -> Option<(u64, ConversationSnapshot)> {
        match self.subscribe_at(id, grant, ResumePosition::default())? {
            (key, SubscribeOutcome::Snapshot { snapshot, .. }) => Some((key, snapshot)),
            (_, SubscribeOutcome::Resumed(_)) => unreachable!("a missing position cannot resume"),
        }
    }
    #[cfg(test)]
    fn subscribe_at(
        &self,
        id: &ConversationId,
        grant: Grant,
        position: ResumePosition,
    ) -> Option<(u64, SubscribeOutcome)> {
        self.subscribe_device(id, grant, None, position, InitialSnapshot::Full)
    }
    /// Registers a subscriber and decides atomically what the server sends first.
    /// Operation ids and receipts are scoped to the proxy-proved device, when present.
    /// `initial` shapes only a snapshot chosen here; a covered resume still
    /// replays its retained mutations in full.
    pub fn subscribe_device(
        &self,
        id: &ConversationId,
        grant: Grant,
        device: Option<String>,
        position: ResumePosition,
        initial: InitialSnapshot,
    ) -> Option<(u64, SubscribeOutcome)> {
        let mut hub = self.inner.lock().ok()?;
        let actor = hub.sessions.get_mut(id)?;
        let key = actor.add_subscriber(grant, device);
        Some((key, resolve_position(actor, &position, initial)))
    }
    /// The local notification watcher reads its own baseline and only needs the subscription.
    pub(crate) fn subscribe_attention(&self, id: &ConversationId) -> Option<u64> {
        let mut hub = self.inner.lock().ok()?;
        Some(
            hub.sessions
                .get_mut(id)?
                .add_subscriber(Grant::Observe, None),
        )
    }
    /// Mid-connection re-sync. It reuses the upgrade-time decision so a client
    /// cannot reach a state the initial handshake could not produce.
    pub fn resync(
        &self,
        id: &ConversationId,
        subscriber: u64,
        position: ResumePosition,
    ) -> Option<SubscribeOutcome> {
        let mut hub = self.inner.lock().ok()?;
        let actor = hub.sessions.get_mut(id)?;
        if !actor.subscribers.contains_key(&subscriber) {
            return None;
        }
        // A re-sync supersedes whatever the subscriber had queued.
        if let Some(sub) = actor.subscribers.get_mut(&subscriber) {
            sub.queue.clear();
            sub.bytes = 0;
            sub.overflowed = false;
        }
        actor.last_active = Instant::now();
        // A mid-connection resync is how a client recovers transcript, so it
        // always carries items whatever the upgrade negotiated.
        Some(resolve_position(actor, &position, InitialSnapshot::Full))
    }
    /// One bounded page of items older than `before`.
    pub fn history(
        &self,
        id: &ConversationId,
        before: Ordinal,
        limit: usize,
    ) -> Option<(Vec<ConversationItem>, bool)> {
        let hub = self.inner.lock().ok()?;
        Some(hub.sessions.get(id)?.projection.page_before_bounded(
            before,
            limit,
            MAX_CONVERSATION_SNAPSHOT_BYTES,
        ))
    }
    /// Read an existing projection without starting or waking an observer.
    pub(crate) fn phase(&self, id: &ConversationId) -> Option<ConversationPhase> {
        let hub = self.inner.lock().ok()?;
        Some(hub.sessions.get(id)?.projection.phase())
    }
    #[cfg(test)]
    pub(super) fn snapshot(
        &self,
        id: &ConversationId,
        limit: usize,
    ) -> Option<ConversationSnapshot> {
        let hub = self.inner.lock().ok()?;
        Some(
            hub.sessions
                .get(id)?
                .projection
                .snapshot_bounded(limit, MAX_CONVERSATION_SNAPSHOT_BYTES),
        )
    }
    pub(crate) fn attention_snapshot(
        &self,
        id: &ConversationId,
        subscriber: u64,
    ) -> Option<(
        ConversationSnapshot,
        Option<super::RequestMetadata>,
        Vec<SubscriberEvent>,
    )> {
        let mut hub = self.inner.lock().ok()?;
        let actor = hub.sessions.get_mut(id)?;
        let subscriber = actor.subscribers.get_mut(&subscriber)?;
        let changes = subscriber.queue.drain(..).collect();
        subscriber.overflowed = false;
        subscriber.bytes = 0;
        Some((
            actor.projection.snapshot(0),
            actor.projection.pending_request_metadata().cloned(),
            changes,
        ))
    }
    /// Starts an observer or wakes the one already owned by this session.
    /// Concurrent requests share one signal until the observer starts a poll.
    pub fn request_observation(&self, id: &ConversationId) -> Result<bool> {
        let mut hub = self.inner.lock().expect("hub poisoned");
        let actor = hub
            .sessions
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("unknown conversation"))?;
        if let Some(observation) = &mut actor.observation {
            if !observation.refresh_pending {
                observation.wake.signal()?;
                observation.refresh_pending = true;
            }
            return Ok(false);
        }
        actor.observation = Some(Observation {
            wake: Arc::new(ObservationWake::new()?),
            refresh_pending: false,
        });
        Ok(true)
    }
    /// Claims the observer for a session only when none runs. Unlike
    /// [`Self::request_observation`] it never wakes a running observer, so a
    /// periodic caller does not turn into a periodic refresh.
    pub fn claim_observation(&self, id: &ConversationId) -> Result<bool> {
        let mut hub = self.inner.lock().expect("hub poisoned");
        let actor = hub
            .sessions
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("unknown conversation"))?;
        if actor.observation.is_some() {
            return Ok(false);
        }
        actor.observation = Some(Observation {
            wake: Arc::new(ObservationWake::new()?),
            refresh_pending: false,
        });
        Ok(true)
    }
    pub fn release_observation(&self, id: &ConversationId) {
        if let Ok(mut hub) = self.inner.lock() {
            if let Some(actor) = hub.sessions.get_mut(id) {
                actor.observation = None;
            }
        }
    }
    /// Honor a refresh that arrived while a worker was failing. Otherwise
    /// release ownership so a later socket can start a fresh observation.
    pub fn retry_observation_after_error(&self, id: &ConversationId) -> bool {
        let mut hub = self.inner.lock().expect("hub poisoned");
        let Some(actor) = hub.sessions.get_mut(id) else {
            return false;
        };
        if !actor.subscribers.is_empty()
            && actor
                .observation
                .as_ref()
                .is_some_and(|observation| observation.refresh_pending)
        {
            return true;
        }
        actor.observation = None;
        false
    }
    /// Consume coalesced requests immediately before polling. Releasing an idle
    /// observer is atomic with checking subscribers, so an opening socket can
    /// never signal a loop that has already decided to exit.
    pub fn begin_observation_poll(&self, id: &ConversationId) -> Result<bool> {
        let mut hub = self.inner.lock().expect("hub poisoned");
        let Some(actor) = hub.sessions.get_mut(id) else {
            return Ok(false);
        };
        if actor.subscribers.is_empty() {
            actor.observation = None;
            return Ok(false);
        }
        let Some(observation) = &mut actor.observation else {
            return Ok(false);
        };
        if observation.refresh_pending {
            observation.wake.clear()?;
            observation.refresh_pending = false;
        }
        Ok(true)
    }
    pub fn unsubscribe(&self, id: &ConversationId, subscriber: u64) {
        if let Ok(mut hub) = self.inner.lock() {
            if let Some(a) = hub.sessions.get_mut(id) {
                a.subscribers.remove(&subscriber);
                a.last_active = Instant::now();
            }
        }
    }
    /// Stops idle session actors after their warm interval. The compact cache is
    /// retained, so the next `watch` restores it before connector catch-up.
    pub fn evict_idle(&self, warm_for: Duration) -> Result<Vec<ConversationId>> {
        let mut hub = self.inner.lock().expect("hub poisoned");
        let now = Instant::now();
        let ids: Vec<_> = hub
            .sessions
            .iter()
            .filter(|(_, actor)| {
                actor.subscribers.is_empty()
                    && actor.observation.is_none()
                    && now.duration_since(actor.last_active) >= warm_for
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            let actor = hub.sessions.get(id).expect("selected session exists");
            let operations = actor
                .operations
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()?;
            actor.cache.compact(
                &actor
                    .projection
                    .snapshot_bounded(CACHE_PAGE, MAX_CONVERSATION_SNAPSHOT_BYTES),
                &operations,
                &actor.latest_connector_checkpoint,
            )?;
        }
        for id in &ids {
            hub.sessions.remove(id);
        }
        Ok(ids)
    }
    /// Applies immutable observation output after its worker finishes.
    #[cfg(test)]
    pub fn apply_poll(
        &self,
        id: &ConversationId,
        mutations: Vec<super::ConnectorMutation>,
    ) -> Result<()> {
        self.apply_poll_with_checkpoint(id, mutations, None, None)
    }
    fn apply_poll_with_checkpoint(
        &self,
        id: &ConversationId,
        mutations: Vec<super::ConnectorMutation>,
        checkpoint_delta: Option<super::CheckpointDelta>,
        connector_checkpoint: Option<Vec<u8>>,
    ) -> Result<()> {
        for mutation in &mutations {
            if let super::ConnectorMutation::Upsert(item) = mutation {
                if serde_json::to_vec(item)?.len() > MAX_CONVERSATION_ITEM_BYTES {
                    anyhow::bail!("conversation item exceeds aggregate byte budget");
                }
            }
        }
        let mut hub = self.inner.lock().expect("hub poisoned");
        let actor = hub
            .sessions
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("unknown conversation"))?;
        // Stage the reducer and reconciliation together. The exact stamped
        // batch (including runtime deltas and operation records) must fit and
        // reach the journal before any live state or subscriber moves ahead.
        let mut projection = actor.projection.clone();
        let mut operations = actor.operations.clone();
        // One source poll is one durable transition batch. Appending the
        // checkpoint delta for every emitted item would turn a normal
        // multi-block Claude record into O(mutations²) journal work.
        let mut reconciliation_candidates: Vec<_> = actor
            .operations
            .iter()
            .filter_map(|record| match &record.outcome {
                OperationOutcome::Accepted {
                    correlation: Some(id),
                }
                | OperationOutcome::Queued {
                    correlation: Some(id),
                } if !record.reconciled && record.queue_delivery.is_none() => {
                    actor.projection.item(id).and_then(|item| {
                        if let super::ConversationItemKind::Message {
                            role: role @ (super::MessageRole::User | super::MessageRole::Wake),
                            text,
                            // An accepted Steer can refer to an owned queue row.
                            // Only its owner can confirm which source item belongs to it.
                            status: super::MessageStatus::Submitted | super::MessageStatus::Queued,
                        } = &item.kind
                        {
                            Some((record.id.clone(), id.clone(), text.clone(), role.clone()))
                        } else {
                            None
                        }
                    })
                }
                _ => None,
            })
            .collect();
        let mut applied = Vec::with_capacity(mutations.len());
        let mut reconciled_records = Vec::new();
        for mut mutation in mutations {
            if matches!(mutation, super::ConnectorMutation::QueueOwnerLost) {
                for record in &mut operations {
                    let delivery = match record.queue_delivery {
                        Some(QueueDelivery::Held) => QueueDelivery::Refused {
                            reason: "The Codex host queue closed before sending this message."
                                .into(),
                        },
                        Some(QueueDelivery::HandoffPending) => QueueDelivery::Uncertain,
                        _ => continue,
                    };
                    applied.extend(update_queue(&mut projection, record, delivery)?);
                    reconciled_records.push(serde_json::to_value(record)?);
                }
                continue;
            }
            if let super::ConnectorMutation::QueueUpdate { item_id, delivery } = mutation {
                if let Some(index) = operations.iter().position(|record| {
                    (record.queue_delivery.is_some()
                        || (matches!(
                            record.outcome,
                            OperationOutcome::Started | OperationOutcome::Ambiguous
                        ) && record
                            .action
                            .as_ref()
                            .is_some_and(|action| action.id == super::ACTION_SEND_MESSAGE)))
                        && queue_item_id(record) == item_id
                }) {
                    let valid_source = match &delivery {
                        QueueDelivery::Delivered { source_item_id } => {
                            !source_item_id.as_str().is_empty()
                                && !operations.iter().enumerate().any(|(other_index, record)| {
                                    other_index != index && supplied_source(record, source_item_id)
                                })
                        }
                        _ => true,
                    };
                    if valid_source {
                        let record = &mut operations[index];
                        let restore_live_row = delivery.is_live()
                            && record.queue_delivery.as_ref() == Some(&delivery)
                            && projection.item(&item_id).is_none();
                        if restore_live_row || delivery.follows(record.queue_delivery.as_ref()) {
                            applied.extend(update_queue(&mut projection, record, delivery)?);
                            reconciled_records.push(serde_json::to_value(record)?);
                        }
                    }
                }
                continue;
            }
            if let super::ConnectorMutation::Upsert(item) = &mut mutation {
                let prompt = match &item.kind {
                    super::ConversationItemKind::Message {
                        role: super::MessageRole::User,
                        text,
                        status: super::MessageStatus::Observed,
                    } => Some(text.clone()),
                    _ => None,
                };
                if let Some(text) = prompt {
                    if operations
                        .iter()
                        .any(|record| supplied_source(record, &item.id))
                    {
                        continue;
                    }
                    let observed_role = if let Some(index) = reconciliation_candidates
                        .iter()
                        .position(|(_, _, submitted_text, _)| *submitted_text == text)
                    {
                        let (operation_id, correlation, _, submitted_role) =
                            reconciliation_candidates.remove(index);
                        let record = operations
                            .iter_mut()
                            .find(|record| record.id == operation_id)
                            .expect("candidate operation exists");
                        let source = std::mem::replace(&mut item.id, correlation);
                        remember_source(&mut projection, record, &text, source);
                        record.reconciled = true;
                        reconciled_records.push(serde_json::to_value(record.clone())?);
                        submitted_role
                    } else {
                        let (role, claimed) =
                            super::wake::claim_unmatched(&mut operations, &projection, item, &text);
                        if let Some(index) = claimed {
                            reconciled_records.push(serde_json::to_value(&operations[index])?);
                        }
                        role
                    };
                    if let super::ConversationItemKind::Message { role, .. } = &mut item.kind {
                        *role = observed_role;
                    }
                }
            }
            match projection.apply_connector(mutation) {
                Ok(change) => applied.push(change),
                // A truncation aimed at an item this projection never held
                // removes nothing. Failing the batch instead would discard
                // the mutations already applied while the connector's
                // offsets had moved past them.
                Err(super::ProjectionError::UnknownTruncateTarget) => {}
                Err(error) => return Err(error.into()),
            }
        }
        if !applied.is_empty() || !reconciled_records.is_empty() || checkpoint_delta.is_some() {
            let batch = super::CacheBatch {
                mutations: applied
                    .iter()
                    .map(|change| change.stamped.clone())
                    .collect(),
                checkpoint_delta,
                operation_records: reconciled_records,
            };
            if serde_json::to_vec(&batch)?.len() > MAX_CONVERSATION_BATCH_BYTES {
                anyhow::bail!("conversation transition batch exceeds aggregate byte budget");
            }
            actor.cache.append(&batch)?;
            actor.projection = projection;
            actor.operations = operations;
            for change in applied {
                publish(actor, change);
            }
        }
        if let Some(checkpoint) = connector_checkpoint {
            actor.latest_connector_checkpoint = checkpoint;
        }
        actor.observation_needs_resync = false;
        compact_if_needed(actor)?;
        Ok(())
    }
    /// Executes observation on a blocking worker.  The state lock is released
    /// before source I/O begins, so a hung source cannot stall fanout/actions.
    /// Returns true only if the committed batch requests immediate continuation.
    pub async fn poll_once(&self, id: ConversationId, budget: PollBudget) -> Result<bool> {
        let (connector, recovery_checkpoint) = {
            let hub = self.inner.lock().expect("hub poisoned");
            let actor = hub
                .sessions
                .get(&id)
                .ok_or_else(|| anyhow::anyhow!("unknown conversation"))?;
            (
                actor.observation_connector.clone(),
                actor
                    .observation_needs_resync
                    .then(|| actor.latest_connector_checkpoint.clone()),
            )
        };
        let deadline = budget.deadline;
        let task = tokio::task::spawn_blocking(move || {
            let mut connector = connector
                .lock()
                .map_err(|_| anyhow::anyhow!("connector worker poisoned"))?;
            if let Some(checkpoint) = recovery_checkpoint {
                // Also rewind offsets after rejected/failed polls. Restoring
                // only last_state would permanently lose rejected items.
                connector.recover_observation(&checkpoint)?;
            }
            let result = connector.poll(budget)?;
            let checkpoint = connector.checkpoint_snapshot()?;
            Ok::<_, anyhow::Error>((result, checkpoint))
        });
        let failure = match tokio::time::timeout(deadline, task).await {
            Ok(Ok(Ok((result, checkpoint)))) => {
                let checkpoint_delta =
                    (!result.checkpoint_delta.is_empty()).then_some(result.checkpoint_delta);
                if let Err(error) = self.apply_poll_with_checkpoint(
                    &id,
                    result.mutations,
                    checkpoint_delta,
                    Some(checkpoint),
                ) {
                    format!("observation failed: {error}")
                } else {
                    return Ok(result.has_more_source_work);
                }
            }
            Ok(Ok(Err(error))) => format!("observation failed: {error}"),
            Ok(Err(_)) => "observation worker stopped".into(),
            Err(_) => "observation deadline exceeded".into(),
        };
        self.degrade(&id, failure)?;
        Ok(false)
    }
    /// Waits outside the Hub lock until the connector has likely changed.
    /// latchd connectors block on their persistent event subscription;
    /// fallback connectors retain the short bounded polling interval.
    pub async fn wait_for_activity_once(
        &self,
        id: ConversationId,
        fallback_poll: Duration,
        event_timeout: Duration,
    ) -> Result<()> {
        let (connector, wake) = {
            let hub = self.inner.lock().expect("hub poisoned");
            let actor = hub
                .sessions
                .get(&id)
                .ok_or_else(|| anyhow::anyhow!("unknown conversation"))?;
            let observation = actor
                .observation
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("no conversation observer"))?;
            (
                actor.observation_connector.clone(),
                observation.wake.clone(),
            )
        };
        let task = tokio::task::spawn_blocking(move || {
            connector
                .lock()
                .map_err(|_| anyhow::anyhow!("connector worker poisoned"))?
                .wait_for_activity(fallback_poll, event_timeout, &wake)
        });
        match tokio::time::timeout(event_timeout + Duration::from_secs(1), task).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => anyhow::bail!("observation wait worker stopped"),
            Err(_) => anyhow::bail!("observation wait deadline exceeded"),
        }
    }
    /// Drops every receipt, as their retention period does.
    #[cfg(test)]
    pub(super) fn forget_operations(&self, id: &ConversationId) {
        let mut hub = self.inner.lock().expect("hub poisoned");
        let actor = hub.sessions.get_mut(id).expect("known conversation");
        actor.operations.clear();
        let snapshot = actor.projection.snapshot(CACHE_PAGE);
        actor.cache.compact(&snapshot, &[], &[]).unwrap();
    }
    /// Runs an authorized action on the one serialized connector worker.  A
    /// deadline after dispatch is deliberately ambiguous, never auto-retried.
    pub async fn dispatch_action(
        &self,
        id: ConversationId,
        subscriber: u64,
        epoch: OperationEpoch,
        operation_id: String,
        mut action: ConnectorAction,
        deadline: Duration,
    ) -> Result<OperationOutcome> {
        let begun = self.begin_action(&id, subscriber, &epoch, operation_id.clone(), &action)?;
        if begun != OperationOutcome::Started {
            return Ok(begun);
        }
        if action.id == super::ACTION_SEND_MESSAGE {
            // Names the message the way clients will see it, so a later
            // withdrawal or steer can point the connector back at it.
            action.payload["itemId"] = canonical_item_id(&epoch, &operation_id).as_str().into();
        }
        let (connector, checkpoint) = {
            let hub = self.inner.lock().expect("hub poisoned");
            let actor = hub
                .sessions
                .get(&id)
                .ok_or_else(|| anyhow::anyhow!("unknown conversation"))?;
            if action.id == super::ACTION_STEER_MESSAGE {
                if let Some(index) = queued_target(&action)
                    .and_then(|item_id| host_queue_record(&actor.operations, item_id))
                {
                    action.payload["text"] = queue_text(&actor.operations[index]).into();
                }
            }
            (
                actor
                    .action_connector
                    .as_ref()
                    .unwrap_or(&actor.observation_connector)
                    .clone(),
                actor.latest_connector_checkpoint.clone(),
            )
        };
        let task = tokio::task::spawn_blocking(move || {
            let mut connector = connector
                .lock()
                .map_err(|_| anyhow::anyhow!("connector worker poisoned"))?;
            connector.restore_checkpoint(&checkpoint)?;
            connector.apply(action, deadline)
        });
        let result = match tokio::time::timeout(deadline, task).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(anyhow::anyhow!("action worker stopped")),
            Err(_) => Err(anyhow::anyhow!("action deadline exceeded after dispatch")),
        };
        self.finish_action(&id, &operation_id, result)
    }
    fn degrade(&self, id: &ConversationId, reason: String) -> Result<()> {
        let mut hub = self.inner.lock().expect("hub poisoned");
        let actor = hub
            .sessions
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("unknown conversation"))?;
        actor.observation_needs_resync = true;
        let mut state = actor.projection.state();
        state.phase = super::ConversationPhase::Unavailable;
        // Nothing vouches for background work the agent can no longer
        // report on, and a session that exited took its work with it.
        state.background_work = None;
        state.send_message.enabled = false;
        state.steer_turn_id = None;
        state.can_withdraw = false;
        state.host_queue_timing = None;
        state.cancel_turn.enabled = false;
        state.cancel_turn.reason = Some(reason.clone());
        state.send_message.reason = Some(reason);
        let mut projection = actor.projection.clone();
        let applied = projection.apply_connector(super::ConnectorMutation::State(state))?;
        actor.cache.append(&super::CacheBatch {
            mutations: vec![applied.stamped.clone()],
            checkpoint_delta: None,
            operation_records: vec![],
        })?;
        actor.projection = projection;
        publish(actor, applied);
        Ok(())
    }
    /// Enforces grants and operation epochs before a connector can receive an action.
    /// The caller persists `Started` before dispatch; a restart turns it ambiguous.
    pub fn begin_action(
        &self,
        id: &ConversationId,
        subscriber: u64,
        epoch: &OperationEpoch,
        operation_id: String,
        action: &ConnectorAction,
    ) -> Result<OperationOutcome> {
        let mut hub = self.inner.lock().expect("hub poisoned");
        let actor = hub
            .sessions
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("unknown conversation"))?;
        let subscriber_record = actor
            .subscribers
            .get(&subscriber)
            .ok_or_else(|| anyhow::anyhow!("unknown subscriber"))?;
        let grant = subscriber_record.grant;
        let device = subscriber_record.device.clone();
        let descriptor = actor
            .actions
            .iter()
            .find(|d| d.id == action.id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("unknown action"))?;
        // Authorization is decided before availability so an observe-only
        // device is refused for the same reason whatever the connector's state.
        if !grant.permits(descriptor.required_grant) {
            return Ok(OperationOutcome::Refused {
                reason: "device grant does not permit this action".into(),
            });
        }
        if actor.projection.operation_epoch() != *epoch {
            return Ok(OperationOutcome::Refused {
                reason: "stale operation epoch; refresh before retrying".into(),
            });
        }
        let payload_digest = Some(action_digest(action));
        if let Some(old) = actor.operations.iter().find(|r| r.id == operation_id) {
            if old.device != device || old.payload_digest != payload_digest {
                return Ok(OperationOutcome::Refused {
                    reason: "operation id conflict: another device or payload already used this id"
                        .into(),
                });
            }
            return Ok(match &old.outcome {
                OperationOutcome::Started => OperationOutcome::Ambiguous,
                v => v.clone(),
            });
        }
        if !descriptor.enabled {
            return Ok(OperationOutcome::Refused {
                reason: descriptor
                    .reason
                    .unwrap_or_else(|| "action unavailable".into()),
            });
        }
        if action.id == super::ACTION_STEER_MESSAGE
            && !actor
                .projection
                .state()
                .steer_turn_id
                .as_deref()
                .is_some_and(|id| action.payload["expectedTurnId"].as_str() == Some(id))
        {
            return Ok(OperationOutcome::Refused {
                reason: "The selected turn can no longer be steered.".into(),
            });
        }
        if let Some(item_id) = queued_target(action) {
            if !actor.projection.state().can_withdraw {
                return Ok(OperationOutcome::Refused {
                    reason: "Queued messages cannot be changed in this session.".into(),
                });
            }
            if queued_record(&actor.operations, item_id).is_none()
                && !host_queue_record(&actor.operations, item_id).is_some_and(|index| {
                    actor.operations[index].queue_delivery == Some(QueueDelivery::Held)
                })
            {
                return Ok(OperationOutcome::Refused {
                    reason: "This message is no longer queued.".into(),
                });
            }
        }
        if action.id == super::ACTION_RESOLVE_REQUEST {
            let pending = actor.projection.state().pending_request;
            let requested = action
                .payload
                .get("requestId")
                .and_then(serde_json::Value::as_str);
            let metadata = actor
                .projection
                .pending_request_metadata()
                .filter(|_| requested == pending.as_deref());
            if let Some(metadata) = metadata.filter(|metadata| metadata.answerable == Some(false)) {
                return Ok(OperationOutcome::Refused {
                    reason: metadata
                        .reason
                        .clone()
                        .unwrap_or_else(|| "answer this request at the terminal".into()),
                });
            }
            if let Some(option_id) = action
                .payload
                .get("optionId")
                .and_then(serde_json::Value::as_str)
            {
                let Some(option) = metadata.and_then(|metadata| {
                    metadata
                        .options
                        .iter()
                        .find(|option| option.id == option_id)
                }) else {
                    return Ok(OperationOutcome::Refused {
                        reason: "this option is not offered by the current request".into(),
                    });
                };
                if option.requires_text
                    && !action
                        .payload
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|text| !text.trim().is_empty())
                {
                    return Ok(OperationOutcome::Refused {
                        reason: "this option requires feedback".into(),
                    });
                }
            }
        }
        if actor
            .operations
            .iter()
            .any(|record| record.outcome == OperationOutcome::Started)
        {
            return Ok(OperationOutcome::Refused {
                reason: "another conversation action is still in flight".into(),
            });
        }
        if prune_operations(&mut actor.operations) {
            // A record inside the client retry horizon had to go to honour the
            // count bound. Its id could now be replayed as new, so the epoch
            // moves instead: every queued id is refused and re-based.
            rotate_operation_epoch(actor)?;
            return Ok(OperationOutcome::Refused {
                reason: "stale operation epoch; refresh before retrying".into(),
            });
        }
        if actor.operations.len() >= MAX_OPERATION_RECORDS
            || (action.id == super::ACTION_SEND_MESSAGE
                && actor.operations.len() == MAX_OPERATION_RECORDS - 1
                && actor.operations.iter().all(|record| {
                    record
                        .queue_delivery
                        .as_ref()
                        .is_some_and(QueueDelivery::is_live)
                }))
        {
            return Ok(OperationOutcome::Refused {
                reason: "Too many pending conversation operations.".into(),
            });
        }
        if action.id == super::ACTION_SEND_MESSAGE {
            let mut retained_bytes = serde_json::to_vec(action)?.len();
            for record in &actor.operations {
                if let Some(action) = &record.action {
                    retained_bytes += serde_json::to_vec(action)?.len();
                }
            }
            if retained_bytes > MAX_RETAINED_ACTION_BYTES {
                return Ok(OperationOutcome::Refused {
                    reason: "There is too much pending message text. Wait for delivery or remove a queued message.".into(),
                });
            }
        }
        let wake = action.id == super::ACTION_SEND_MESSAGE
            && super::wake::admits(device.as_deref(), &operation_id, &action.payload);
        let record = OperationRecord {
            id: operation_id,
            epoch: epoch.clone(),
            at_ms: crate::util::unix_millis(),
            outcome: OperationOutcome::Started,
            action: Some(action.clone()),
            reconciled: false,
            queue_delivery: None,
            device,
            payload_digest,
            wake,
            source_item_id: None,
        };
        actor.cache.append(&super::CacheBatch {
            mutations: vec![],
            checkpoint_delta: None,
            operation_records: vec![serde_json::to_value(&record)?],
        })?;
        actor.operations.push_back(record);
        Ok(OperationOutcome::Started)
    }
    /// Reads the retained outcome of an operation without resubmitting it.
    /// Only the device that submitted it may read it; anyone else, and any
    /// evicted or unknown id, gets `None` so an expired receipt can never be
    /// mistaken for permission to execute again.
    pub fn operation_status(
        &self,
        id: &ConversationId,
        subscriber: u64,
        operation_id: &str,
    ) -> Option<OperationOutcome> {
        let hub = self.inner.lock().ok()?;
        let actor = hub.sessions.get(id)?;
        let device = actor.subscribers.get(&subscriber)?.device.clone();
        let record = actor.operations.iter().find(|r| r.id == operation_id)?;
        if record.device != device {
            return None;
        }
        Some(match &record.outcome {
            OperationOutcome::Started => OperationOutcome::Ambiguous,
            other => other.clone(),
        })
    }
    /// Records a completed connector action. A hung/mutating worker calls this with Ambiguous.
    pub fn finish_action(
        &self,
        id: &ConversationId,
        operation_id: &str,
        result: Result<ApplyResult>,
    ) -> Result<OperationOutcome> {
        let mut hub = self.inner.lock().expect("hub poisoned");
        let actor = hub
            .sessions
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("unknown conversation"))?;
        let host_queued = matches!(result, Ok(ApplyResult::HostQueued));
        let connector_outcome = match result {
            Ok(ApplyResult::HostQueued | ApplyResult::Queued { correlation: None }) => {
                OperationOutcome::Queued { correlation: None }
            }
            Ok(ApplyResult::Queued { correlation }) => OperationOutcome::Queued { correlation },
            Ok(ApplyResult::Accepted { correlation }) => OperationOutcome::Accepted { correlation },
            Ok(ApplyResult::Refused { reason }) => OperationOutcome::Refused { reason },
            Err(_) => OperationOutcome::Ambiguous,
        };
        let Some(index) = actor
            .operations
            .iter()
            .position(|record| record.id == operation_id)
        else {
            return Ok(connector_outcome);
        };
        if actor.operations[index].outcome != OperationOutcome::Started {
            return Ok(actor.operations[index].outcome.clone());
        }

        let mut projection = actor.projection.clone();
        let mut operations = actor.operations.clone();
        let mut changes = Vec::new();
        let mut updated = Vec::new();
        let action = operations[index].action.clone();
        let target = action.as_ref().and_then(queued_target);
        let is_send = action
            .as_ref()
            .is_some_and(|action| action.id == super::ACTION_SEND_MESSAGE);
        let is_steer = action
            .as_ref()
            .is_some_and(|action| action.id == super::ACTION_STEER_MESSAGE);
        let is_withdraw = action
            .as_ref()
            .is_some_and(|action| action.id == super::ACTION_WITHDRAW_MESSAGE);

        let outcome = if is_send && (host_queued || operations[index].queue_delivery.is_some()) {
            let record = &mut operations[index];
            if record.queue_delivery.is_none() {
                changes.extend(update_queue(&mut projection, record, QueueDelivery::Held)?);
            }
            queue_outcome(
                queue_item_id(record),
                record.queue_delivery.as_ref().expect("queue admission"),
            )
        } else if let Some(target_index) = target.and_then(|id| host_queue_record(&operations, id))
        {
            let target = &mut operations[target_index];
            let mut delivery = target.queue_delivery.clone().expect("host queue record");
            let changed = match &connector_outcome {
                OperationOutcome::Accepted { .. } if is_steer => {
                    delivery.claim(super::QueueClaim::Handoff)
                }
                OperationOutcome::Accepted { .. } if is_withdraw => {
                    delivery.claim(super::QueueClaim::Withdraw)
                }
                OperationOutcome::Ambiguous if delivery == QueueDelivery::Held => {
                    delivery = QueueDelivery::Uncertain;
                    true
                }
                _ => false,
            };
            if changed {
                changes.extend(update_queue(&mut projection, target, delivery)?);
                updated.push(serde_json::to_value(&*target)?);
            }
            if is_steer && matches!(connector_outcome, OperationOutcome::Accepted { .. }) {
                OperationOutcome::Accepted {
                    correlation: Some(queue_item_id(target)),
                }
            } else {
                connector_outcome
            }
        } else {
            // Legacy connectors acknowledge a withdrawal or steer by returning
            // an accepted result. Only this compatibility path uses text to
            // reconcile the corresponding transcript row.
            let accepted = matches!(
                connector_outcome,
                OperationOutcome::Accepted { .. } | OperationOutcome::Queued { .. }
            );
            let mut settled = None;
            let mut wake = operations[index].wake;
            if let Some(target_index) = target
                .filter(|_| accepted)
                .and_then(|id| queued_record(&operations, id))
            {
                let target = &mut operations[target_index];
                target.reconciled = true;
                wake |= target.wake;
                settled = correlation(target);
                updated.push(serde_json::to_value(&*target)?);
            }
            match connector_outcome {
                // The agent recorded the prompt before it answered the send, so
                // its row is already shown and a second one would stay forever.
                OperationOutcome::Accepted { correlation: None }
                | OperationOutcome::Queued { correlation: None }
                    if is_send && operations[index].source_item_id.is_some() =>
                {
                    let record = &mut operations[index];
                    record.reconciled = true;
                    OperationOutcome::Accepted {
                        correlation: record.source_item_id.clone(),
                    }
                }
                OperationOutcome::Accepted { correlation: None }
                | OperationOutcome::Queued { correlation: None }
                    if is_send || is_steer =>
                {
                    let item_id = settled.unwrap_or_else(|| queue_item_id(&operations[index]));
                    let queued = matches!(connector_outcome, OperationOutcome::Queued { .. });
                    changes.push(projection.apply_connector(message_mutation(
                        item_id.clone(),
                        prompt_role(wake),
                        queue_text(&operations[index]).to_owned(),
                        if queued {
                            super::MessageStatus::Queued
                        } else {
                            super::MessageStatus::Submitted
                        },
                        None,
                    ))?);
                    if queued {
                        OperationOutcome::Queued {
                            correlation: Some(item_id),
                        }
                    } else {
                        OperationOutcome::Accepted {
                            correlation: Some(item_id),
                        }
                    }
                }
                other => {
                    if is_withdraw && matches!(other, OperationOutcome::Accepted { .. }) {
                        if let Some(item_id) = settled {
                            changes.push(
                                projection
                                    .apply_connector(super::ConnectorMutation::Remove(item_id))?,
                            );
                        }
                    }
                    other
                }
            }
        };
        let record = &mut operations[index];
        record.outcome = outcome.clone();
        // Keep the original text for live host work (which may outlast a
        // bounded snapshot) and ambiguous sends awaiting owner evidence.
        if !(record
            .queue_delivery
            .as_ref()
            .is_some_and(QueueDelivery::is_live)
            || is_send && outcome == OperationOutcome::Ambiguous && record.queue_delivery.is_none())
        {
            record.action = None;
        }
        updated.push(serde_json::to_value(&*record)?);
        actor.cache.append(&super::CacheBatch {
            mutations: changes
                .iter()
                .map(|change| change.stamped.clone())
                .collect(),
            checkpoint_delta: None,
            operation_records: updated,
        })?;
        actor.projection = projection;
        actor.operations = operations;
        for change in changes {
            publish(actor, change);
        }
        Ok(outcome)
    }
    pub fn drain(&self, id: &ConversationId, subscriber: u64) -> Vec<SubscriberEvent> {
        let mut hub = match self.inner.lock() {
            Ok(v) => v,
            Err(_) => return vec![],
        };
        let Some(actor) = hub.sessions.get_mut(id) else {
            return vec![];
        };
        let state = actor.projection.state();
        let generation = actor.projection.generation();
        let revision = actor.projection.revision();
        let snapshot = actor
            .projection
            .snapshot_bounded(SNAPSHOT_PAGE, MAX_CONVERSATION_SNAPSHOT_BYTES);
        let Some(sub) = actor.subscribers.get_mut(&subscriber) else {
            return vec![];
        };
        if sub.overflowed {
            let now = Instant::now();
            if sub
                .last_snapshot
                .map(|t| now.duration_since(t) < Duration::from_secs(5))
                .unwrap_or(false)
            {
                sub.queue.push_back(SubscriberEvent::StateOnly {
                    generation,
                    revision,
                    state,
                });
            } else {
                sub.queue
                    .push_back(SubscriberEvent::Snapshot(snapshot, SnapshotCause::Overflow));
                sub.last_snapshot = Some(now);
            }
            sub.overflowed = false;
        }
        sub.bytes = 0;
        sub.queue.drain(..).collect()
    }
}
/// The queued message an action is about, named by its item id.
fn queued_target(action: &ConnectorAction) -> Option<&str> {
    let key = match action.id.as_str() {
        super::ACTION_WITHDRAW_MESSAGE => "itemId",
        super::ACTION_STEER_MESSAGE => "queuedItemId",
        _ => return None,
    };
    action.payload.get(key)?.as_str()
}

/// The send still waiting behind a queued item, if it has not been delivered.
fn queued_record(operations: &VecDeque<OperationRecord>, item_id: &str) -> Option<usize> {
    operations.iter().position(|record| {
        record.queue_delivery.is_none()
            && !record.reconciled
            && matches!(
                &record.outcome,
                OperationOutcome::Queued { correlation: Some(id) } if id.as_str() == item_id
            )
    })
}

fn canonical_item_id(epoch: &OperationEpoch, operation_id: &str) -> ConversationItemId {
    ConversationItemId::derived("hub", epoch.as_str(), operation_id)
}

fn queue_item_id(record: &OperationRecord) -> ConversationItemId {
    canonical_item_id(&record.epoch, &record.id)
}

fn supplied_source(record: &OperationRecord, source: &ConversationItemId) -> bool {
    matches!(&record.queue_delivery, Some(QueueDelivery::Delivered { source_item_id }) if source_item_id == source)
}

fn host_queue_record(operations: &VecDeque<OperationRecord>, item_id: &str) -> Option<usize> {
    operations.iter().position(|record| {
        record.queue_delivery.is_some() && queue_item_id(record).as_str() == item_id
    })
}

fn queue_text(record: &OperationRecord) -> &str {
    record
        .action
        .as_ref()
        .and_then(|action| action.payload.get("text"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

fn queue_outcome(item_id: ConversationItemId, delivery: &QueueDelivery) -> OperationOutcome {
    match delivery {
        QueueDelivery::Held => OperationOutcome::Queued {
            correlation: Some(item_id),
        },
        QueueDelivery::HandoffPending | QueueDelivery::Uncertain => OperationOutcome::Ambiguous,
        QueueDelivery::Delivered { .. } => OperationOutcome::Accepted {
            correlation: Some(item_id),
        },
        QueueDelivery::Refused { reason } => OperationOutcome::Refused {
            reason: reason.clone(),
        },
        QueueDelivery::Withdrawn => OperationOutcome::Refused {
            reason: "This message was withdrawn.".into(),
        },
    }
}

/// Binds a send to the row it became when only the receipt tells an alert from
/// a person's identical words.
fn remember_source(
    projection: &mut Projection,
    record: &mut OperationRecord,
    text: &str,
    source: ConversationItemId,
) {
    if !record.wake {
        if !super::wake::is_alert_text(text) {
            return;
        }
        projection.note_personal_alert_row(source.clone());
    }
    record.source_item_id = Some(source);
}

fn prompt_role(wake: bool) -> super::MessageRole {
    if wake {
        super::MessageRole::Wake
    } else {
        super::MessageRole::User
    }
}

fn message_mutation(
    id: ConversationItemId,
    role: super::MessageRole,
    text: String,
    status: super::MessageStatus,
    created_at: Option<String>,
) -> super::ConnectorMutation {
    super::ConnectorMutation::Upsert(super::ObservedItem {
        parent_subagent_id: None,
        id,
        created_at: created_at.unwrap_or_else(crate::time::now_rfc3339_secs),
        kind: super::ConversationItemKind::Message { role, text, status },
    })
}

/// Resolves authenticated owner evidence into a journalable row transition.
/// The caller commits the resulting row and receipt in the same cache batch.
fn update_queue(
    projection: &mut Projection,
    record: &mut OperationRecord,
    delivery: QueueDelivery,
) -> Result<Vec<super::AppliedMutation>> {
    let item_id = queue_item_id(record);
    let mut changes = Vec::new();
    if let QueueDelivery::Delivered { source_item_id } = &delivery {
        let text = queue_text(record).to_owned();
        remember_source(projection, record, &text, source_item_id.clone());
        if source_item_id != &item_id
            && projection.item(source_item_id).is_some_and(|item| {
                matches!(
                    item.kind,
                    super::ConversationItemKind::Message {
                        role: super::MessageRole::User | super::MessageRole::Wake,
                        status: super::MessageStatus::Observed,
                        ..
                    }
                )
            })
        {
            changes.push(
                projection
                    .apply_connector(super::ConnectorMutation::Remove(source_item_id.clone()))?,
            );
        }
    }
    let existing = projection.item(&item_id);
    // An alert is shown once it is on its way to the agent. One still held has
    // told the agent nothing, and one refused never will.
    let hidden = record.wake
        && matches!(
            delivery,
            QueueDelivery::Held | QueueDelivery::Refused { .. }
        );
    if hidden || delivery == QueueDelivery::Withdrawn {
        if existing.is_some() {
            changes.push(
                projection.apply_connector(super::ConnectorMutation::Remove(item_id.clone()))?,
            );
        }
    } else {
        changes.push(projection.apply_connector(message_mutation(
            item_id.clone(),
            prompt_role(record.wake),
            queue_text(record).to_owned(),
            super::MessageStatus::HostQueue(delivery.clone()),
            existing.map(|item| item.created_at.clone()),
        ))?);
    }
    if record.outcome != OperationOutcome::Started {
        record.outcome = queue_outcome(item_id, &delivery);
        if !delivery.is_live() {
            record.action = None;
        }
    }
    record.queue_delivery = Some(delivery);
    Ok(changes)
}

fn correlation(record: &OperationRecord) -> Option<ConversationItemId> {
    match &record.outcome {
        OperationOutcome::Queued { correlation } | OperationOutcome::Accepted { correlation } => {
            correlation.clone()
        }
        _ => None,
    }
}

/// Retains a resolved mutation for reconnect replay and fans it out.
///
/// A generation reset makes retained history meaningless, so it is dropped and
/// every live subscriber is re-based on a snapshot instead of a mutation.
fn publish(actor: &mut SessionActor, applied: super::AppliedMutation) {
    if let MutationEffect::Reset(_) = &applied.effect {
        actor.retained.clear();
        actor.retained_bytes = 0;
        let snapshot = actor
            .projection
            .snapshot_bounded(SNAPSHOT_PAGE, MAX_CONVERSATION_SNAPSHOT_BYTES);
        fanout(
            actor,
            SubscriberEvent::Snapshot(snapshot, SnapshotCause::Generation),
        );
        return;
    }
    let retained = RetainedMutation {
        generation: applied.stamped.generation,
        revision: applied.stamped.revision,
        effect: applied.effect,
    };
    let bytes = effect_bytes(&retained.effect);
    actor.retained.push_back(retained.clone());
    actor.retained_bytes += bytes;
    while actor.retained.len() > MAX_RETAINED_MUTATIONS || actor.retained_bytes > MAX_RETAINED_BYTES
    {
        let Some(dropped) = actor.retained.pop_front() else {
            break;
        };
        actor.retained_bytes = actor
            .retained_bytes
            .saturating_sub(effect_bytes(&dropped.effect));
    }
    fanout(actor, SubscriberEvent::Mutation(retained));
}

/// Decides what a subscriber at `position` must receive.
fn resolve_position(
    actor: &SessionActor,
    position: &ResumePosition,
    initial: InitialSnapshot,
) -> SubscribeOutcome {
    // A state-only snapshot asks the projection for zero items, so no item is
    // cloned or serialized; `has_more_before` still reports whether any exist.
    let (limit, items_omitted) = match initial {
        InitialSnapshot::Full => (SNAPSHOT_PAGE, false),
        InitialSnapshot::StateOnly => (0, true),
    };
    let snapshot = |cause| SubscribeOutcome::Snapshot {
        snapshot: actor
            .projection
            .snapshot_bounded(limit, MAX_CONVERSATION_SNAPSHOT_BYTES),
        cause,
        items_omitted,
    };
    let (Some(generation), Some(after)) = (position.generation, position.after_revision) else {
        return snapshot(SnapshotCause::Initial);
    };
    if generation != actor.projection.generation() {
        return snapshot(SnapshotCause::Generation);
    }
    // A replaced epoch invalidates queued actions but is not a new generation,
    // so the client is re-based rather than reset.
    if position
        .operation_epoch
        .as_ref()
        .is_some_and(|epoch| *epoch != actor.projection.operation_epoch())
    {
        return snapshot(SnapshotCause::OperationEpoch);
    }
    let current = actor.projection.revision();
    if after > current {
        return snapshot(SnapshotCause::Generation);
    }
    if after == current {
        // The server must speak first even when the client is exactly current.
        // The v2 protocol has no separate resume-ack carrying operationEpoch,
        // so a bounded snapshot is the only complete acknowledgement.
        return snapshot(SnapshotCause::Initial);
    }
    let missing: Vec<_> = actor
        .retained
        .iter()
        .filter(|retained| retained.revision > after)
        .cloned()
        .collect();
    // Retention must cover the whole gap; a partial replay would silently drop
    // revisions the client can never ask for again.
    let covered = missing
        .first()
        .is_some_and(|first| first.revision == after.next());
    if !covered {
        return snapshot(SnapshotCause::Overflow);
    }
    SubscribeOutcome::Resumed(missing)
}

fn initial_state(detection: Detection) -> ConversationState {
    match detection {
        Detection::Supported(identity) => ConversationState::starting(Some(identity)),
        // A recognized connector without an authoritative source binding is
        // starting, not unavailable. The Hub keeps watching its hook sidecar
        // and transitions when SessionStart arrives.
        Detection::Pending { .. } => ConversationState::starting(None),
    }
}

fn effect_bytes(effect: &MutationEffect) -> usize {
    match effect {
        MutationEffect::Upserted { item, .. } => {
            serde_json::to_vec(item).map(|v| v.len()).unwrap_or(1024)
        }
        MutationEffect::Removed { item_ids, .. } => 64 * item_ids.len().max(1),
        MutationEffect::StateChanged(state) | MutationEffect::Reset(state) => {
            serde_json::to_vec(state).map(|v| v.len()).unwrap_or(512)
        }
    }
}

fn fanout(actor: &mut SessionActor, event: SubscriberEvent) {
    let bytes = estimate(&event);
    for sub in actor.subscribers.values_mut() {
        // Once a subscriber has overflowed, its queued mutation stream is no
        // longer contiguous. Keep it empty until `drain` emits the bounded
        // recovery event; accepting later mutations here would put them ahead
        // of that recovery marker and expose an impossible revision sequence.
        if sub.overflowed {
            continue;
        }
        if sub.queue.len() >= MAX_SUBSCRIBER_MESSAGES || sub.bytes + bytes > MAX_SUBSCRIBER_BYTES {
            sub.queue.clear();
            sub.bytes = 0;
            sub.overflowed = true;
            continue;
        }
        sub.bytes += bytes;
        sub.queue.push_back(event.clone());
    }
}
fn estimate(event: &SubscriberEvent) -> usize {
    match event {
        SubscriberEvent::Mutation(v) => effect_bytes(&v.effect),
        SubscriberEvent::Snapshot(v, _) => serde_json::to_vec(v)
            .map(|v| v.len())
            .unwrap_or(MAX_SUBSCRIBER_BYTES),
        SubscriberEvent::StateOnly { state, .. } => {
            serde_json::to_vec(state).map(|v| v.len()).unwrap_or(1024)
        }
    }
}
fn compact_if_needed(actor: &mut SessionActor) -> Result<()> {
    if !actor.cache.journal_is_bounded()? {
        let records = actor
            .operations
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()?;
        actor.cache.compact(
            &actor
                .projection
                .snapshot_bounded(CACHE_PAGE, MAX_CONVERSATION_SNAPSHOT_BYTES),
            &records,
            &actor.latest_connector_checkpoint,
        )?;
    }
    Ok(())
}
fn restore_operations(records: &mut VecDeque<OperationRecord>, values: Vec<serde_json::Value>) {
    for record in values
        .into_iter()
        .filter_map(|value| serde_json::from_value::<OperationRecord>(value).ok())
    {
        if let Some(index) = records.iter().position(|previous| previous.id == record.id) {
            records[index] = record;
        } else {
            records.push_back(record);
        }
    }
}
/// Evicts expired and over-count records. Returns true when the count bound
/// forced out a record the client may still automatically retry, which the
/// caller must answer by rotating the operation epoch.
fn prune_operations(records: &mut VecDeque<OperationRecord>) -> bool {
    let now = crate::util::unix_millis();
    let cutoff = now.saturating_sub(OPERATION_RETENTION.as_millis() as u64);
    let retry_cutoff = now.saturating_sub(CLIENT_RETRY_HORIZON.as_millis() as u64);
    let mut evicted_retryable = false;
    let evictable = |record: &OperationRecord| {
        record.outcome != OperationOutcome::Started
            && !record
                .queue_delivery
                .as_ref()
                .is_some_and(QueueDelivery::is_live)
    };
    records.retain(|record| record.at_ms >= cutoff || !evictable(record));
    // Keep room for the next operation without evicting admitted host work.
    while records.len() >= MAX_OPERATION_RECORDS {
        let Some(index) = records.iter().position(evictable) else {
            break;
        };
        let dropped = records.remove(index).expect("selected operation exists");
        evicted_retryable |= dropped.at_ms >= retry_cutoff;
    }
    evicted_retryable
}

/// Replaces the operation epoch, re-bases every subscriber on a snapshot, and
/// persists the new base so a restart cannot resurrect the old epoch.
fn rotate_operation_epoch(actor: &mut SessionActor) -> Result<()> {
    actor
        .projection
        .rotate_operation_epoch(OperationEpoch::fresh());
    let records = actor
        .operations
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()?;
    actor.cache.compact(
        &actor
            .projection
            .snapshot_bounded(CACHE_PAGE, MAX_CONVERSATION_SNAPSHOT_BYTES),
        &records,
        &actor.latest_connector_checkpoint,
    )?;
    let snapshot = actor
        .projection
        .snapshot_bounded(SNAPSHOT_PAGE, MAX_CONVERSATION_SNAPSHOT_BYTES);
    fanout(
        actor,
        SubscriberEvent::Snapshot(snapshot, SnapshotCause::OperationEpoch),
    );
    Ok(())
}

/// Stable digest of an action id and its canonical payload.
fn action_digest(action: &ConnectorAction) -> String {
    use sha2::Digest;
    let mut digest = sha2::Sha256::new();
    digest.update(action.id.as_bytes());
    digest.update([0]);
    digest.update(canonical_json(&action.payload).as_bytes());
    format!("{:x}", digest.finalize())
}

fn canonical_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort();
            let entries: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap_or_default(),
                        canonical_json(&map[key])
                    )
                })
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        serde_json::Value::Array(items) => {
            let entries: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", entries.join(","))
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use crate::conversation::{
        ActionDescriptor, CheckpointDelta, ConnectorIdentity, ConnectorMutation, Detection,
        MessageRole, MessageStatus, ObservedItem, PollBudget, PollResult, ACTION_SEND_MESSAGE,
    };

    struct FakeConnector;
    impl Connector for FakeConnector {
        fn detect(&self) -> Detection {
            Detection::Supported(ConnectorIdentity {
                id: "fake".into(),
                version: "1".into(),
            })
        }
        fn poll(&mut self, _: PollBudget) -> Result<PollResult> {
            Ok(PollResult {
                has_more_source_work: false,
                mutations: vec![],
                checkpoint_delta: CheckpointDelta {
                    source_offsets: vec![],
                    active_branch_delta: vec![],
                    connector_state: None,
                },
            })
        }
        fn actions(&self) -> Vec<ActionDescriptor> {
            [
                ACTION_SEND_MESSAGE,
                super::super::ACTION_STEER_MESSAGE,
                super::super::ACTION_WITHDRAW_MESSAGE,
            ]
            .map(|id| ActionDescriptor {
                id: id.into(),
                required_grant: Grant::Interact,
                enabled: true,
                reason: None,
            })
            .into()
        }
        fn apply(&mut self, _: ConnectorAction, _: Duration) -> Result<ApplyResult> {
            Ok(ApplyResult::Accepted { correlation: None })
        }
        fn checkpoint_snapshot(&self) -> Result<Vec<u8>> {
            Ok(vec![])
        }
    }

    struct OversizeConnector;
    impl Connector for OversizeConnector {
        fn detect(&self) -> Detection {
            FakeConnector.detect()
        }
        fn poll(&mut self, _: PollBudget) -> Result<PollResult> {
            Ok(PollResult {
                has_more_source_work: true,
                mutations: vec![ConnectorMutation::Upsert(ObservedItem {
                    parent_subagent_id: None,
                    id: ConversationItemId::native("large"),
                    created_at: "2026-09-25T08:38:00Z".into(),
                    kind: super::super::ConversationItemKind::Message {
                        role: MessageRole::User,
                        text: "x".repeat(MAX_CONVERSATION_ITEM_BYTES),
                        status: MessageStatus::Observed,
                    },
                })],
                checkpoint_delta: CheckpointDelta {
                    source_offsets: vec![],
                    active_branch_delta: vec![],
                    connector_state: None,
                },
            })
        }
        fn actions(&self) -> Vec<ActionDescriptor> {
            FakeConnector.actions()
        }
        fn apply(&mut self, action: ConnectorAction, deadline: Duration) -> Result<ApplyResult> {
            FakeConnector.apply(action, deadline)
        }
        fn checkpoint_snapshot(&self) -> Result<Vec<u8>> {
            FakeConnector.checkpoint_snapshot()
        }
    }

    struct LaneConnector {
        slow_poll: bool,
    }
    impl Connector for LaneConnector {
        fn detect(&self) -> Detection {
            Detection::Supported(ConnectorIdentity {
                id: "lanes".into(),
                version: "1".into(),
            })
        }
        fn poll(&mut self, _: PollBudget) -> Result<PollResult> {
            if self.slow_poll {
                std::thread::sleep(Duration::from_millis(250));
            }
            Ok(PollResult {
                has_more_source_work: false,
                mutations: vec![],
                checkpoint_delta: CheckpointDelta {
                    source_offsets: vec![],
                    active_branch_delta: vec![],
                    connector_state: None,
                },
            })
        }
        fn actions(&self) -> Vec<ActionDescriptor> {
            vec![ActionDescriptor {
                id: ACTION_SEND_MESSAGE.into(),
                required_grant: Grant::Interact,
                enabled: true,
                reason: None,
            }]
        }
        fn apply(&mut self, _: ConnectorAction, _: Duration) -> Result<ApplyResult> {
            Ok(ApplyResult::Accepted { correlation: None })
        }
        fn checkpoint_snapshot(&self) -> Result<Vec<u8>> {
            Ok(vec![])
        }
    }
    fn item(id: &str) -> ConnectorMutation {
        ConnectorMutation::Upsert(ObservedItem {
            parent_subagent_id: None,
            id: ConversationItemId::native(id),
            created_at: "now".into(),
            kind: super::super::ConversationItemKind::Message {
                role: MessageRole::Assistant,
                text: id.into(),
                status: MessageStatus::Complete,
            },
        })
    }
    #[test]
    fn shared_actor_enforces_grants_epochs_and_overflow() {
        let temp = tempfile::tempdir().unwrap();
        let hub = ConversationHub::new(temp.path()).unwrap();
        let id = ConversationId::new("ses_test");
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let (observe, snapshot) = hub.subscribe(&id, Grant::Observe).unwrap();
        let (healthy, _) = hub.subscribe(&id, Grant::Interact).unwrap();
        let action = ConnectorAction {
            id: ACTION_SEND_MESSAGE.into(),
            payload: json!({"text":"x"}),
        };
        assert!(matches!(
            hub.begin_action(
                &id,
                observe,
                &snapshot.operation_epoch,
                "op-observe".into(),
                &action
            )
            .unwrap(),
            OperationOutcome::Refused { .. }
        ));
        assert!(matches!(
            hub.begin_action(
                &id,
                healthy,
                &OperationEpoch::new("old"),
                "op-old".into(),
                &action
            )
            .unwrap(),
            OperationOutcome::Refused { .. }
        ));
        for n in 0..=MAX_SUBSCRIBER_MESSAGES {
            hub.apply_poll(&id, vec![item(&format!("m{n}"))]).unwrap();
        }
        assert!(matches!(
            hub.drain(&id, observe).as_slice(),
            [SubscriberEvent::Snapshot(_, SnapshotCause::Overflow)]
        ));
        assert!(!hub.drain(&id, healthy).is_empty());

        // Repeated pressure inside the recovery window degrades to state-only
        // instead of enqueueing another payload larger than the mutations.
        for n in 0..=MAX_SUBSCRIBER_MESSAGES {
            hub.apply_poll(&id, vec![item(&format!("again-{n}"))])
                .unwrap();
        }
        assert!(matches!(
            hub.drain(&id, observe).as_slice(),
            [SubscriberEvent::StateOnly { .. }]
        ));
        assert!(!hub.drain(&id, healthy).is_empty());
    }

    #[test]
    fn full_batch_rejection_preserves_projection_operations_and_checkpoint() {
        let temp = tempfile::tempdir().unwrap();
        let hub = ConversationHub::new(temp.path()).unwrap();
        let id = ConversationId::new("ses_full_batch");
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let (subscriber, before) = hub.subscribe(&id, Grant::Interact).unwrap();
        let action = ConnectorAction {
            id: ACTION_SEND_MESSAGE.into(),
            payload: json!({"text": "hello"}),
        };
        hub.begin_action(
            &id,
            subscriber,
            &before.operation_epoch,
            "op-reconcile".into(),
            &action,
        )
        .unwrap();
        hub.finish_action(
            &id,
            "op-reconcile",
            Ok(ApplyResult::Accepted { correlation: None }),
        )
        .unwrap();
        hub.drain(&id, subscriber);
        let before = hub.snapshot(&id, 10).unwrap();
        let (checkpoint, operations) = {
            let inner = hub.inner.lock().unwrap();
            let actor = &inner.sessions[&id];
            (
                actor.latest_connector_checkpoint.clone(),
                serde_json::to_value(&actor.operations).unwrap(),
            )
        };
        let delta = CheckpointDelta {
            source_offsets: vec![],
            active_branch_delta: vec![],
            connector_state: Some(vec![42; MAX_CONVERSATION_BATCH_BYTES]),
        };
        let observed = ConnectorMutation::Upsert(ObservedItem {
            parent_subagent_id: None,
            id: ConversationItemId::native("observed"),
            created_at: "now".into(),
            kind: super::super::ConversationItemKind::Message {
                role: MessageRole::User,
                text: "hello".into(),
                status: MessageStatus::Observed,
            },
        });
        assert!(hub
            .apply_poll_with_checkpoint(&id, vec![observed], Some(delta), Some(vec![99]))
            .is_err());
        assert_eq!(hub.snapshot(&id, 10).unwrap(), before);
        assert!(hub.drain(&id, subscriber).is_empty());
        let inner = hub.inner.lock().unwrap();
        let actor = &inner.sessions[&id];
        assert_eq!(actor.latest_connector_checkpoint, checkpoint);
        assert_eq!(serde_json::to_value(&actor.operations).unwrap(), operations);
        let (_, _, _, batches) = actor.cache.load().unwrap().unwrap();
        assert!(!batches.iter().any(|batch| batch.checkpoint_delta.is_some()));
    }

    #[test]
    fn item_and_snapshot_byte_budgets_are_enforced_before_persistence() {
        let temp = tempfile::tempdir().unwrap();
        let hub = ConversationHub::new(temp.path()).unwrap();
        let id = ConversationId::new("ses_budgets");
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let oversized = ConnectorMutation::Upsert(ObservedItem {
            parent_subagent_id: None,
            id: ConversationItemId::native("oversized"),
            created_at: "now".into(),
            kind: super::super::ConversationItemKind::Message {
                role: MessageRole::Assistant,
                text: "x".repeat(MAX_CONVERSATION_ITEM_BYTES),
                status: MessageStatus::Complete,
            },
        });
        assert!(hub.apply_poll(&id, vec![oversized]).is_err());
        assert_eq!(hub.snapshot(&id, 10).unwrap().revision, Revision::zero());

        for n in 0..80 {
            hub.apply_poll(
                &id,
                vec![ConnectorMutation::Upsert(ObservedItem {
                    parent_subagent_id: None,
                    id: ConversationItemId::native(format!("bounded-{n}")),
                    created_at: "now".into(),
                    kind: super::super::ConversationItemKind::Message {
                        role: MessageRole::Assistant,
                        text: "x".repeat(8 * 1024),
                        status: MessageStatus::Complete,
                    },
                })],
            )
            .unwrap();
        }
        let snapshot = hub.snapshot(&id, 100).unwrap();
        assert!(serde_json::to_vec(&snapshot).unwrap().len() <= MAX_CONVERSATION_SNAPSHOT_BYTES);
        assert!(snapshot.has_more_before);
    }
    #[test]
    fn resume_replays_retained_mutations_and_re_bases_when_it_cannot() {
        let temp = tempfile::tempdir().unwrap();
        let hub = ConversationHub::new(temp.path()).unwrap();
        let id = ConversationId::new("ses_resume");
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let (_, snapshot) = hub.subscribe(&id, Grant::Observe).unwrap();
        let generation = snapshot.generation;
        let epoch = snapshot.operation_epoch.clone();
        let total = MAX_RETAINED_MUTATIONS + 10;
        for n in 0..total {
            hub.apply_poll(&id, vec![item(&format!("m{n}"))]).unwrap();
        }
        let current = Revision::new(total as u64);

        // One revision behind, well inside retention: replay only the gap.
        let (_, outcome) = hub
            .subscribe_at(
                &id,
                Grant::Observe,
                ResumePosition {
                    generation: Some(generation),
                    after_revision: Some(Revision::new(current.get() - 2)),
                    operation_epoch: Some(epoch.clone()),
                },
            )
            .unwrap();
        let SubscribeOutcome::Resumed(missing) = outcome else {
            panic!("a fresh position inside retention must resume");
        };
        assert_eq!(missing.len(), 2);
        assert_eq!(missing[1].revision, current);

        // Older than retention: a snapshot, because a partial replay would
        // silently drop revisions the client can never request again.
        let cases = [
            (
                ResumePosition {
                    generation: Some(generation),
                    after_revision: Some(Revision::new(1)),
                    operation_epoch: Some(epoch.clone()),
                },
                SnapshotCause::Overflow,
            ),
            (
                ResumePosition {
                    generation: Some(generation.next()),
                    after_revision: Some(current),
                    operation_epoch: Some(epoch.clone()),
                },
                SnapshotCause::Generation,
            ),
            (
                ResumePosition {
                    generation: Some(generation),
                    after_revision: Some(current),
                    operation_epoch: Some(OperationEpoch::new("replaced")),
                },
                SnapshotCause::OperationEpoch,
            ),
            (
                ResumePosition {
                    generation: Some(generation),
                    after_revision: Some(current),
                    operation_epoch: Some(epoch.clone()),
                },
                SnapshotCause::Initial,
            ),
            (ResumePosition::default(), SnapshotCause::Initial),
        ];
        for (position, expected) in cases {
            let (_, outcome) = hub.subscribe_at(&id, Grant::Observe, position).unwrap();
            let SubscribeOutcome::Snapshot {
                snapshot, cause, ..
            } = outcome
            else {
                panic!("expected a snapshot for {expected:?}");
            };
            assert_eq!(cause, expected);
            // An operation-epoch mismatch never changes the generation.
            assert_eq!(snapshot.generation, generation);
        }
    }

    #[test]
    fn only_one_task_ever_observes_a_session() {
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;

        let temp = tempfile::tempdir().unwrap();
        let hub = ConversationHub::new(temp.path()).unwrap();
        let id = ConversationId::new("ses_observe");
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        hub.subscribe(&id, Grant::Observe).unwrap();
        hub.subscribe(&id, Grant::Observe).unwrap();
        assert!(hub.request_observation(&id).unwrap());
        assert!(
            !hub.request_observation(&id).unwrap(),
            "a second subscriber must share"
        );
        assert!(!hub.request_observation(&id).unwrap());
        assert!(hub.retry_observation_after_error(&id));
        let wake = hub.inner.lock().unwrap().sessions[&id]
            .observation
            .as_ref()
            .unwrap()
            .wake
            .clone();
        let (source, peer) = UnixStream::pair().unwrap();
        drop(peer); // EOF is readable and must stay pending through a Chat wake.
        assert!(!wake.wait(Duration::ZERO, Some(source.as_fd())).unwrap());
        assert!(hub.begin_observation_poll(&id).unwrap());
        assert!(wake.wait(Duration::ZERO, Some(source.as_fd())).unwrap());
        assert!(!hub.retry_observation_after_error(&id));
        assert!(hub.request_observation(&id).unwrap());
    }

    #[tokio::test]
    async fn idle_poll_does_not_append_an_empty_checkpoint_batch() {
        let temp = tempfile::tempdir().unwrap();
        let hub = ConversationHub::new(temp.path()).unwrap();
        let id = ConversationId::new("ses_idle");
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let journal = temp.path().join("conversations/ses_idle/transitions.jsonl");
        let before = std::fs::read(&journal).unwrap();
        hub.poll_once(
            id,
            PollBudget {
                max_records: 64,
                max_bytes: crate::conversation::MAX_CONVERSATION_BATCH_BYTES,
                deadline: Duration::from_secs(1),
            },
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(journal).unwrap(), before);
    }

    #[tokio::test]
    async fn rejected_observation_batch_exits_starting_state() {
        let temp = tempfile::tempdir().unwrap();
        let hub = ConversationHub::new(temp.path()).unwrap();
        let id = ConversationId::new("ses_oversize");
        assert_eq!(hub.phase(&id), None);
        hub.watch(
            id.clone(),
            Box::new(OversizeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        assert_eq!(hub.phase(&id), Some(ConversationPhase::Starting));
        let has_more = hub
            .poll_once(
                id.clone(),
                PollBudget {
                    max_records: 1,
                    max_bytes: crate::conversation::MAX_CONVERSATION_BATCH_BYTES,
                    deadline: Duration::from_secs(1),
                },
            )
            .await
            .unwrap();
        assert!(!has_more, "a rejected batch cannot request another poll");
        let state = hub.snapshot(&id, 0).unwrap().state;
        assert_eq!(hub.phase(&id), Some(ConversationPhase::Unavailable));
        assert_eq!(state.phase, ConversationPhase::Unavailable);
        assert!(state
            .send_message
            .reason
            .as_deref()
            .unwrap()
            .contains("conversation item exceeds aggregate byte budget"));
    }

    #[tokio::test]
    async fn production_factory_keeps_actions_independent_of_a_slow_observer() {
        let temp = tempfile::tempdir().unwrap();
        let created = Arc::new(AtomicUsize::new(0));
        let factory_count = created.clone();
        let hub = ConversationHub::with_connector_factory(
            temp.path(),
            Arc::new(move |_| {
                Box::new(LaneConnector {
                    slow_poll: factory_count.fetch_add(1, AtomicOrdering::SeqCst) == 0,
                })
            }),
        )
        .unwrap();
        let id = ConversationId::new("ses_lanes");
        hub.ensure_watched(&id).unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        let polling_hub = hub.clone();
        let polling_id = id.clone();
        let poll = tokio::spawn(async move {
            polling_hub
                .poll_once(
                    polling_id,
                    PollBudget {
                        max_records: 1,
                        max_bytes: crate::conversation::MAX_CONVERSATION_BATCH_BYTES,
                        deadline: Duration::from_secs(1),
                    },
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let outcome = hub
            .dispatch_action(
                id,
                subscriber,
                snapshot.operation_epoch,
                "op-independent".into(),
                ConnectorAction {
                    id: ACTION_SEND_MESSAGE.into(),
                    payload: json!({"text":"hello"}),
                },
                Duration::from_millis(100),
            )
            .await
            .unwrap();
        assert!(matches!(
            outcome,
            OperationOutcome::Accepted {
                correlation: Some(_)
            }
        ));
        poll.await.unwrap().unwrap();
    }

    #[test]
    fn restart_turns_started_operation_ambiguous() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_restart");
        let epoch;
        {
            let hub = ConversationHub::new(temp.path()).unwrap();
            hub.watch(
                id.clone(),
                Box::new(FakeConnector),
                ConversationState::starting(None),
            )
            .unwrap();
            let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
            epoch = snapshot.operation_epoch;
            let action = ConnectorAction {
                id: ACTION_SEND_MESSAGE.into(),
                payload: json!({}),
            };
            assert_eq!(
                hub.begin_action(&id, subscriber, &epoch, "op".into(), &action)
                    .unwrap(),
                OperationOutcome::Started
            );
        }
        let hub = ConversationHub::new(temp.path()).unwrap();
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        let action = ConnectorAction {
            id: ACTION_SEND_MESSAGE.into(),
            payload: json!({}),
        };
        assert_eq!(snapshot.operation_epoch, epoch);
        assert_eq!(
            hub.begin_action(&id, subscriber, &epoch, "op".into(), &action)
                .unwrap(),
            OperationOutcome::Ambiguous
        );
    }

    #[test]
    fn accepted_send_atomically_publishes_and_reconciles_a_canonical_item() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_submitted");
        let hub = ConversationHub::new(temp.path()).unwrap();
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        let action = ConnectorAction {
            id: ACTION_SEND_MESSAGE.into(),
            payload: json!({"text":"same text"}),
        };
        assert_eq!(
            hub.begin_action(
                &id,
                subscriber,
                &snapshot.operation_epoch,
                "op-canonical".into(),
                &action,
            )
            .unwrap(),
            OperationOutcome::Started
        );
        let accepted = hub
            .finish_action(
                &id,
                "op-canonical",
                Ok(ApplyResult::Accepted { correlation: None }),
            )
            .unwrap();
        let OperationOutcome::Accepted {
            correlation: Some(item_id),
        } = accepted
        else {
            panic!("accepted send must return its durable item id");
        };
        let submitted = hub.snapshot(&id, 10).unwrap();
        assert_eq!(submitted.items.len(), 1);
        assert_eq!(submitted.items[0].id, item_id);
        assert!(matches!(
            submitted.items[0].kind,
            super::super::ConversationItemKind::Message {
                status: MessageStatus::Submitted,
                ..
            }
        ));

        hub.apply_poll(
            &id,
            vec![ConnectorMutation::Upsert(ObservedItem {
                parent_subagent_id: None,
                id: ConversationItemId::native("agent-native-id"),
                created_at: "now".into(),
                kind: super::super::ConversationItemKind::Message {
                    role: MessageRole::User,
                    text: "same text".into(),
                    status: MessageStatus::Observed,
                },
            })],
        )
        .unwrap();
        let observed = hub.snapshot(&id, 10).unwrap();
        assert_eq!(observed.items.len(), 1);
        assert_eq!(observed.items[0].id, item_id);
        assert!(matches!(
            observed.items[0].kind,
            super::super::ConversationItemKind::Message {
                status: MessageStatus::Observed,
                ..
            }
        ));
    }

    #[test]
    fn queued_send_atomically_publishes_and_reconciles_a_canonical_item() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_submitted");
        let hub = ConversationHub::new(temp.path()).unwrap();
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        let action = ConnectorAction {
            id: ACTION_SEND_MESSAGE.into(),
            payload: json!({"text":"same text"}),
        };
        assert_eq!(
            hub.begin_action(
                &id,
                subscriber,
                &snapshot.operation_epoch,
                "op-canonical".into(),
                &action,
            )
            .unwrap(),
            OperationOutcome::Started
        );
        let accepted = hub
            .finish_action(
                &id,
                "op-canonical",
                Ok(ApplyResult::Queued { correlation: None }),
            )
            .unwrap();
        let OperationOutcome::Queued {
            correlation: Some(item_id),
        } = accepted
        else {
            panic!("accepted send must return its durable item id");
        };
        let submitted = hub.snapshot(&id, 10).unwrap();
        assert_eq!(submitted.items.len(), 1);
        assert_eq!(submitted.items[0].id, item_id);
        assert!(matches!(
            submitted.items[0].kind,
            super::super::ConversationItemKind::Message {
                status: MessageStatus::Queued,
                ..
            }
        ));

        hub.apply_poll(
            &id,
            vec![ConnectorMutation::Upsert(ObservedItem {
                parent_subagent_id: None,
                id: ConversationItemId::native("agent-native-id"),
                created_at: "now".into(),
                kind: super::super::ConversationItemKind::Message {
                    role: MessageRole::User,
                    text: "same text".into(),
                    status: MessageStatus::Observed,
                },
            })],
        )
        .unwrap();
        let observed = hub.snapshot(&id, 10).unwrap();
        assert_eq!(observed.items.len(), 1);
        assert_eq!(observed.items[0].id, item_id);
        assert!(matches!(
            observed.items[0].kind,
            super::super::ConversationItemKind::Message {
                status: MessageStatus::Observed,
                ..
            }
        ));
    }

    #[test]
    fn host_delivery_is_source_bound_even_before_receipt_and_after_reconnect() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_owned_queue");
        let hub = ConversationHub::new(temp.path()).unwrap();
        let state = ConversationState::starting(None);
        hub.watch(id.clone(), Box::new(FakeConnector), state.clone())
            .unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        let epoch = snapshot.operation_epoch;
        let action = ConnectorAction {
            id: ACTION_SEND_MESSAGE.into(),
            payload: json!({"text":"same text"}),
        };
        let queue = |op: &str| {
            assert_eq!(
                hub.begin_action(&id, subscriber, &epoch, op.into(), &action)
                    .unwrap(),
                OperationOutcome::Started
            );
            canonical_item_id(&epoch, op)
        };
        let first = queue("first");
        assert_eq!(
            hub.finish_action(&id, "first", Ok(ApplyResult::HostQueued))
                .unwrap(),
            OperationOutcome::Queued {
                correlation: Some(first.clone())
            }
        );

        let second = queue("second");
        let source = ConversationItemId::native("second-provider-row");
        let delivered = ConnectorMutation::QueueUpdate {
            item_id: second.clone(),
            delivery: QueueDelivery::Delivered {
                source_item_id: source.clone(),
            },
        };
        let terminal = ConversationItemId::native("terminal");
        hub.apply_poll(
            &id,
            vec![
                message_mutation(
                    terminal.clone(),
                    MessageRole::User,
                    "same text".into(),
                    MessageStatus::Observed,
                    None,
                ),
                delivered.clone(),
                delivered.clone(),
                message_mutation(
                    source.clone(),
                    MessageRole::User,
                    "same text".into(),
                    MessageStatus::Observed,
                    None,
                ),
            ],
        )
        .unwrap();
        let expected = OperationOutcome::Accepted {
            correlation: Some(second.clone()),
        };
        assert_eq!(
            hub.finish_action(&id, "second", Ok(ApplyResult::HostQueued))
                .unwrap(),
            expected
        );

        // Replay the uncompacted journal, including Started, observation and receipt.
        drop(hub);
        let hub = ConversationHub::new(temp.path()).unwrap();
        hub.watch(id.clone(), Box::new(FakeConnector), state)
            .unwrap();
        let (subscriber, _) = hub.subscribe(&id, Grant::Interact).unwrap();
        assert_eq!(
            hub.operation_status(&id, subscriber, "second"),
            Some(expected.clone())
        );
        assert_eq!(
            hub.begin_action(&id, subscriber, &epoch, "second".into(), &action)
                .unwrap(),
            expected
        );
        hub.apply_poll(
            &id,
            vec![
                delivered,
                ConnectorMutation::QueueUpdate {
                    item_id: first.clone(),
                    delivery: QueueDelivery::Delivered {
                        source_item_id: source,
                    },
                },
            ],
        )
        .unwrap();

        let items = hub.snapshot(&id, 10).unwrap().items;
        assert_eq!(
            items.iter().map(|item| &item.id).collect::<Vec<_>>(),
            vec![&first, &terminal, &second]
        );
        assert!(matches!(
            items[0].kind,
            super::super::ConversationItemKind::Message {
                status: MessageStatus::HostQueue(QueueDelivery::Held),
                ..
            }
        ));
        assert!(matches!(
            items[2].kind,
            super::super::ConversationItemKind::Message {
                status: MessageStatus::HostQueue(QueueDelivery::Delivered { .. }),
                ..
            }
        ));
    }

    #[test]
    fn codex_owner_loss_returns_held_text_and_keeps_claimed_delivery_uncertain() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_lost_codex_queue");
        let hub = ConversationHub::new(temp.path()).unwrap();
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        let epoch = snapshot.operation_epoch;
        for operation in ["claimed", "held"] {
            assert_eq!(
                hub.begin_action(
                    &id,
                    subscriber,
                    &epoch,
                    operation.into(),
                    &ConnectorAction {
                        id: ACTION_SEND_MESSAGE.into(),
                        payload: json!({"text":operation}),
                    },
                )
                .unwrap(),
                OperationOutcome::Started,
            );
            hub.finish_action(&id, operation, Ok(ApplyResult::HostQueued))
                .unwrap();
        }
        hub.apply_poll(
            &id,
            vec![
                ConnectorMutation::QueueUpdate {
                    item_id: canonical_item_id(&epoch, "claimed"),
                    delivery: QueueDelivery::HandoffPending,
                },
                ConnectorMutation::QueueOwnerLost,
                ConnectorMutation::QueueOwnerLost,
            ],
        )
        .unwrap();
        let items = hub.snapshot(&id, 10).unwrap().items;
        assert!(
            matches!(&items[0].kind, super::super::ConversationItemKind::Message {
            text, status: MessageStatus::HostQueue(QueueDelivery::Uncertain), ..
        } if text == "claimed")
        );
        assert!(
            matches!(&items[1].kind, super::super::ConversationItemKind::Message {
            text, status: MessageStatus::HostQueue(QueueDelivery::Refused { .. }), ..
        } if text == "held")
        );
    }

    #[test]
    fn accepted_owned_steer_cannot_claim_an_equal_text_provider_row() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_owned_steer");
        let hub = ConversationHub::new(temp.path()).unwrap();
        let mut state = ConversationState::starting(None);
        state.can_withdraw = true;
        state.steer_turn_id = Some("turn".into());
        hub.watch(id.clone(), Box::new(FakeConnector), state)
            .unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        let epoch = snapshot.operation_epoch;
        let text = "identical follow-up";
        let item = canonical_item_id(&epoch, "send");
        assert_eq!(
            hub.begin_action(
                &id,
                subscriber,
                &epoch,
                "send".into(),
                &ConnectorAction {
                    id: ACTION_SEND_MESSAGE.into(),
                    payload: json!({"text": text}),
                },
            )
            .unwrap(),
            OperationOutcome::Started,
        );
        hub.finish_action(&id, "send", Ok(ApplyResult::HostQueued))
            .unwrap();
        assert_eq!(
            hub.begin_action(
                &id,
                subscriber,
                &epoch,
                "steer".into(),
                &ConnectorAction {
                    id: super::super::ACTION_STEER_MESSAGE.into(),
                    payload: json!({"queuedItemId": item.as_str(), "expectedTurnId": "turn", "text": text}),
                },
            )
            .unwrap(),
            OperationOutcome::Started,
        );
        hub.finish_action(
            &id,
            "steer",
            Ok(ApplyResult::Accepted { correlation: None }),
        )
        .unwrap();

        let source = ConversationItemId::native("equal-text-user-message");
        hub.apply_poll(
            &id,
            vec![
                ConnectorMutation::QueueUpdate {
                    item_id: item.clone(),
                    delivery: QueueDelivery::Uncertain,
                },
                message_mutation(
                    source.clone(),
                    MessageRole::User,
                    text.into(),
                    MessageStatus::Observed,
                    None,
                ),
            ],
        )
        .unwrap();
        let items = hub.snapshot(&id, 10).unwrap().items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, item);
        assert!(matches!(
            items[0].kind,
            super::super::ConversationItemKind::Message {
                status: MessageStatus::HostQueue(QueueDelivery::Uncertain),
                ..
            }
        ));
        assert_eq!(items[1].id, source);
        assert_eq!(
            hub.operation_status(&id, subscriber, "steer"),
            Some(OperationOutcome::Accepted {
                correlation: Some(item),
            }),
        );
    }

    #[test]
    fn owner_handoff_blocks_stale_mutations_and_preserves_a_late_refusal() {
        use super::super::{ACTION_STEER_MESSAGE, ACTION_WITHDRAW_MESSAGE};
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_handoff");
        let hub = ConversationHub::new(temp.path()).unwrap();
        let mut state = ConversationState::starting(None);
        state.can_withdraw = true;
        state.steer_turn_id = Some("turn".into());
        hub.watch(id.clone(), Box::new(FakeConnector), state)
            .unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        let (reader, _) = hub.subscribe(&id, Grant::Observe).unwrap();
        let epoch = snapshot.operation_epoch;
        let begin = |subscriber, epoch: &OperationEpoch, op, action: &str, payload| {
            hub.begin_action(
                &id,
                subscriber,
                epoch,
                op,
                &ConnectorAction {
                    id: action.into(),
                    payload,
                },
            )
            .unwrap()
        };
        assert_eq!(
            begin(
                subscriber,
                &epoch,
                "send".into(),
                ACTION_SEND_MESSAGE,
                json!({"text":"keep this text"})
            ),
            OperationOutcome::Started
        );
        hub.finish_action(&id, "send", Ok(ApplyResult::HostQueued))
            .unwrap();
        let item = canonical_item_id(&epoch, "send");
        let withdraw = json!({"itemId": item.as_str()});
        let steer = |turn| json!({"queuedItemId": item.as_str(), "expectedTurnId": turn, "text": "keep this text"});
        assert!(matches!(
            begin(
                reader,
                &epoch,
                "reader".into(),
                ACTION_WITHDRAW_MESSAGE,
                withdraw.clone()
            ),
            OperationOutcome::Refused { .. }
        ));
        assert!(matches!(
            begin(
                subscriber,
                &OperationEpoch::new("stale"),
                "epoch".into(),
                ACTION_WITHDRAW_MESSAGE,
                withdraw.clone()
            ),
            OperationOutcome::Refused { .. }
        ));
        assert!(matches!(
            begin(
                subscriber,
                &epoch,
                "turn".into(),
                ACTION_STEER_MESSAGE,
                steer("old-turn")
            ),
            OperationOutcome::Refused { .. }
        ));
        // A client operation reached the Hub, but the owner had claimed the row
        // before receiving the request. The owner refuses it without provider I/O.
        assert_eq!(
            begin(
                subscriber,
                &epoch,
                "edit".into(),
                ACTION_WITHDRAW_MESSAGE,
                withdraw.clone()
            ),
            OperationOutcome::Started
        );
        let update = |delivery| ConnectorMutation::QueueUpdate {
            item_id: item.clone(),
            delivery,
        };
        hub.apply_poll(&id, vec![update(QueueDelivery::HandoffPending)])
            .unwrap();
        hub.finish_action(
            &id,
            "edit",
            Ok(ApplyResult::Refused {
                reason: "already claimed".into(),
            }),
        )
        .unwrap();
        assert!(matches!(
            begin(
                subscriber,
                &epoch,
                "delete".into(),
                ACTION_WITHDRAW_MESSAGE,
                withdraw
            ),
            OperationOutcome::Refused { .. }
        ));
        assert!(matches!(
            begin(
                subscriber,
                &epoch,
                "steer".into(),
                ACTION_STEER_MESSAGE,
                steer("turn")
            ),
            OperationOutcome::Refused { .. }
        ));
        hub.apply_poll(
            &id,
            vec![
                update(QueueDelivery::Uncertain),
                update(QueueDelivery::Held),
            ],
        )
        .unwrap();
        assert_eq!(
            hub.operation_status(&id, subscriber, "send"),
            Some(OperationOutcome::Ambiguous)
        );

        let reason = "provider refused".to_owned();
        hub.apply_poll(
            &id,
            vec![update(QueueDelivery::Refused {
                reason: reason.clone(),
            })],
        )
        .unwrap();
        assert_eq!(
            hub.operation_status(&id, subscriber, "send"),
            Some(OperationOutcome::Refused {
                reason: reason.clone()
            })
        );
        let items = hub.snapshot(&id, 10).unwrap().items;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, item);
        assert!(
            matches!(&items[0].kind, super::super::ConversationItemKind::Message {
            text, status: MessageStatus::HostQueue(QueueDelivery::Refused { reason: actual }), ..
        } if text == "keep this text" && actual == &reason)
        );
    }

    #[test]
    fn owner_claim_gives_release_edit_delete_and_steer_one_winner() {
        use super::super::QueueClaim;
        for first in [QueueClaim::Handoff, QueueClaim::Withdraw] {
            let mut delivery = QueueDelivery::Held;
            assert!(delivery.claim(first));
            for later in [
                QueueClaim::Handoff,
                QueueClaim::Withdraw,
                QueueClaim::Withdraw,
                QueueClaim::Handoff,
            ] {
                assert!(!delivery.claim(later));
            }
        }
    }

    struct QueueingConnector(Arc<Mutex<Vec<ConnectorAction>>>);
    impl Connector for QueueingConnector {
        fn detect(&self) -> Detection {
            FakeConnector.detect()
        }
        fn poll(&mut self, budget: PollBudget) -> Result<PollResult> {
            FakeConnector.poll(budget)
        }
        fn actions(&self) -> Vec<ActionDescriptor> {
            FakeConnector.actions()
        }
        fn apply(&mut self, action: ConnectorAction, _: Duration) -> Result<ApplyResult> {
            self.0.lock().unwrap().push(action);
            Ok(ApplyResult::Queued { correlation: None })
        }
        fn checkpoint_snapshot(&self) -> Result<Vec<u8>> {
            Ok(vec![])
        }
    }

    #[tokio::test]
    async fn the_connector_holds_a_queued_message_under_the_id_clients_see() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_named");
        let hub = ConversationHub::new(temp.path()).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        hub.watch(
            id.clone(),
            Box::new(QueueingConnector(seen.clone())),
            ConversationState::starting(None),
        )
        .unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        let action = ConnectorAction {
            id: ACTION_SEND_MESSAGE.into(),
            payload: json!({"text": "later"}),
        };
        // The same send again is a duplicate, not a conflict.
        for _ in 0..2 {
            hub.dispatch_action(
                id.clone(),
                subscriber,
                snapshot.operation_epoch.clone(),
                "op".into(),
                action.clone(),
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let items = hub.snapshot(&id, 10).unwrap().items;
        assert_eq!(seen[0].payload["itemId"], items[0].id.as_str());
    }

    #[test]
    fn a_queued_message_is_withdrawn_or_steered_once_by_its_item_id() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_withdraw");
        let hub = ConversationHub::new(temp.path()).unwrap();
        let mut state = ConversationState::starting(None);
        state.steer_turn_id = Some("turn-1".into());
        hub.watch(id.clone(), Box::new(FakeConnector), state.clone())
            .unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        let begin = |operation: &str, action: &str, payload: serde_json::Value| {
            hub.begin_action(
                &id,
                subscriber,
                &snapshot.operation_epoch,
                operation.into(),
                &ConnectorAction {
                    id: action.into(),
                    payload,
                },
            )
            .unwrap()
        };
        let queue = |operation: &str| {
            begin(operation, ACTION_SEND_MESSAGE, json!({"text": "same text"}));
            match hub
                .finish_action(
                    &id,
                    operation,
                    Ok(ApplyResult::Queued { correlation: None }),
                )
                .unwrap()
            {
                OperationOutcome::Queued {
                    correlation: Some(item),
                } => item,
                other => panic!("expected a queued item, got {other:?}"),
            }
        };
        let accept = |operation: &str| {
            hub.finish_action(
                &id,
                operation,
                Ok(ApplyResult::Accepted { correlation: None }),
            )
            .unwrap()
        };
        let withdraw = super::super::ACTION_WITHDRAW_MESSAGE;
        let first = queue("op-1");
        let second = queue("op-2");
        let third = queue("op-3");

        // Refused until the connector says it can take a message back.
        let target = json!({"itemId": first.as_str()});
        assert!(matches!(
            begin("w-0", withdraw, target.clone()),
            OperationOutcome::Refused { .. }
        ));
        state.can_withdraw = true;
        hub.apply_poll(&id, vec![ConnectorMutation::State(state)])
            .unwrap();

        // A refusal leaves the message where it is.
        assert_eq!(
            begin("w-1", withdraw, target.clone()),
            OperationOutcome::Started
        );
        hub.finish_action(
            &id,
            "w-1",
            Ok(ApplyResult::Refused {
                reason: "no".into(),
            }),
        )
        .unwrap();
        assert_eq!(hub.snapshot(&id, 10).unwrap().items.len(), 3);

        assert_eq!(
            begin("w-2", withdraw, target.clone()),
            OperationOutcome::Started
        );
        accept("w-2");
        assert!(matches!(
            begin("w-3", withdraw, target),
            OperationOutcome::Refused { .. }
        ));

        // Steering keeps the message's row and settles it as sent.
        let steer = json!({
            "expectedTurnId": "turn-1", "text": "same text", "queuedItemId": third.as_str()
        });
        assert_eq!(
            begin("s-1", super::super::ACTION_STEER_MESSAGE, steer),
            OperationOutcome::Started
        );
        assert_eq!(
            accept("s-1"),
            OperationOutcome::Accepted {
                correlation: Some(third.clone())
            }
        );
        let items = hub.snapshot(&id, 10).unwrap().items;
        assert_eq!(
            items.iter().map(|item| &item.id).collect::<Vec<_>>(),
            vec![&second, &third]
        );
        assert!(matches!(
            items[1].kind,
            super::super::ConversationItemKind::Message {
                status: MessageStatus::Submitted,
                ..
            }
        ));
    }

    #[test]
    fn operation_ids_are_scoped_to_device_and_payload_and_receipts_to_device() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_scoped");
        let hub = ConversationHub::new(temp.path()).unwrap();
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let (phone_a, outcome) = hub
            .subscribe_device(
                &id,
                Grant::Interact,
                Some("phone-a".into()),
                ResumePosition::default(),
                InitialSnapshot::Full,
            )
            .unwrap();
        let SubscribeOutcome::Snapshot { snapshot, .. } = outcome else {
            panic!("fresh subscribers snapshot");
        };
        let epoch = snapshot.operation_epoch;
        let (phone_b, _) = hub
            .subscribe_device(
                &id,
                Grant::Interact,
                Some("phone-b".into()),
                ResumePosition::default(),
                InitialSnapshot::Full,
            )
            .unwrap();
        let action = ConnectorAction {
            id: ACTION_SEND_MESSAGE.into(),
            payload: json!({"text":"hello"}),
        };
        assert_eq!(
            hub.begin_action(&id, phone_a, &epoch, "op-1".into(), &action)
                .unwrap(),
            OperationOutcome::Started
        );
        // Another device reusing the id is a conflict, never a replay or a
        // second dispatch; the original outcome is not disclosed to it.
        assert!(matches!(
            hub.begin_action(&id, phone_b, &epoch, "op-1".into(), &action)
                .unwrap(),
            OperationOutcome::Refused { .. }
        ));
        assert_eq!(hub.operation_status(&id, phone_b, "op-1"), None);
        // The same device with a different payload is also a conflict.
        let other = ConnectorAction {
            id: ACTION_SEND_MESSAGE.into(),
            payload: json!({"text":"different"}),
        };
        assert!(matches!(
            hub.begin_action(&id, phone_a, &epoch, "op-1".into(), &other)
                .unwrap(),
            OperationOutcome::Refused { .. }
        ));
        // The owner's receipt is readable without redispatch: in flight
        // reads as ambiguous, and unknown ids are exactly that.
        assert_eq!(
            hub.operation_status(&id, phone_a, "op-1"),
            Some(OperationOutcome::Ambiguous)
        );
        assert_eq!(hub.operation_status(&id, phone_a, "op-never"), None);
        hub.finish_action(&id, "op-1", Ok(ApplyResult::Accepted { correlation: None }))
            .unwrap();
        assert!(matches!(
            hub.operation_status(&id, phone_a, "op-1"),
            Some(OperationOutcome::Accepted { .. })
        ));
        // Reusing the exact id and payload from the same device returns the
        // recorded outcome rather than executing again.
        assert!(matches!(
            hub.begin_action(&id, phone_a, &epoch, "op-1".into(), &action)
                .unwrap(),
            OperationOutcome::Accepted { .. }
        ));
    }

    #[test]
    fn count_eviction_inside_the_retry_horizon_rotates_the_epoch() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_evict");
        let hub = ConversationHub::new(temp.path()).unwrap();
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        let epoch = snapshot.operation_epoch;
        let action = ConnectorAction {
            id: ACTION_SEND_MESSAGE.into(),
            payload: json!({}),
        };
        for index in 0..MAX_OPERATION_RECORDS {
            assert_eq!(
                hub.begin_action(&id, subscriber, &epoch, format!("op-{index}"), &action)
                    .unwrap(),
                OperationOutcome::Started
            );
            hub.finish_action(
                &id,
                &format!("op-{index}"),
                Ok(ApplyResult::Refused {
                    reason: "test".into(),
                }),
            )
            .unwrap();
        }
        let _ = hub.drain(&id, subscriber);
        // One more forces the oldest, still-retryable record out. Rather than
        // let "op-0" look new, the epoch moves and this attempt is refused.
        assert!(matches!(
            hub.begin_action(&id, subscriber, &epoch, "op-overflow".into(), &action)
                .unwrap(),
            OperationOutcome::Refused { .. }
        ));
        let events = hub.drain(&id, subscriber);
        assert!(events.iter().any(|event| matches!(
            event,
            SubscriberEvent::Snapshot(_, SnapshotCause::OperationEpoch)
        )));
        let current = hub.snapshot(&id, 0).unwrap().operation_epoch;
        assert_ne!(current, epoch);
        assert!(matches!(
            hub.begin_action(&id, subscriber, &epoch, "op-0".into(), &action)
                .unwrap(),
            OperationOutcome::Refused { .. }
        ));
        // The rotated epoch survives a restart: the persisted base carries it.
        drop(hub);
        let hub = ConversationHub::new(temp.path()).unwrap();
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let (_, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        assert_eq!(snapshot.operation_epoch, current);
    }

    #[test]
    fn corrupt_operation_journal_rotates_epoch_before_any_retry_can_dispatch() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_corrupt");
        let old_epoch;
        {
            let hub = ConversationHub::new(temp.path()).unwrap();
            hub.watch(
                id.clone(),
                Box::new(FakeConnector),
                ConversationState::starting(None),
            )
            .unwrap();
            let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
            old_epoch = snapshot.operation_epoch;
            hub.begin_action(
                &id,
                subscriber,
                &old_epoch,
                "old-operation".into(),
                &ConnectorAction {
                    id: ACTION_SEND_MESSAGE.into(),
                    payload: json!({}),
                },
            )
            .unwrap();
        }

        let journal = temp
            .path()
            .join("conversations/ses_corrupt/transitions.jsonl");
        let contents = std::fs::read_to_string(&journal).unwrap();
        let (header, records) = contents.split_once('\n').unwrap();
        std::fs::write(&journal, format!("{header}\n{{corrupt\n{records}")).unwrap();

        let hub = ConversationHub::new(temp.path()).unwrap();
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();
        let (subscriber, snapshot) = hub.subscribe(&id, Grant::Interact).unwrap();
        assert_ne!(snapshot.operation_epoch, old_epoch);
        assert!(matches!(
            hub.begin_action(
                &id,
                subscriber,
                &old_epoch,
                "old-operation".into(),
                &ConnectorAction {
                    id: ACTION_SEND_MESSAGE.into(),
                    payload: json!({}),
                },
            )
            .unwrap(),
            OperationOutcome::Refused { .. }
        ));
    }

    /// A state-only first snapshot is the ordinary snapshot minus its items:
    /// the same atomic decision, position, epoch and state, on a populated
    /// history, and it never changes resume replay or a later resync.
    #[test]
    fn state_only_initial_snapshot_matches_the_full_one_without_items() {
        let temp = tempfile::tempdir().unwrap();
        let id = ConversationId::new("ses_state_only");
        let hub = ConversationHub::new(temp.path()).unwrap();
        hub.watch(
            id.clone(),
            Box::new(FakeConnector),
            ConversationState::starting(None),
        )
        .unwrap();

        // An empty transcript has nothing before it either way.
        let (_, outcome) = hub
            .subscribe_device(
                &id,
                Grant::Interact,
                Some("runner".into()),
                ResumePosition::default(),
                InitialSnapshot::StateOnly,
            )
            .unwrap();
        let SubscribeOutcome::Snapshot {
            snapshot,
            items_omitted,
            ..
        } = outcome
        else {
            panic!("fresh subscribers snapshot");
        };
        assert!(items_omitted);
        assert!(snapshot.items.is_empty());
        assert!(!snapshot.has_more_before);

        let total = SNAPSHOT_PAGE + 50;
        for n in 0..total {
            hub.apply_poll(&id, vec![item(&format!("m{n:03}"))])
                .unwrap();
        }

        let subscribe = |initial, position| {
            hub.subscribe_device(
                &id,
                Grant::Interact,
                Some("runner".into()),
                position,
                initial,
            )
            .unwrap()
        };
        let (_, full) = subscribe(InitialSnapshot::Full, ResumePosition::default());
        let (state_only_key, lean) =
            subscribe(InitialSnapshot::StateOnly, ResumePosition::default());
        let SubscribeOutcome::Snapshot {
            snapshot: full,
            cause: full_cause,
            items_omitted: full_omitted,
        } = full
        else {
            panic!("fresh subscribers snapshot");
        };
        let SubscribeOutcome::Snapshot {
            snapshot: lean,
            cause: lean_cause,
            items_omitted: lean_omitted,
        } = lean
        else {
            panic!("fresh subscribers snapshot");
        };
        assert!(!full_omitted);
        assert_eq!(full.items.len(), SNAPSHOT_PAGE);
        assert!(full.has_more_before);
        assert!(lean_omitted);
        assert!(lean.items.is_empty());
        // Items exist, so a client paging after a state-only open is told so.
        assert!(lean.has_more_before);
        assert_eq!(lean_cause, full_cause);
        assert_eq!(lean_cause, SnapshotCause::Initial);
        assert_eq!(lean.generation, full.generation);
        assert_eq!(lean.revision, full.revision);
        assert_eq!(lean.revision, Revision::new(total as u64));
        assert_eq!(lean.operation_epoch, full.operation_epoch);
        assert_eq!(lean.state, full.state);

        // History pages from above the newest ordinal reach the newest items.
        let (page, more) = hub
            .history(&id, Ordinal::boundary((1u64 << 53) - 1), 10)
            .unwrap();
        assert_eq!(page.len(), 10);
        assert_eq!(
            page.last().unwrap().id.as_str(),
            full.items.last().unwrap().id.as_str()
        );
        assert!(more);

        let generation = lean.generation;
        let epoch = lean.operation_epoch.clone();
        let at = |after: u64, epoch: &OperationEpoch, generation| ResumePosition {
            generation: Some(generation),
            after_revision: Some(Revision::new(after)),
            operation_epoch: Some(epoch.clone()),
        };
        // A covered resume replays its mutations whatever the opt-in says.
        let (_, outcome) = subscribe(
            InitialSnapshot::StateOnly,
            at(total as u64 - 2, &epoch, generation),
        );
        let SubscribeOutcome::Resumed(missing) = outcome else {
            panic!("a covered position resumes");
        };
        assert_eq!(missing.len(), 2);
        // Every snapshot the upgrade can choose honours the opt-in.
        for (position, expected) in [
            (at(total as u64, &epoch, generation), SnapshotCause::Initial),
            (
                at(total as u64, &epoch, generation.next()),
                SnapshotCause::Generation,
            ),
            (
                at(total as u64, &OperationEpoch::new("replaced"), generation),
                SnapshotCause::OperationEpoch,
            ),
        ] {
            let (_, outcome) = subscribe(InitialSnapshot::StateOnly, position);
            let SubscribeOutcome::Snapshot {
                snapshot,
                cause,
                items_omitted,
            } = outcome
            else {
                panic!("expected a snapshot for {expected:?}");
            };
            assert_eq!(cause, expected);
            assert!(items_omitted);
            assert!(snapshot.items.is_empty());
            assert_eq!(snapshot.operation_epoch, epoch);
            assert_eq!(snapshot.revision, Revision::new(total as u64));
        }

        // A mid-connection resync is the transcript recovery path, so it is
        // full even on a connection that opened state-only.
        let Some(SubscribeOutcome::Snapshot {
            snapshot,
            items_omitted,
            ..
        }) = hub.resync(&id, state_only_key, ResumePosition::default())
        else {
            panic!("resync without a position snapshots");
        };
        assert!(!items_omitted);
        assert_eq!(snapshot.items.len(), SNAPSHOT_PAGE);
    }
}
