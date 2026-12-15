//! Attention producer for paired phones.
//!
//! Every running agent session on this Mac is watched on behalf of every
//! paired device that may observe, as is any session a phone explicitly
//! opened. While the gateway runs, the Hub keeps observing those sessions
//! through subscriptions this module owns — not a phone's socket, which is
//! gone the moment the phone is in a pocket — and every transition into
//! "needs input" or "finished working" becomes one attention event per
//! device in an owner-only spool. Desktop forwards spool entries to the
//! control plane, which pushes an APNs alert.
//!
//! What leaves the Mac in the clear is still only an opaque event id. When
//! the device registered a notification key, the event also carries a
//! payload sealed to that key with HPKE (see [`seal`]): the session id, its
//! name, and which transition happened. The control plane forwards those
//! bytes without being able to read them, and the phone's notification
//! extension opens them to say which session needs attention.
//!
//! Nothing here reads harness transcripts or takes a terminal surface. The
//! only signal is the Hub-normalized `ConversationState` phase and pending
//! request.
//!
//! ## Two producers, chosen by `attention.watchdog`
//!
//! - `off` and `shadow`: the legacy producer above spools every approval and
//!   completion transition, exactly as before the watchdog existed.
//! - `on`, with the incident engine running: phone alerts that something is
//!   blocked come from incidents instead ([`AttentionWatcher::drive_incidents`]).
//!   Each alert the engine offers (once per incident, when it first becomes
//!   alertable and is not muted) becomes one spool entry per paired device
//!   that may observe. Its event id is derived from the device, the
//!   incident id and the revision that made it alertable, and is recorded
//!   like a legacy one, so a redraw, a reconnect or a gateway restart can
//!   never spool a second alert for the same incident. The legacy producer
//!   keeps spooling completions only (decision D3).
//!
//! Stale alerts are dropped at every step: before an entry is written the
//! incident must still be open and unmuted and the device still allowed;
//! when an incident resolves its undelivered entries are removed; and
//! [`pending_events`], which every forwarder pass reads, rechecks expiry,
//! the device's grant and the incident's current state, and removes what
//! no longer holds.
//!
//! ## Who forwards (W8b)
//!
//! Desktop's `AttentionForwarder` forwards while Desktop runs. When it does
//! not, the headless watchdog owner runs [`forward`], a Rust forwarder with
//! the same semantics. A lease ([`forward::lease`]) keeps exactly one of them
//! forwarding at a time. Because an engine alert is a broadcast, an alert
//! lost between the engine's commit and the spool write is never offered
//! again; [`AttentionWatcher::run_incidents`] therefore rescans open
//! alertable incidents when it starts ([`AttentionWatcher::rescan_incidents`]).

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::attention::contract::{
    AttentionEventType, AttentionIncident, AttentionStatus, AttentionUrgency,
};
use crate::attention::{AttentionAlert, WatchdogMode};
use crate::cli::attention::service::Service;
use crate::cli::remote_access::{self, DevicePermission};
use crate::conversation::{
    ConversationHub, ConversationId, ConversationItemKind, ConversationPhase, MutationEffect,
    RequestStatus, SubscriberEvent,
};
use crate::session::paths::{LatchHome, DIR_MODE, FILE_MODE};

pub mod forward;
pub mod seal;

/// Sessions one device may keep the gateway observing on its behalf.
pub const MAX_WATCHED_SESSIONS_PER_DEVICE: usize = 16;
/// Devices with retained watches.
pub const MAX_WATCHING_DEVICES: usize = 8;
/// Event ids remembered so a helper restart does not re-notify history.
pub const MAX_DEDUPE_RECORDS: usize = 256;
/// Spool entries older than this are useless: the phone has long since
/// refreshed on its own, and the relay of a stale alert is noise.
pub const SPOOL_TTL: Duration = Duration::from_secs(10 * 60);
/// How often watched sessions are examined for transitions.
pub const TICK: Duration = Duration::from_secs(2);
/// How long an incident alert stays worth showing. Past it the phone drops
/// the alert and forwarders skip the entry; it matches the control plane's
/// APNs expiry.
pub const INCIDENT_ALERT_TTL: Duration = Duration::from_secs(10 * 60);
/// Running agent sessions watched automatically, most recently active first.
pub const MAX_AUTO_WATCHED_SESSIONS: usize = 32;
/// How often the session list behind automatic watches is re-read. Listing
/// touches every session directory, so it runs far less often than the tick.
pub const SESSION_REFRESH: Duration = Duration::from_secs(10);

/// Which Hub transition produced an event. Stays on the Mac; the cloud
/// payload carries only the opaque event id.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    /// The agent finished a turn or the session exited.
    Completion,
    /// The agent is waiting on a permission or question.
    Approval,
}

/// One spooled event, written as `runtime/attention/<eventId>.json`.
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AttentionEvent {
    /// Random-looking but deterministic: hash of device, session,
    /// generation, revision, and kind, so one transition is spooled once per
    /// device and two devices never collide in the control plane's dedupe.
    pub event_id: String,
    /// Mac-local opaque controller id from the device store.
    pub device_id: String,
    /// Which Hub transition produced the event.
    pub kind: AttentionKind,
    /// Request classification carried in approval alerts when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_kind: Option<String>,
    /// Unix seconds.
    pub created_at: u64,
    /// Session the transition happened in. Mac-local; never sent in the clear.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// HPKE-sealed notification payload for this device, as lowercase hex,
    /// when the device registered a notification key. Opaque to everything
    /// between the Mac and the phone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<String>,
    /// The incident an incident alert is about (`inc_…`, an opaque digest).
    /// Forwarders pass it to the control plane as the APNs collapse id, and
    /// recheck it before every send. Absent on legacy events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident_id: Option<String>,
    /// Unix seconds after which the entry is stale: forwarders skip it and
    /// the phone drops it. Absent on legacy events, which expire with the
    /// spool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// What a notification can say about a session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SessionLabel {
    name: String,
    title: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Persisted {
    /// device id -> watched session ids, most recently watched last.
    #[serde(default)]
    watches: HashMap<String, VecDeque<String>>,
    /// Event ids already spooled, oldest first.
    #[serde(default)]
    delivered: VecDeque<String>,
    /// Digests of (device, incident) pairs an incident alert was spooled
    /// for, oldest first. Independent of the revision, so the startup
    /// rescan, which only knows an incident's current revision, never
    /// spools a second alert for an incident already alerted.
    #[serde(default)]
    alerted: VecDeque<String>,
}

#[derive(Clone, PartialEq, Eq)]
struct Observed {
    phase: ConversationPhase,
    pending: Option<String>,
    /// Background tasks the agent reported still running. Not a transition
    /// of its own: it only changes what a completion alert says.
    background: u32,
}

struct State {
    persisted: Persisted,
    /// Last observed state per session, to detect transitions.
    observed: HashMap<String, Observed>,
    /// Hub subscriptions this watcher owns, per session.
    subscriptions: HashMap<String, u64>,
    /// Running agent sessions watched for every device, refreshed every
    /// [`SESSION_REFRESH`].
    automatic: Vec<String>,
    /// Labels of the sessions last listed, for sealed payloads.
    labels: HashMap<String, SessionLabel>,
    /// Unix seconds of the last session listing, `None` before the first.
    listed_at: Option<u64>,
    /// Mode `on` with the incident engine running: approvals come from
    /// incidents, and the legacy producer spools completions only.
    incident_driven: bool,
}

/// Owner of watched-session subscriptions and the attention spool.
#[derive(Clone)]
pub struct AttentionWatcher {
    home: LatchHome,
    hub: ConversationHub,
    state: Arc<Mutex<State>>,
}

impl AttentionWatcher {
    /// Loads retained watches and the dedupe record from the owner-only
    /// runtime directory. Missing or unreadable state starts empty.
    pub fn new(home: LatchHome, hub: ConversationHub) -> Self {
        let persisted = fs::read(watches_path(&home))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            home,
            hub,
            state: Arc::new(Mutex::new(State {
                persisted,
                observed: HashMap::new(),
                subscriptions: HashMap::new(),
                automatic: Vec::new(),
                labels: HashMap::new(),
                listed_at: None,
                incident_driven: false,
            })),
        }
    }

    /// Records that `device` opened `session`'s conversation. Bounded per
    /// device and overall; the oldest watch is forgotten first.
    pub fn watch(&self, session: &str, device: &str) {
        let mut state = self.state.lock().expect("attention poisoned");
        let watches = &mut state.persisted.watches;
        if !watches.contains_key(device) && watches.len() >= MAX_WATCHING_DEVICES {
            return;
        }
        let list = watches.entry(device.to_owned()).or_default();
        list.retain(|id| id != session);
        list.push_back(session.to_owned());
        while list.len() > MAX_WATCHED_SESSIONS_PER_DEVICE {
            list.pop_front();
        }
        let _ = persist(&self.home, &state.persisted);
    }

    /// Whether any device keeps this session watched.
    #[cfg(test)]
    pub fn is_watched(&self, session: &str) -> bool {
        let state = self.state.lock().expect("attention poisoned");
        state
            .persisted
            .watches
            .values()
            .any(|list| list.iter().any(|id| id == session))
    }

    /// Runs one observation tick: prunes watches for revoked or observe-less
    /// devices, keeps every watched session subscribed, and spools one event
    /// per new attention transition. Returns the events spooled.
    pub fn tick(&self) -> Result<Vec<AttentionEvent>> {
        self.tick_at(crate::util::unix_secs())
    }

    fn tick_at(&self, now: u64) -> Result<Vec<AttentionEvent>> {
        let devices = remote_access::list_devices(&self.home).unwrap_or_default();
        let allowed: Vec<String> = devices
            .iter()
            .filter(|device| {
                !device.revoked && device.permission.permits(DevicePermission::Observe)
            })
            .map(|device| device.device_id.clone())
            .collect();
        let listing = self
            .session_listing_due(now)
            .then(|| list_agent_sessions(&self.home));
        let mut spooled = Vec::new();
        let mut state = self.state.lock().expect("attention poisoned");
        if let Some((automatic, labels)) = listing {
            state.automatic = automatic;
            state.labels = labels;
            state.listed_at = Some(now);
        }
        let before = state.persisted.watches.len();
        state
            .persisted
            .watches
            .retain(|device, _| allowed.contains(device));
        if state.persisted.watches.len() != before {
            let _ = persist(&self.home, &state.persisted);
        }
        // Which devices each session is watched for: every allowed device for
        // a running agent session, plus whatever a device opened explicitly.
        let mut watchers: HashMap<String, Vec<String>> = HashMap::new();
        for device in &allowed {
            let explicit = state.persisted.watches.get(device);
            let sessions = state.automatic.iter().chain(explicit.into_iter().flatten());
            for session in sessions {
                let list = watchers.entry(session.clone()).or_default();
                if !list.contains(device) {
                    list.push(device.clone());
                }
            }
        }
        // Drop subscriptions for sessions nobody watches any more.
        let stale: Vec<String> = state
            .subscriptions
            .keys()
            .filter(|id| !watchers.contains_key(*id))
            .cloned()
            .collect();
        for session in stale {
            if let Some(subscriber) = state.subscriptions.remove(&session) {
                self.hub
                    .unsubscribe(&ConversationId::new(session.as_str()), subscriber);
            }
            state.observed.remove(&session);
        }
        let mut sessions: Vec<_> = watchers.into_iter().collect();
        sessions.sort();
        let mut completion_alerts_enabled = None;
        for (session, devices) in sessions {
            let id = ConversationId::new(session.as_str());
            if self.hub.ensure_watched(&id).is_err() {
                continue;
            }
            if !state.subscriptions.contains_key(&session) {
                let Some(subscriber) = self.hub.subscribe_attention(&id) else {
                    continue;
                };
                state.subscriptions.insert(session.clone(), subscriber);
            }
            let Some((snapshot, request, changes)) = state
                .subscriptions
                .get(&session)
                .and_then(|subscriber| self.hub.attention_snapshot(&id, *subscriber))
            else {
                continue;
            };
            let current = Observed {
                phase: snapshot.state.phase,
                pending: snapshot.state.pending_request,
                background: snapshot
                    .state
                    .background_work
                    .as_ref()
                    .map_or(0, |work| work.count),
            };
            // A turn that ends with work still running in the background is
            // not "finished working"; an exit took that work with it.
            let background =
                (current.phase == ConversationPhase::Idle).then_some(current.background);
            // One observation per session per tick, shared by every device:
            // observing per device would let the first device consume the
            // transition and leave the rest seeing no change.
            let previous = state.observed.insert(session.clone(), current.clone());
            let Some(previous) = previous else {
                // The first observation is a baseline, not a transition:
                // a helper restart must not re-notify the state it finds.
                continue;
            };
            // Codex can start and finish between watcher ticks. Its source
            // publishes both boundaries even when the Hub reads them together.
            let mut events = Vec::new();
            let mut completion = None;
            let is_codex = snapshot
                .state
                .connector
                .as_ref()
                .is_some_and(|connector| connector.id == "codex");
            if is_codex {
                let mut phase = previous.phase.clone();
                for change in changes {
                    let SubscriberEvent::Mutation(change) = change else {
                        continue;
                    };
                    if change.generation != snapshot.generation {
                        continue;
                    }
                    match change.effect {
                        MutationEffect::StateChanged(next) => {
                            if phase == ConversationPhase::Working
                                && next.phase == ConversationPhase::Idle
                            {
                                completion = Some(change.revision);
                            }
                            phase = next.phase;
                        }
                        MutationEffect::Upserted {
                            item,
                            state: Some(next),
                        } => {
                            if let ConversationItemKind::Request {
                                request_id,
                                status: RequestStatus::Pending,
                                metadata,
                                ..
                            } = item.kind
                            {
                                if next.pending_request.as_deref() == Some(request_id.as_str()) {
                                    events.push((
                                        AttentionKind::Approval,
                                        change.revision,
                                        Some(*metadata),
                                    ));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            let newly_waiting = previous.pending.is_none();
            let snapshot_transition = transition(previous, current.clone());
            if events.is_empty()
                && (!is_codex || newly_waiting)
                && snapshot_transition == Some(AttentionKind::Approval)
            {
                events.push((AttentionKind::Approval, snapshot.revision, request));
            }
            if current.phase == ConversationPhase::Idle
                || current.phase == ConversationPhase::Exited
            {
                if let Some(revision) = completion.or_else(|| {
                    (snapshot_transition == Some(AttentionKind::Completion))
                        .then_some(snapshot.revision)
                }) {
                    events.push((AttentionKind::Completion, revision, None));
                }
            }
            if state.incident_driven {
                // Blockers reach the phone as incidents; only completions
                // stay on this path.
                events.retain(|(kind, _, _)| *kind == AttentionKind::Completion);
            }
            let label = state.labels.get(&session).cloned().unwrap_or_default();
            for (kind, event_revision, request) in events {
                if kind == AttentionKind::Completion
                    && !*completion_alerts_enabled.get_or_insert_with(|| {
                        crate::attention::store::completion_alerts_enabled(
                            &crate::attention::attention_dir(&self.home),
                        )
                    })
                {
                    continue;
                }
                let request_kind = request
                    .as_ref()
                    .and_then(|request| request.request_kind.as_deref())
                    .map(|kind| kind.chars().take(64).collect::<String>());
                let app_name = request
                    .as_ref()
                    .filter(|_| request_kind.as_deref() == Some("app_access"))
                    .and_then(|request| request.details.get("appName"))
                    .and_then(serde_json::Value::as_str);
                for device in &devices {
                    let event_id = event_id(
                        device,
                        &session,
                        &snapshot.generation.as_wire(),
                        event_revision.get(),
                        kind,
                    );
                    if state.persisted.delivered.iter().any(|id| *id == event_id) {
                        continue;
                    }
                    let sealed =
                        remote_access::notification_key(&self.home, device).and_then(|key| {
                            let payload = seal::Payload::new(
                                &session,
                                &label.name,
                                label.title.as_deref(),
                                kind,
                            )
                            .with_request(request_kind.as_deref(), app_name)
                            .with_background(
                                background.filter(|_| kind == AttentionKind::Completion),
                            );
                            seal::seal(&key, &event_id, &payload).ok()
                        });
                    let event = AttentionEvent {
                        event_id: event_id.clone(),
                        device_id: device.clone(),
                        kind,
                        request_kind: request_kind.clone(),
                        created_at: now,
                        session_id: Some(session.clone()),
                        sealed,
                        incident_id: None,
                        expires_at: None,
                    };
                    if spool(&self.home, &event).is_ok() {
                        state.persisted.delivered.push_back(event_id);
                        while state.persisted.delivered.len() > MAX_DEDUPE_RECORDS {
                            state.persisted.delivered.pop_front();
                        }
                        spooled.push(event);
                    }
                }
            }
        }
        if !spooled.is_empty() {
            persist(&self.home, &state.persisted)?;
        }
        let _ = sweep_spool(&self.home, now);
        Ok(spooled)
    }

    fn session_listing_due(&self, now: u64) -> bool {
        let state = self.state.lock().expect("attention poisoned");
        state
            .listed_at
            .is_none_or(|at| now.saturating_sub(at) >= SESSION_REFRESH.as_secs())
    }

    /// Runs `tick` forever at [`TICK`]. Errors are content-free and swallowed:
    /// notifications are best effort and never block the gateway.
    pub async fn run(self) {
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let runtime = tokio::runtime::Handle::current();
        loop {
            interval.tick().await;
            let watcher = self.clone();
            let _ = tokio::task::spawn_blocking(move || watcher.tick()).await;
            self.keep_observing(&runtime);
        }
    }

    /// A Hub subscription alone never polls a session: only an observation
    /// loop does, and before this only a phone's conversation socket started
    /// one. Every session this watcher holds a subscription for gets a loop,
    /// so transitions are seen with no phone connected (code trace G3).
    fn keep_observing(&self, runtime: &tokio::runtime::Handle) {
        let sessions: Vec<String> = self
            .state
            .lock()
            .expect("attention poisoned")
            .subscriptions
            .keys()
            .cloned()
            .collect();
        for session in sessions {
            let _ = super::ensure_observation(
                &self.hub,
                &ConversationId::new(session.as_str()),
                runtime,
            );
        }
    }

    /// Selects the phone-push producer for this gateway. In mode `on` the
    /// incident engine behind `service` feeds phone alerts and the legacy
    /// producer keeps completions only; in `shadow` and `off` nothing
    /// changes. Returns whether incidents now drive push. Call it before
    /// [`Self::run`] so no legacy approval slips out first.
    pub fn drive_incidents(&self, service: &Service) -> bool {
        if service.mode() != WatchdogMode::On {
            return false;
        }
        self.state
            .lock()
            .expect("attention poisoned")
            .incident_driven = true;
        tokio::spawn(self.clone().run_incidents(service.clone()));
        true
    }

    /// Whether incidents drive phone alerts.
    pub fn incident_driven(&self) -> bool {
        self.state
            .lock()
            .expect("attention poisoned")
            .incident_driven
    }

    /// Turns the engine's alerts into spool entries and withdraws entries
    /// whose incident resolved, until the engine goes away. A receiver that
    /// falls behind skips what it missed: alerts are best effort, and the
    /// forwarder's recheck still drops anything stale.
    pub async fn run_incidents(self, service: Service) {
        use tokio::sync::broadcast::error::RecvError;
        let mut alerts = service.attention().subscribe_alerts();
        let mut events = service.attention().subscribe_events();
        // Subscribed first, so an alert committed from here on is received;
        // the rescan covers what was committed before and never spooled.
        {
            let watcher = self.clone();
            let service = service.clone();
            let _ = tokio::task::spawn_blocking(move || {
                watcher.rescan_incidents(&service, crate::util::unix_secs())
            })
            .await;
        }
        loop {
            tokio::select! {
                alert = alerts.recv() => match alert {
                    Ok(alert) => {
                        let watcher = self.clone();
                        let service = service.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            watcher.spool_alert(&service, &alert, crate::util::unix_secs())
                        })
                        .await;
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                },
                event = events.recv() => match event {
                    Ok(event) if event.event_type == AttentionEventType::Resolved => {
                        let home = self.home.clone();
                        let incident = event.incident_id.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            withdraw_incident(&home, &incident)
                        })
                        .await;
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                },
            }
        }
    }

    /// Spools one incident alert: one entry per device allowed to observe,
    /// after rechecking that the incident is still open, alertable and not
    /// muted. Returns the entries written.
    pub fn spool_alert(
        &self,
        service: &Service,
        alert: &AttentionAlert,
        now: u64,
    ) -> Vec<AttentionEvent> {
        if service.mode() != WatchdogMode::On {
            return Vec::new();
        }
        let Ok(incident) = service.incident(&alert.incident_id) else {
            return Vec::new();
        };
        self.spool_incident(&incident, alert.revision, now)
    }

    /// Startup rescan: spools an alert for every open incident that is
    /// deliverable now, changed within [`INCIDENT_ALERT_TTL`], and was never
    /// spooled for a device. It recovers an alert lost between the engine's
    /// commit and the spool write (a crash or a stop in that window), and it
    /// never duplicates one already spooled: the (device, incident) record
    /// and the event ids are checked first. Returns the entries written.
    pub fn rescan_incidents(&self, service: &Service, now: u64) -> Vec<AttentionEvent> {
        if service.mode() != WatchdogMode::On {
            return Vec::new();
        }
        let open = service
            .list(&crate::attention::ListFilter::default())
            .incidents;
        let mut spooled = Vec::new();
        for incident in open {
            let recent = crate::attention::clock::parse_rfc3339(&incident.updated_at)
                .is_some_and(|ms| now.saturating_sub(ms / 1000) < INCIDENT_ALERT_TTL.as_secs());
            if recent {
                spooled.extend(self.spool_incident(&incident, incident.revision, now));
            }
        }
        spooled
    }

    fn spool_incident(
        &self,
        incident: &AttentionIncident,
        revision: u64,
        now: u64,
    ) -> Vec<AttentionEvent> {
        if !deliverable(incident) {
            return Vec::new();
        }
        let devices = allowed_devices(&self.home);
        if devices.is_empty() {
            return Vec::new();
        }
        let session = incident.session_ref.clone();
        let missing_label = !self
            .state
            .lock()
            .expect("attention poisoned")
            .labels
            .contains_key(&session);
        // An alert can name a session the last listing had not seen yet.
        let listing = missing_label.then(|| list_agent_sessions(&self.home));
        let mut state = self.state.lock().expect("attention poisoned");
        if let Some((_, labels)) = listing {
            state.labels.extend(labels);
        }
        let label = state.labels.get(&session).cloned().unwrap_or_default();
        let expires_at = now + INCIDENT_ALERT_TTL.as_secs();
        let mut spooled = Vec::new();
        for device in &devices {
            let event_id = incident_event_id(device, &incident.incident_id, revision);
            let key = incident_device_key(device, &incident.incident_id);
            if state.persisted.alerted.contains(&key)
                || spooled_before(
                    &state.persisted.delivered,
                    device,
                    &incident.incident_id,
                    revision,
                )
            {
                continue;
            }
            let sealed = remote_access::notification_key(&self.home, device).and_then(|key| {
                // `approval`; the payload version is `seal::PAYLOAD_VERSION`
                // (see `seal`).
                let payload = seal::Payload::new(
                    &session,
                    &label.name,
                    label.title.as_deref(),
                    AttentionKind::Approval,
                )
                .with_incident(
                    &incident.incident_id,
                    incident.category,
                    expires_at,
                );
                seal::seal(&key, &event_id, &payload).ok()
            });
            let event = AttentionEvent {
                event_id: event_id.clone(),
                device_id: device.clone(),
                kind: AttentionKind::Approval,
                request_kind: None,
                created_at: now,
                session_id: Some(session.clone()),
                sealed,
                incident_id: Some(incident.incident_id.clone()),
                expires_at: Some(expires_at),
            };
            if spool(&self.home, &event).is_ok() {
                state.persisted.delivered.push_back(event_id);
                while state.persisted.delivered.len() > MAX_DEDUPE_RECORDS {
                    state.persisted.delivered.pop_front();
                }
                state.persisted.alerted.push_back(key);
                while state.persisted.alerted.len() > MAX_DEDUPE_RECORDS {
                    state.persisted.alerted.pop_front();
                }
                spooled.push(event);
            }
        }
        if !spooled.is_empty() {
            let _ = persist(&self.home, &state.persisted);
        }
        spooled
    }
}

/// Whether an incident still deserves a phone alert: open, not muted, and
/// at an alertable urgency (`waiting` is status only).
fn deliverable(incident: &AttentionIncident) -> bool {
    incident.status == AttentionStatus::Open
        && !incident.muted
        && incident.urgency != AttentionUrgency::Waiting
}

/// Paired devices that are not revoked and may observe.
fn allowed_devices(home: &LatchHome) -> Vec<String> {
    remote_access::list_devices(home)
        .unwrap_or_default()
        .into_iter()
        .filter(|device| !device.revoked && device.permission.permits(DevicePermission::Observe))
        .map(|device| device.device_id)
        .collect()
}

/// Event id of one incident alert for one device: a digest of the device,
/// the incident id and the revision that made it alertable. Redraws,
/// reconnects and restarts keep all three, so they keep the id.
fn incident_event_id(device: &str, incident: &str, revision: u64) -> String {
    let mut digest = sha2::Sha256::new();
    digest.update(b"latch-attention-incident/v1\0");
    digest.update(device.as_bytes());
    digest.update([0]);
    digest.update(incident.as_bytes());
    digest.update([0]);
    digest.update(revision.to_be_bytes());
    let value = digest.finalize();
    crate::hex::encode(&value[..16])
}

/// Digest naming one device's alert for one incident, whatever the revision.
fn incident_device_key(device: &str, incident: &str) -> String {
    let mut digest = sha2::Sha256::new();
    digest.update(b"latch-attention-incident-device/v1\0");
    digest.update(device.as_bytes());
    digest.update([0]);
    digest.update(incident.as_bytes());
    let value = digest.finalize();
    crate::hex::encode(&value[..16])
}

/// Revisions searched for an entry spooled before the (device, incident)
/// record existed. An incident is alerted once, early in its life, so its
/// alerting revision is small.
const LEGACY_REVISION_SCAN: u64 = 64;

/// Whether an alert for this device and incident was spooled at `revision`
/// or, by a producer that predates the (device, incident) record, at any
/// earlier revision.
fn spooled_before(
    delivered: &VecDeque<String>,
    device: &str,
    incident: &str,
    revision: u64,
) -> bool {
    let exact = incident_event_id(device, incident, revision);
    if delivered.contains(&exact) {
        return true;
    }
    (1..=revision.min(LEGACY_REVISION_SCAN))
        .any(|earlier| delivered.contains(&incident_event_id(device, incident, earlier)))
}

/// Removes every undelivered spool entry for `incident`. Returns how many.
pub fn withdraw_incident(home: &LatchHome, incident: &str) -> usize {
    let mut removed = 0;
    for (path, event) in spool_entries(home) {
        if event.incident_id.as_deref() == Some(incident) && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn transition(previous: Observed, current: Observed) -> Option<AttentionKind> {
    let (previous, current) = (&previous, &current);
    if current.pending.is_some() && previous.pending != current.pending {
        return Some(AttentionKind::Approval);
    }
    match (&previous.phase, &current.phase) {
        (ConversationPhase::Working, ConversationPhase::AwaitingInput) => {
            Some(AttentionKind::Approval)
        }
        (ConversationPhase::Working, ConversationPhase::Idle)
        | (ConversationPhase::Working, ConversationPhase::Exited) => {
            Some(AttentionKind::Completion)
        }
        _ => None,
    }
}

fn event_id(
    device: &str,
    session: &str,
    generation: &str,
    revision: u64,
    kind: AttentionKind,
) -> String {
    let mut digest = sha2::Sha256::new();
    digest.update(b"latch-attention/v2\0");
    digest.update(device.as_bytes());
    digest.update([0]);
    digest.update(session.as_bytes());
    digest.update([0]);
    digest.update(generation.as_bytes());
    digest.update([0]);
    digest.update(revision.to_be_bytes());
    digest.update([0]);
    digest.update(match kind {
        AttentionKind::Completion => b"completion".as_slice(),
        AttentionKind::Approval => b"approval".as_slice(),
    });
    let value = digest.finalize();
    crate::hex::encode(&value[..16])
}

/// Running agent sessions, most recently active first and bounded, plus a
/// label for every listed session. A listing failure watches nothing new
/// rather than failing the tick.
fn list_agent_sessions(home: &LatchHome) -> (Vec<String>, HashMap<String, SessionLabel>) {
    let Ok(report) =
        crate::cli::manage::list(crate::cli::manage::ListOptions { home: home.clone() })
    else {
        return (Vec::new(), HashMap::new());
    };
    let labels = report
        .sessions
        .iter()
        .map(|session| {
            (
                session.id.clone(),
                SessionLabel {
                    name: session.name.clone(),
                    title: session.title.clone(),
                },
            )
        })
        .collect();
    let mut agents: Vec<_> = report
        .sessions
        .iter()
        .filter(|session| session.connector.is_some() && session.state == "running")
        .collect();
    // Smallest idle time first: the session most recently active.
    agents.sort_by_key(|session| session.idle_ms.unwrap_or(u64::MAX));
    let automatic = agents
        .into_iter()
        .take(MAX_AUTO_WATCHED_SESSIONS)
        .map(|session| session.id.clone())
        .collect();
    (automatic, labels)
}

fn runtime_dir(home: &LatchHome) -> PathBuf {
    home.remote_access_dir().join("runtime")
}

/// Directory Desktop reads for pending events.
pub fn spool_dir(home: &LatchHome) -> PathBuf {
    runtime_dir(home).join("attention")
}

fn watches_path(home: &LatchHome) -> PathBuf {
    runtime_dir(home).join("attention-watches.json")
}

fn ensure_private(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("cannot create {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(DIR_MODE))?;
    Ok(())
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("spool path has no parent")?;
    ensure_private(parent)?;
    let temporary = parent.join(format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("event")
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .open(&temporary)?;
    use std::io::Write;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    Ok(())
}

fn persist(home: &LatchHome, persisted: &Persisted) -> Result<()> {
    write_private(&watches_path(home), &serde_json::to_vec(persisted)?)
}

fn spool(home: &LatchHome, event: &AttentionEvent) -> Result<()> {
    let path = spool_dir(home).join(format!("{}.json", event.event_id));
    write_private(&path, &serde_json::to_vec(event)?)
}

/// Every spool entry that parses, with its path. Entries that do not parse
/// are removed.
fn spool_entries(home: &LatchHome) -> Vec<(PathBuf, AttentionEvent)> {
    let dir = spool_dir(home);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        match serde_json::from_slice::<AttentionEvent>(&bytes) {
            Ok(event) => found.push((path, event)),
            Err(_) => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    found
}

/// Whether an entry is past its own expiry or the spool's.
pub(crate) fn expired(event: &AttentionEvent, now: u64) -> bool {
    now.saturating_sub(event.created_at) > SPOOL_TTL.as_secs()
        || event.expires_at.is_some_and(|at| now >= at)
}

/// Removes spool entries past [`SPOOL_TTL`] or their own expiry; Desktop
/// removes the ones it forwards.
fn sweep_spool(home: &LatchHome, now: u64) -> Result<()> {
    for (path, event) in spool_entries(home) {
        if expired(&event, now) {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

/// Removes one forwarded (or abandoned) spool entry. Unknown ids are not an
/// error: Desktop may acknowledge an entry the sweeper already expired.
pub fn acknowledge(home: &LatchHome, event_id: &str) -> Result<()> {
    if event_id.len() != 32 || !event_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        anyhow::bail!("invalid attention event id");
    }
    let path = spool_dir(home).join(format!("{event_id}.json"));
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Reads every pending spool entry that is still worth sending, oldest
/// first. Every forwarder pass reads through here, so this is the recheck
/// before each send and each retry. An incident entry that reached its
/// expiry, whose device was revoked or lost its observe grant, or whose
/// incident resolved or was muted since it was spooled is removed instead of
/// returned. Queued completions are dropped when completion alerts are off.
pub fn pending_events(home: &LatchHome) -> Result<Vec<AttentionEvent>> {
    pending_events_at(home, crate::util::unix_secs())
}

fn pending_events_at(home: &LatchHome, now: u64) -> Result<Vec<AttentionEvent>> {
    let entries = spool_entries(home);
    let mut devices: Option<Vec<String>> = None;
    let mut open: Option<Option<Vec<AttentionIncident>>> = None;
    let mut completion_alerts_enabled = None;
    let mut events = Vec::new();
    for (path, event) in entries {
        if event.kind == AttentionKind::Completion
            && !*completion_alerts_enabled.get_or_insert_with(|| {
                crate::attention::store::completion_alerts_enabled(&crate::attention::attention_dir(home))
            })
        {
            let _ = fs::remove_file(&path);
            continue;
        }
        if let Some(id) = event.incident_id.as_deref() {
            let devices = devices.get_or_insert_with(|| allowed_devices(home));
            // Read the store once per pass, and only when an incident entry
            // is waiting. An unreadable store keeps the entry: its expiry
            // still bounds how stale it can get.
            let open = open.get_or_insert_with(|| {
                crate::attention::store::read_open_incidents(&crate::attention::attention_dir(home))
                    .ok()
            });
            let current = open.as_ref().is_none_or(|open| {
                open.iter()
                    .any(|incident| incident.incident_id == id && deliverable(incident))
            });
            let stale = event.expires_at.is_none_or(|at| now >= at);
            if stale || !current || !devices.contains(&event.device_id) {
                let _ = fs::remove_file(&path);
                continue;
            }
        }
        events.push(event);
    }
    events.sort_by_key(|event| event.created_at);
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{
        ActionDescriptor, ApplyResult, CheckpointDelta, Connector, ConnectorAction,
        ConnectorIdentity, ConnectorMutation, ConversationState, Detection, PollBudget, PollResult,
    };
    use std::time::Duration;

    struct IdleConnector;
    impl Connector for IdleConnector {
        fn detect(&self) -> Detection {
            Detection::Supported(ConnectorIdentity {
                id: "fake".into(),
                version: "1".into(),
            })
        }
        fn poll(&mut self, _: PollBudget) -> anyhow::Result<PollResult> {
            Ok(PollResult {
                mutations: vec![],
                checkpoint_delta: CheckpointDelta {
                    source_offsets: vec![],
                    active_branch_delta: vec![],
                    connector_state: None,
                },
                has_more_source_work: false,
            })
        }
        fn actions(&self) -> Vec<ActionDescriptor> {
            vec![]
        }
        fn apply(&mut self, _: ConnectorAction, _: Duration) -> anyhow::Result<ApplyResult> {
            Ok(ApplyResult::Accepted { correlation: None })
        }
        fn checkpoint_snapshot(&self) -> anyhow::Result<Vec<u8>> {
            Ok(vec![])
        }
    }

    fn state(phase: ConversationPhase, pending: Option<&str>) -> ConversationState {
        let mut state = ConversationState::starting(None);
        state.phase = phase;
        state.pending_request = pending.map(str::to_owned);
        state
    }

    fn enrolled_home() -> (tempfile::TempDir, LatchHome, String) {
        let directory = tempfile::tempdir().unwrap();
        let home = LatchHome::new(directory.path());
        remote_access::set_enabled(&home, true).unwrap();
        remote_access::authorize_enrollment(
            &home,
            &format!("enr_{}", "1".repeat(32)),
            &"ab".repeat(32),
            "Phone",
            DevicePermission::Interact,
            &format!("dev_{}", "2".repeat(32)),
        )
        .unwrap();
        let device = remote_access::list_devices(&home)
            .unwrap()
            .remove(0)
            .device_id;
        (directory, home, device)
    }

    /// Counts the polls the Hub's observation loop makes.
    struct CountingConnector(Arc<std::sync::atomic::AtomicUsize>);
    impl Connector for CountingConnector {
        fn detect(&self) -> Detection {
            IdleConnector.detect()
        }
        fn poll(&mut self, budget: PollBudget) -> anyhow::Result<PollResult> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            IdleConnector.poll(budget)
        }
        fn actions(&self) -> Vec<ActionDescriptor> {
            vec![]
        }
        fn apply(&mut self, _: ConnectorAction, _: Duration) -> anyhow::Result<ApplyResult> {
            Ok(ApplyResult::Accepted { correlation: None })
        }
        fn checkpoint_snapshot(&self) -> anyhow::Result<Vec<u8>> {
            Ok(vec![])
        }
    }

    /// Code trace G3: a watched session must be observed by the Hub with no
    /// phone connected. Before the fix the watcher only subscribed, the Hub
    /// never polled, and this waited out its deadline with zero polls.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_watcher_makes_the_hub_observe_watched_sessions_with_no_phone_connected() {
        let (directory, home, device) = enrolled_home();
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = polls.clone();
        let hub = ConversationHub::with_connector_factory(
            directory.path().join("hub"),
            Arc::new(move |_| Box::new(CountingConnector(counter.clone())) as Box<dyn Connector>),
        )
        .unwrap();
        let watcher = AttentionWatcher::new(home, hub);
        watcher.watch("ses_g3_unobserved", &device);
        let task = tokio::spawn(watcher.run());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while polls.load(std::sync::atomic::Ordering::SeqCst) == 0
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        task.abort();
        assert!(
            polls.load(std::sync::atomic::Ordering::SeqCst) > 0,
            "the Hub never polled a session the attention watcher watches"
        );
    }

    #[test]
    fn a_codex_turn_that_finishes_between_ticks_spools_completion_once() {
        let (directory, home, device) = enrolled_home();
        let hub = ConversationHub::with_connector_factory(
            directory.path().join("hub"),
            Arc::new(|_| Box::new(IdleConnector) as Box<dyn Connector>),
        )
        .unwrap();
        let id = ConversationId::new("ses_codex_attention");
        hub.ensure_watched(&id).unwrap();
        let codex_state = |phase| {
            let mut state = state(phase, None);
            state.connector = Some(ConnectorIdentity {
                id: "codex".into(),
                version: "1".into(),
            });
            ConnectorMutation::State(state)
        };
        hub.apply_poll(&id, vec![codex_state(ConversationPhase::Idle)])
            .unwrap();
        let watcher = AttentionWatcher::new(home.clone(), hub.clone());
        watcher.watch(id.as_str(), &device);
        assert!(watcher.tick_at(1_000).unwrap().is_empty());
        hub.apply_poll(
            &id,
            vec![
                codex_state(ConversationPhase::Working),
                codex_state(ConversationPhase::Idle),
            ],
        )
        .unwrap();
        let events = watcher.tick_at(1_001).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, AttentionKind::Completion);
        assert_eq!(pending_events(&home).unwrap(), events);
        assert!(watcher.tick_at(1_002).unwrap().is_empty());
    }

    #[test]
    fn codex_approvals_each_spool_once_even_when_several_arrive_between_ticks() {
        use crate::conversation::{ConversationItemId, ObservedItem, RequestMetadata, RequestType};

        let (directory, home, device) = enrolled_home();
        let hub = ConversationHub::with_connector_factory(
            directory.path().join("hub"),
            Arc::new(|_| Box::new(IdleConnector) as Box<dyn Connector>),
        )
        .unwrap();
        let id = ConversationId::new("ses_codex_approvals");
        hub.ensure_watched(&id).unwrap();
        let mut active = state(ConversationPhase::Working, None);
        active.connector = Some(ConnectorIdentity {
            id: "codex".into(),
            version: "1".into(),
        });
        hub.apply_poll(&id, vec![ConnectorMutation::State(active)])
            .unwrap();
        let watcher = AttentionWatcher::new(home, hub.clone());
        watcher.watch(id.as_str(), &device);
        assert!(watcher.tick_at(1_000).unwrap().is_empty());
        let request = |kind: &str, status| {
            ConnectorMutation::Upsert(ObservedItem {
                id: ConversationItemId::native(kind),
                created_at: "now".into(),
                parent_subagent_id: None,
                kind: ConversationItemKind::Request {
                    request_id: kind.into(),
                    request_type: RequestType::Permission,
                    prompt: "Permission requested".into(),
                    choices: vec![],
                    questions: vec![],
                    status,
                    metadata: Box::new(RequestMetadata {
                        request_kind: Some(kind.into()),
                        answerable: Some(false),
                        ..Default::default()
                    }),
                },
            })
        };
        hub.apply_poll(
            &id,
            vec![
                request("command", RequestStatus::Pending),
                request("app_access", RequestStatus::Pending),
            ],
        )
        .unwrap();
        let actual: Vec<_> = watcher
            .tick_at(1_001)
            .unwrap()
            .into_iter()
            .map(|event| (event.kind, event.request_kind.unwrap()))
            .collect();
        assert_eq!(
            actual,
            [
                (AttentionKind::Approval, "command".into()),
                (AttentionKind::Approval, "app_access".into()),
            ]
        );
        hub.apply_poll(&id, vec![request("app_access", RequestStatus::Resolved)])
            .unwrap();
        assert!(watcher.tick_at(1_002).unwrap().is_empty());
    }

    #[test]
    fn transitions_spool_once_dedupe_across_restart_and_stop_on_revoke() {
        let (directory, home, device) = enrolled_home();
        let hub = ConversationHub::with_connector_factory(
            directory.path().join("hub"),
            Arc::new(|_| Box::new(IdleConnector) as Box<dyn Connector>),
        )
        .unwrap();
        let id = ConversationId::new("ses_attention");
        hub.ensure_watched(&id).unwrap();
        hub.apply_poll(
            &id,
            vec![ConnectorMutation::State(state(
                ConversationPhase::Working,
                None,
            ))],
        )
        .unwrap();

        let watcher = AttentionWatcher::new(home.clone(), hub.clone());
        watcher.watch("ses_attention", &device);
        // Baseline: the first observation of a working session notifies nobody.
        assert!(watcher.tick_at(1_000).unwrap().is_empty());
        hub.apply_poll(
            &id,
            vec![ConnectorMutation::State(state(
                ConversationPhase::Idle,
                None,
            ))],
        )
        .unwrap();
        let events = watcher.tick_at(1_001).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, AttentionKind::Completion);
        assert_eq!(events[0].device_id, device);
        assert_eq!(pending_events(&home).unwrap(), events);
        // The same state again is not a new transition.
        assert!(watcher.tick_at(1_002).unwrap().is_empty());

        // Working again, then waiting on input: an approval event.
        hub.apply_poll(
            &id,
            vec![ConnectorMutation::State(state(
                ConversationPhase::Working,
                None,
            ))],
        )
        .unwrap();
        assert!(watcher.tick_at(1_002).unwrap().is_empty());
        hub.apply_poll(
            &id,
            vec![ConnectorMutation::State(state(
                ConversationPhase::AwaitingInput,
                None,
            ))],
        )
        .unwrap();
        let events = watcher.tick_at(1_003).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, AttentionKind::Approval);
        let spooled: Vec<String> = pending_events(&home)
            .unwrap()
            .into_iter()
            .map(|event| event.event_id)
            .collect();
        assert_eq!(spooled.len(), 2);
        // Desktop acknowledges what it forwarded; nothing else is touched.
        acknowledge(&home, &spooled[0]).unwrap();
        assert_eq!(pending_events(&home).unwrap().len(), 1);
        assert!(acknowledge(&home, "../../etc/passwd").is_err());
        acknowledge(&home, &spooled[0]).unwrap();

        // A restarted watcher restores the watch list and dedupe record, so
        // the history it finds does not become fresh notifications.
        let restarted = AttentionWatcher::new(home.clone(), hub.clone());
        assert!(restarted.is_watched("ses_attention"));
        assert!(restarted.tick_at(1_004).unwrap().is_empty());
        assert_eq!(pending_events(&home).unwrap().len(), 1);

        // Spool entries expire, and revoking the device ends its watches.
        let _ = sweep_spool(&home, 1_004 + SPOOL_TTL.as_secs() + 1);
        assert!(pending_events(&home).unwrap().is_empty());
        remote_access::revoke(&home, &device).unwrap();
        hub.apply_poll(
            &id,
            vec![ConnectorMutation::State(state(
                ConversationPhase::Working,
                None,
            ))],
        )
        .unwrap();
        assert!(restarted.tick_at(1_005).unwrap().is_empty());
        assert!(!restarted.is_watched("ses_attention"));
        hub.apply_poll(
            &id,
            vec![ConnectorMutation::State(state(
                ConversationPhase::Idle,
                None,
            ))],
        )
        .unwrap();
        assert!(restarted.tick_at(1_006).unwrap().is_empty());
    }

    #[test]
    fn every_watching_device_gets_its_own_event_and_only_keyed_devices_a_sealed_one() {
        use hpke::{Deserializable, Kem as _, OpModeR, Serializable};
        type Kem = hpke::kem::X25519HkdfSha256;

        let (directory, home, first) = enrolled_home();
        remote_access::authorize_enrollment(
            &home,
            &format!("enr_{}", "3".repeat(32)),
            &"cd".repeat(32),
            "Tablet",
            DevicePermission::Observe,
            &format!("dev_{}", "4".repeat(32)),
        )
        .unwrap();
        let second = remote_access::list_devices(&home)
            .unwrap()
            .into_iter()
            .find(|device| device.device_id != first)
            .unwrap()
            .device_id;
        let (secret, public) = Kem::gen_keypair();
        let public_hex = crate::hex::encode(&public.to_bytes());
        remote_access::set_notification_key(&home, &first, &public_hex).unwrap();

        let hub = ConversationHub::with_connector_factory(
            directory.path().join("hub"),
            Arc::new(|_| Box::new(IdleConnector) as Box<dyn Connector>),
        )
        .unwrap();
        let id = ConversationId::new("ses_shared");
        hub.ensure_watched(&id).unwrap();
        let set = |phase| {
            hub.apply_poll(&id, vec![ConnectorMutation::State(state(phase, None))])
                .unwrap()
        };
        set(ConversationPhase::Working);
        let watcher = AttentionWatcher::new(home.clone(), hub.clone());
        watcher.watch("ses_shared", &first);
        watcher.watch("ses_shared", &second);
        assert!(watcher.tick_at(2_000).unwrap().is_empty());
        use crate::conversation::{
            ConversationItemId, ConversationItemKind, ObservedItem, RequestMetadata, RequestStatus,
            RequestType,
        };
        hub.apply_poll(
            &id,
            vec![ConnectorMutation::Upsert(ObservedItem {
                id: ConversationItemId::native("request"),
                parent_subagent_id: None,
                created_at: "now".into(),
                kind: ConversationItemKind::Request {
                    request_id: "request".into(),
                    request_type: RequestType::Permission,
                    prompt: "App access?".into(),
                    choices: vec![],
                    questions: vec![],
                    status: RequestStatus::Pending,
                    metadata: Box::new(RequestMetadata {
                        request_kind: Some("app_access".into()),
                        answerable: Some(false),
                        details: serde_json::Map::from_iter([("appName".into(), "Safari".into())]),
                        ..Default::default()
                    }),
                },
            })],
        )
        .unwrap();
        let mut events = watcher.tick_at(2_001).unwrap();
        events.sort_by(|a, b| a.device_id.cmp(&b.device_id));
        assert_eq!(events.len(), 2, "one transition, one event per device");
        assert_ne!(events[0].event_id, events[1].event_id);
        let keyed = events
            .iter()
            .find(|event| event.device_id == first)
            .unwrap();
        let plain = events
            .iter()
            .find(|event| event.device_id == second)
            .unwrap();
        assert!(plain.sealed.is_none());
        assert_eq!(keyed.session_id.as_deref(), Some("ses_shared"));

        let wire = keyed.sealed.as_deref().expect("sealed payload");
        let bytes: Vec<u8> = (0..wire.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&wire[i..i + 2], 16).unwrap())
            .collect();
        let (encapped, ciphertext) = bytes.split_at(32);
        let opened =
            hpke::single_shot_open::<hpke::aead::ChaCha20Poly1305, hpke::kdf::HkdfSha256, Kem>(
                &OpModeR::Base,
                &secret,
                &<Kem as hpke::Kem>::EncappedKey::from_bytes(encapped).unwrap(),
                seal::INFO,
                ciphertext,
                keyed.event_id.as_bytes(),
            )
            .unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&opened).unwrap();
        assert_eq!(payload["s"], "ses_shared");
        assert_eq!(payload["k"], "approval");
        assert_eq!(payload["r"], "app_access");
        assert_eq!(payload["a"], "Safari");
        assert_eq!(keyed.request_kind.as_deref(), Some("app_access"));
        // Nothing readable about the session sits in the clear on the wire.
        let spooled = serde_json::to_string(keyed).unwrap();
        assert!(!wire.contains("ses_shared"));
        assert!(spooled.contains("\"sealed\""));
    }

    #[test]
    fn watches_are_bounded_per_device() {
        let (directory, home, device) = enrolled_home();
        let hub = ConversationHub::new(directory.path().join("hub")).unwrap();
        let watcher = AttentionWatcher::new(home, hub);
        for index in 0..(MAX_WATCHED_SESSIONS_PER_DEVICE + 4) {
            watcher.watch(&format!("ses_{index}"), &device);
        }
        assert!(!watcher.is_watched("ses_0"));
        assert!(watcher.is_watched(&format!("ses_{}", MAX_WATCHED_SESSIONS_PER_DEVICE + 3)));
        let file = fs::read(watches_path(&watcher.home)).unwrap();
        let text = String::from_utf8(file).unwrap();
        assert!(!text.contains("prompt"));
    }

    // ----- incident-driven push (W8) ---------------------------------------

    mod incidents {
        use super::*;
        use crate::attention::contract::AttentionObservation;
        use crate::attention::{attention_dir, Clock, SystemClock};
        use crate::cli::attention::testing::{clear, observe, permission, service, trust};
        use crate::watchdog::{WatchChange, WatchEvent};
        use hpke::{Deserializable, Kem as _, OpModeR, Serializable};
        use tokio::sync::broadcast;

        type Kem = hpke::kem::X25519HkdfSha256;
        const SESSION: &str = "ses_w8push";
        const NAME: &str = "secret-project-name";
        const TITLE: &str = "Refactor the billing secrets";
        const NOW: u64 = 1_800_000_000;

        struct Rig {
            directory: tempfile::TempDir,
            home: LatchHome,
            devices: Vec<String>,
            secret: <Kem as hpke::Kem>::PrivateKey,
            service: Service,
            alerts: broadcast::Receiver<AttentionAlert>,
            watcher: AttentionWatcher,
            seq: u64,
        }

        /// A home with two paired devices (the first with a notification
        /// key), an incident engine in mode `mode` in the home's attention
        /// directory, and a watcher whose label for the session is known.
        fn rig(mode: WatchdogMode) -> Rig {
            let (directory, home, first) = enrolled_home();
            remote_access::authorize_enrollment(
                &home,
                &format!("enr_{}", "3".repeat(32)),
                &"cd".repeat(32),
                "Tablet",
                DevicePermission::Observe,
                &format!("dev_{}", "4".repeat(32)),
            )
            .unwrap();
            let second = remote_access::list_devices(&home)
                .unwrap()
                .into_iter()
                .find(|device| device.device_id != first)
                .unwrap()
                .device_id;
            let (secret, public) = Kem::gen_keypair();
            remote_access::set_notification_key(
                &home,
                &first,
                &crate::hex::encode(&public.to_bytes()),
            )
            .unwrap();
            let service = service(&attention_dir(&home), mode);
            let alerts = service.attention().subscribe_alerts();
            let hub = ConversationHub::new(directory.path().join("hub")).unwrap();
            let watcher = AttentionWatcher::new(home.clone(), hub);
            label(&watcher);
            Rig {
                directory,
                home,
                devices: vec![first, second],
                secret,
                service,
                alerts,
                watcher,
                seq: 0,
            }
        }

        fn label(watcher: &AttentionWatcher) {
            watcher.state.lock().unwrap().labels.insert(
                SESSION.to_owned(),
                SessionLabel {
                    name: NAME.to_owned(),
                    title: Some(TITLE.to_owned()),
                },
            );
        }

        impl Rig {
            fn next(&mut self) -> u64 {
                self.seq += 1;
                self.seq
            }

            fn change(&mut self, change: WatchChange) {
                let event = WatchEvent {
                    seq: self.next(),
                    session: SESSION.to_owned(),
                    at_unix_ms: SystemClock.now_ms(),
                    change,
                };
                self.service.attention().with(|engine| engine.apply(&event));
            }

            /// Feeds every alert the engine offered to the producer, as
            /// `run_incidents` does. Returns the entries written.
            fn pump(&mut self, now: u64) -> Vec<AttentionEvent> {
                let mut spooled = Vec::new();
                while let Ok(alert) = self.alerts.try_recv() {
                    spooled.extend(self.watcher.spool_alert(&self.service, &alert, now));
                }
                spooled
            }

            /// A gateway restart: a new engine on the same store and a new
            /// watcher on the same home.
            fn restart(&mut self) {
                let mode = self.service.mode();
                self.service = service(&attention_dir(&self.home), mode);
                self.alerts = self.service.attention().subscribe_alerts();
                let hub = ConversationHub::new(self.directory.path().join("hub2")).unwrap();
                self.watcher = AttentionWatcher::new(self.home.clone(), hub);
                label(&self.watcher);
            }

            fn open_ids(&self) -> Vec<String> {
                self.service
                    .list(&crate::attention::ListFilter::default())
                    .incidents
                    .into_iter()
                    .map(|incident| incident.incident_id)
                    .collect()
            }
        }

        fn unhex(value: &str) -> Vec<u8> {
            (0..value.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&value[i..i + 2], 16).unwrap())
                .collect()
        }

        fn open_sealed(rig: &Rig, event: &AttentionEvent) -> serde_json::Value {
            let bytes = unhex(event.sealed.as_deref().expect("sealed"));
            let (encapped, ciphertext) = bytes.split_at(32);
            let opened =
                hpke::single_shot_open::<hpke::aead::ChaCha20Poly1305, hpke::kdf::HkdfSha256, Kem>(
                    &OpModeR::Base,
                    &rig.secret,
                    &<Kem as hpke::Kem>::EncappedKey::from_bytes(encapped).unwrap(),
                    seal::INFO,
                    ciphertext,
                    event.event_id.as_bytes(),
                )
                .unwrap();
            serde_json::from_slice(&opened).unwrap()
        }

        #[test]
        fn one_incident_is_one_entry_per_device_across_redraw_reconnect_and_restart() {
            let mut rig = rig(WatchdogMode::On);
            rig.seq = 1;
            observe(&rig.service, SESSION, 1, permission("req_1"));
            let first = rig.pump(NOW);
            assert_eq!(first.len(), 2, "one entry per allowed device");
            let incident = rig.open_ids().remove(0);
            for event in &first {
                assert_eq!(event.incident_id.as_deref(), Some(incident.as_str()));
                assert_eq!(event.kind, AttentionKind::Approval);
                assert_eq!(event.expires_at, Some(NOW + INCIDENT_ALERT_TTL.as_secs()));
            }
            assert_ne!(first[0].event_id, first[1].event_id);

            // The same prompt redrawn, then observation lost and regained.
            let seq = rig.next();
            observe(&rig.service, SESSION, seq, permission("req_1"));
            observe(&rig.service, SESSION, seq + 1, trust());
            rig.seq = seq + 1;
            rig.change(WatchChange::Observation {
                observation: AttentionObservation::Unknown,
            });
            rig.change(WatchChange::Observation {
                observation: AttentionObservation::Live,
            });
            let seq = rig.next();
            observe(&rig.service, SESSION, seq, permission("req_1"));
            assert!(
                rig.pump(NOW + 1).is_empty(),
                "a redraw or reconnect re-alerted"
            );
            assert_eq!(rig.open_ids(), std::slice::from_ref(&incident));

            // A gateway restart reopens the store and finds the prompt again.
            rig.restart();
            let seq = rig.next();
            observe(&rig.service, SESSION, seq, permission("req_1"));
            assert!(rig.pump(NOW + 2).is_empty(), "a restart re-alerted");
            // Even an alert offered twice spools once per device.
            let alert = AttentionAlert {
                incident_id: incident.clone(),
                session_ref: SESSION.to_owned(),
                category: crate::attention::contract::AttentionCategory::NeedsInput,
                urgency: AttentionUrgency::ActionRequired,
                revision: 1,
                cursor: String::new(),
            };
            let replay = rig.watcher.spool_alert(&rig.service, &alert, NOW + 3);
            assert!(replay.is_empty(), "a replayed alert spooled again");
            assert_eq!(pending_events_at(&rig.home, NOW + 3).unwrap().len(), 2);
        }

        #[test]
        fn a_second_distinct_incident_is_a_second_entry() {
            let mut rig = rig(WatchdogMode::On);
            observe(&rig.service, SESSION, 1, permission("req_1"));
            assert_eq!(rig.pump(NOW).len(), 2);
            clear(&rig.service, SESSION, 2, &permission("req_1"));
            observe(&rig.service, SESSION, 3, permission("req_2"));
            rig.seq = 3;
            let second = rig.pump(NOW + 1);
            assert_eq!(second.len(), 2);
            let ids: std::collections::HashSet<_> = pending_events_at(&rig.home, NOW + 1)
                .unwrap()
                .into_iter()
                .filter_map(|event| event.incident_id)
                .collect();
            assert_eq!(ids.len(), 1, "the resolved first incident was withdrawn");
            assert_eq!(
                second[0].incident_id.as_ref(),
                rig.open_ids().first(),
                "the second entry names the new incident"
            );
        }

        #[test]
        fn an_incident_resolved_before_forwarding_sends_nothing() {
            let mut rig = rig(WatchdogMode::On);
            observe(&rig.service, SESSION, 1, permission("req_1"));
            assert_eq!(rig.pump(NOW).len(), 2);
            // Resolution with the producer's withdrawal not yet run: the
            // forwarder's recheck drops the entries.
            clear(&rig.service, SESSION, 2, &permission("req_1"));
            assert!(rig.open_ids().is_empty());
            assert!(pending_events_at(&rig.home, NOW + 1).unwrap().is_empty());
            assert!(
                spool_entries(&rig.home).is_empty(),
                "stale entries stay on disk"
            );

            // And the producer's withdrawal removes them on its own.
            observe(&rig.service, SESSION, 3, permission("req_9"));
            let incident = rig.pump(NOW + 2)[0].incident_id.clone().unwrap();
            assert_eq!(withdraw_incident(&rig.home, &incident), 2);
            assert!(spool_entries(&rig.home).is_empty());
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn the_running_producer_spools_alerts_and_withdraws_on_resolution() {
            let rig = rig(WatchdogMode::On);
            assert!(rig.watcher.drive_incidents(&rig.service));
            tokio::time::sleep(Duration::from_millis(50)).await;
            observe(&rig.service, SESSION, 1, permission("req_1"));
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while spool_entries(&rig.home).len() < 2 && std::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(spool_entries(&rig.home).len(), 2);
            clear(&rig.service, SESSION, 2, &permission("req_1"));
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !spool_entries(&rig.home).is_empty() && std::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                spool_entries(&rig.home).is_empty(),
                "resolution left entries behind"
            );
        }

        #[test]
        fn a_revoked_device_gets_nothing() {
            let mut rig = rig(WatchdogMode::On);
            remote_access::revoke(&rig.home, &rig.devices[1]).unwrap();
            observe(&rig.service, SESSION, 1, permission("req_1"));
            let spooled = rig.pump(NOW);
            assert_eq!(spooled.len(), 1);
            assert_eq!(spooled[0].device_id, rig.devices[0]);
            // Revoked after spooling, before forwarding: the recheck drops it.
            remote_access::revoke(&rig.home, &rig.devices[0]).unwrap();
            assert!(pending_events_at(&rig.home, NOW + 1).unwrap().is_empty());
        }

        #[test]
        fn a_muted_session_alerts_nobody_but_its_incident_is_still_listed() {
            let mut rig = rig(WatchdogMode::On);
            rig.service.mute_session(SESSION, true).unwrap();
            observe(&rig.service, SESSION, 1, permission("req_1"));
            assert!(rig.pump(NOW).is_empty());
            assert!(spool_entries(&rig.home).is_empty());
            assert_eq!(rig.open_ids().len(), 1, "muting hid the incident");

            // Muted after spooling, before forwarding: the recheck drops it.
            rig.service.mute_session(SESSION, false).unwrap();
            clear(&rig.service, SESSION, 2, &permission("req_1"));
            observe(&rig.service, SESSION, 3, permission("req_2"));
            assert_eq!(rig.pump(NOW + 1).len(), 2);
            assert_eq!(pending_events_at(&rig.home, NOW + 1).unwrap().len(), 2);
            rig.service.mute_session(SESSION, true).unwrap();
            assert!(pending_events_at(&rig.home, NOW + 2).unwrap().is_empty());
        }

        #[test]
        fn expired_entries_are_never_returned() {
            let mut rig = rig(WatchdogMode::On);
            observe(&rig.service, SESSION, 1, permission("req_1"));
            assert_eq!(rig.pump(NOW).len(), 2);
            let at = NOW + INCIDENT_ALERT_TTL.as_secs();
            assert_eq!(pending_events_at(&rig.home, at - 1).unwrap().len(), 2);
            assert!(pending_events_at(&rig.home, at).unwrap().is_empty());
        }

        #[test]
        fn shadow_mode_spools_no_incident_alert_and_keeps_the_legacy_path() {
            let mut rig = rig(WatchdogMode::Shadow);
            assert!(!rig.watcher.drive_incidents(&rig.service));
            assert!(!rig.watcher.incident_driven());
            observe(&rig.service, SESSION, 1, permission("req_1"));
            assert!(rig.pump(NOW).is_empty());
            assert_eq!(rig.open_ids().len(), 1);
            // Even an alert handed over by mistake is refused outside `on`.
            let incident = rig.open_ids().remove(0);
            let alert = AttentionAlert {
                incident_id: incident,
                session_ref: SESSION.to_owned(),
                category: crate::attention::contract::AttentionCategory::NeedsInput,
                urgency: AttentionUrgency::ActionRequired,
                revision: 1,
                cursor: String::new(),
            };
            assert!(rig
                .watcher
                .spool_alert(&rig.service, &alert, NOW)
                .is_empty());
        }

        /// What leaves the Mac for one incident alert, and everything this
        /// path wrote to disk, carries no session name, title, category in
        /// clear text, or terminal content. The sealed payload carries the
        /// incident keys, sealed as payload version 2.
        #[test]
        fn payloads_and_files_hold_no_forbidden_fields() {
            let mut rig = rig(WatchdogMode::On);
            observe(&rig.service, SESSION, 1, trust());
            let spooled = rig.pump(NOW);
            assert_eq!(spooled.len(), 2);
            let keyed = spooled
                .iter()
                .find(|event| event.device_id == rig.devices[0])
                .unwrap();
            assert!(spooled
                .iter()
                .find(|event| event.device_id == rig.devices[1])
                .unwrap()
                .sealed
                .is_none());

            let payload = open_sealed(&rig, keyed);
            assert_eq!(payload["v"], 2);
            assert_eq!(payload["k"], "approval");
            assert_eq!(payload["s"], SESSION);
            assert_eq!(payload["n"], NAME);
            assert_eq!(payload["t"], TITLE);
            assert_eq!(payload["c"], "needs_input");
            assert_eq!(payload["i"], keyed.incident_id.clone().unwrap());
            assert_eq!(payload["x"], NOW + INCIDENT_ALERT_TTL.as_secs());

            // Exactly what a forwarder sends to the control plane.
            let wire = serde_json::json!({
                "eventId": keyed.event_id,
                "sealed": keyed.sealed,
                "incidentId": keyed.incident_id,
            })
            .to_string();
            let forbidden = [
                NAME,
                TITLE,
                SESSION,
                "needs_input",
                "workspace_trust",
                "trust",
                "claude",
                "permission",
            ];
            for word in forbidden {
                assert!(!wire.contains(word), "{word} leaves the Mac in the clear");
            }
            // The spool entry, which Desktop reads, names no category either.
            let entry = serde_json::to_string(keyed).unwrap();
            for word in [NAME, TITLE, "needs_input", "workspace_trust", "trust"] {
                assert!(!entry.contains(word), "{word} in the spool entry");
            }
            // Nothing this path wrote anywhere under the home holds a label
            // or the category in clear text.
            let mut stack = vec![rig.home.root().to_owned()];
            while let Some(path) = stack.pop() {
                if path.is_dir() {
                    stack.extend(fs::read_dir(&path).unwrap().flatten().map(|e| e.path()));
                    continue;
                }
                let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
                for word in [NAME, TITLE] {
                    assert!(!text.contains(word), "{word} written to {}", path.display());
                }
                let in_store = path.starts_with(attention_dir(&rig.home));
                if !in_store {
                    assert!(
                        !text.contains("needs_input"),
                        "category written outside the store to {}",
                        path.display()
                    );
                }
            }
        }

        /// Mode `on` keeps completions on the legacy path and moves
        /// approvals to incidents; `off` and `shadow` keep both legacy.
        #[test]
        fn completion_preferences_apply_to_the_legacy_path_in_each_mode() {
            for driven in [false, true] {
                let (directory, home, device) = enrolled_home();
                let hub = ConversationHub::with_connector_factory(
                    directory.path().join("hub"),
                    Arc::new(|_| Box::new(IdleConnector) as Box<dyn Connector>),
                )
                .unwrap();
                let id = ConversationId::new("ses_modes");
                hub.ensure_watched(&id).unwrap();
                let set = |phase| {
                    hub.apply_poll(&id, vec![ConnectorMutation::State(state(phase, None))])
                        .unwrap()
                };
                set(ConversationPhase::Working);
                let watcher = AttentionWatcher::new(home.clone(), hub.clone());
                watcher.state.lock().unwrap().incident_driven = driven;
                watcher.watch(id.as_str(), &device);
                assert!(watcher.tick_at(1_000).unwrap().is_empty());
                set(ConversationPhase::AwaitingInput);
                let approvals = watcher.tick_at(1_001).unwrap();
                set(ConversationPhase::Working);
                assert!(watcher.tick_at(1_002).unwrap().is_empty());
                set(ConversationPhase::Idle);
                let completions = watcher.tick_at(1_003).unwrap();
                assert_eq!(completions.len(), 1);
                assert_eq!(completions[0].kind, AttentionKind::Completion);
                assert_eq!(completions[0].incident_id, None);

                let service = service(&attention_dir(&home), WatchdogMode::On);
                service.set_completion_alerts(false).unwrap();
                set(ConversationPhase::Working);
                assert!(watcher.tick_at(1_004).unwrap().is_empty());
                set(ConversationPhase::Idle);
                assert!(watcher.tick_at(1_005).unwrap().is_empty());
                assert_eq!(pending_events_at(&home, 1_005).unwrap(), approvals);

                service.set_completion_alerts(true).unwrap();
                assert!(watcher.tick_at(1_006).unwrap().is_empty());
                set(ConversationPhase::Working);
                assert!(watcher.tick_at(1_007).unwrap().is_empty());
                set(ConversationPhase::Idle);
                let new_completions = watcher.tick_at(1_008).unwrap();
                assert_eq!(new_completions.len(), 1);
                assert_ne!(new_completions[0].event_id, completions[0].event_id);
                if driven {
                    assert!(approvals.is_empty(), "mode on spooled a legacy approval");
                } else {
                    assert_eq!(approvals.len(), 1);
                    assert_eq!(approvals[0].kind, AttentionKind::Approval);
                    // Today's entry shape, byte for byte: no new keys.
                    let json = serde_json::to_value(&approvals[0]).unwrap();
                    let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
                    keys.sort();
                    assert_eq!(
                        keys,
                        ["createdAt", "deviceId", "eventId", "kind", "sessionId"]
                    );
                }
            }
        }
    }
}
