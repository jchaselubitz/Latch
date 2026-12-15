//! The incident engine and its durable store: the timeline fixtures in
//! `fixtures/watchdog/`, restart and crash recovery, journal replay and
//! gaps, bounds and pruning, clearing, modes, receiver lag, and that every
//! stored or emitted record validates against `schemas/attention/v1` and
//! holds no captured content.
//!
//! Every timing decision runs on a fake clock; no test sleeps for a
//! threshold. Every store lives in a temporary directory.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jsonschema::{Registry, Validator};
use latch::attention::clock::rfc3339;
use latch::attention::contract::{
    AttentionActorKind, AttentionCapacity, AttentionCategory, AttentionCoverage,
    AttentionDestination, AttentionDestinationFilters, AttentionDestinationKind,
    AttentionDestinationState, AttentionEvent, AttentionEventType, AttentionEventsResponse,
    AttentionGapReason, AttentionGrants, AttentionIncident, AttentionKind, AttentionNoteCode,
    AttentionObservation, AttentionSessionCoverage, AttentionSource, AttentionStatus,
};
use latch::attention::store::{attention_dir, JOURNAL_FILE, OUTBOX_DIR, STATE_FILE};
use latch::attention::{
    Bounds, Driver, Engine, EngineConfig, FakeClock, ListFilter, ObservationSource, WatchdogMode,
};
use latch::session::paths::LatchHome;
use latch::watchdog::rules::Agent;
use latch::watchdog::{
    AgentPhase, ClearReason, Evidence, ProgressSignal, RetryInstant, SessionCoverage, SessionView,
    UnwatchReason, WatchChange, WatchEvent,
};
use serde_json::{json, Value};
use tokio::sync::broadcast;

/// 2026-12-14T16:00:00Z.
const BASE: u64 = 1_797_264_000_000;
const SESSION: &str = "ses_a1";

// ----- harness --------------------------------------------------------------

struct FakeSource {
    sender: broadcast::Sender<WatchEvent>,
    views: Mutex<Vec<SessionView>>,
    running: Mutex<Vec<AttentionSessionCoverage>>,
}

impl FakeSource {
    fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            sender: broadcast::channel(capacity).0,
            views: Mutex::new(Vec::new()),
            running: Mutex::new(Vec::new()),
        })
    }

    fn set_views(&self, views: Vec<SessionView>) {
        *self.views.lock().unwrap() = views;
    }
}

impl ObservationSource for FakeSource {
    fn subscribe(&self) -> (broadcast::Receiver<WatchEvent>, Vec<SessionView>, u64) {
        (self.sender.subscribe(), self.sessions(), 0)
    }
    fn sessions(&self) -> Vec<SessionView> {
        self.views.lock().unwrap().clone()
    }
    fn coverage(&self) -> Vec<AttentionSessionCoverage> {
        let mut rows: Vec<_> = self
            .sessions()
            .into_iter()
            .map(|view| AttentionSessionCoverage {
                session_ref: view.session,
                coverage: view.coverage.coverage,
                reason: view.coverage.reason,
            })
            .collect();
        rows.extend(self.running.lock().unwrap().iter().cloned());
        rows
    }
    fn capacity(&self) -> AttentionCapacity {
        AttentionCapacity {
            watched: self.sessions().len() as u64,
            limit: 64,
            dropped: self.running.lock().unwrap().len() as u64,
        }
    }
}

struct Harness {
    root: tempfile::TempDir,
    clock: Arc<FakeClock>,
    source: Arc<FakeSource>,
    config: EngineConfig,
    engine: Option<Engine>,
    alerts: Option<broadcast::Receiver<latch::attention::AttentionAlert>>,
    received_alerts: Vec<String>,
    seq: u64,
}

impl Harness {
    fn new(mode: WatchdogMode) -> Self {
        Self::with(EngineConfig {
            mode,
            ..EngineConfig::default()
        })
    }

    fn with(config: EngineConfig) -> Self {
        let mut harness = Self {
            root: tempfile::tempdir().unwrap(),
            clock: Arc::new(FakeClock::new(BASE)),
            source: FakeSource::new(1024),
            config,
            engine: None,
            alerts: None,
            received_alerts: Vec::new(),
            seq: 0,
        };
        harness.open();
        harness
    }

    fn home(&self) -> LatchHome {
        LatchHome::new(self.root.path())
    }

    fn dir(&self) -> PathBuf {
        attention_dir(&self.home())
    }

    fn open(&mut self) {
        self.drain_alerts();
        self.engine = None;
        let engine = Engine::open(
            &self.dir(),
            self.config.clone(),
            self.clock.clone(),
            Some(self.source.clone()),
        )
        .unwrap();
        self.alerts = Some(engine.subscribe_alerts());
        self.engine = Some(engine);
    }

    fn engine(&mut self) -> &mut Engine {
        self.engine.as_mut().unwrap()
    }

    fn set_time(&self, offset: u64) {
        self.clock.set(BASE + offset);
    }

    fn send_at(&mut self, session: &str, offset: u64, change: WatchChange) {
        self.set_time(offset);
        self.seq += 1;
        let event = WatchEvent {
            seq: self.seq,
            session: session.to_owned(),
            at_unix_ms: BASE + offset,
            change,
        };
        self.engine().apply(&event);
        self.drain_alerts();
    }

    fn tick_at(&mut self, offset: u64) {
        self.set_time(offset);
        self.engine().tick();
        self.drain_alerts();
    }

    fn drain_alerts(&mut self) {
        if let Some(alerts) = self.alerts.as_mut() {
            while let Ok(alert) = alerts.try_recv() {
                self.received_alerts.push(alert.incident_id);
            }
        }
    }

    fn journal(&self) -> Vec<AttentionEvent> {
        read_journal(&self.dir())
    }

    fn open_ids(&mut self) -> Vec<String> {
        self.engine()
            .list(&ListFilter::default())
            .incidents
            .into_iter()
            .map(|incident| incident.incident_id)
            .collect()
    }
}

fn read_journal(dir: &Path) -> Vec<AttentionEvent> {
    let text = fs::read_to_string(dir.join(JOURNAL_FILE)).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}")))
        .collect()
}

fn evidence(
    source: AttentionSource,
    key: &str,
    category: AttentionCategory,
    kind: AttentionKind,
) -> Evidence {
    Evidence {
        source,
        key: key.to_owned(),
        category,
        kind,
        retry_at: None,
        rule: None,
        request_kind: None,
        agent: None,
        screen_hash: (source == AttentionSource::Screen).then(|| "0011223344556677".to_owned()),
    }
}

fn trust() -> Evidence {
    evidence(
        AttentionSource::Screen,
        "claude.workspace_trust",
        AttentionCategory::NeedsInput,
        AttentionKind::WorkspaceTrust,
    )
}

fn permission(request: &str) -> Evidence {
    evidence(
        AttentionSource::Structured,
        request,
        AttentionCategory::NeedsInput,
        AttentionKind::Permission,
    )
}

fn sign_in() -> Evidence {
    evidence(
        AttentionSource::Screen,
        "claude.login_required",
        AttentionCategory::SignInRequired,
        AttentionKind::SignIn,
    )
}

fn observed(evidence: Evidence) -> WatchChange {
    WatchChange::Observed { evidence }
}

fn cleared(evidence: &Evidence) -> WatchChange {
    WatchChange::Cleared {
        source: evidence.source,
        key: evidence.key.clone(),
        reason: ClearReason::Gone,
    }
}

fn view(session: &str, evidence: Vec<Evidence>, phase: Option<AgentPhase>) -> SessionView {
    SessionView {
        session: session.to_owned(),
        coverage: SessionCoverage {
            coverage: AttentionCoverage::Full,
            reason: None,
        },
        observation: AttentionObservation::Live,
        evidence,
        phase,
        agent: None,
        agent_from_foreground: false,
        activity: 0,
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

// ----- timeline fixtures ----------------------------------------------------

fn phase(name: &str) -> AgentPhase {
    match name {
        "starting" => AgentPhase::Starting,
        "idle" => AgentPhase::Idle,
        "working" => AgentPhase::Working,
        "awaiting_input" => AgentPhase::AwaitingInput,
        "exited" => AgentPhase::Exited,
        "unavailable" => AgentPhase::Unavailable,
        other => panic!("phase {other}"),
    }
}

fn from_code<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{value}: {e}"))
}

fn fixture_evidence(spec: &Value, at_ms: u64) -> Evidence {
    let source: AttentionSource = from_code(&spec["source"]);
    let mut evidence = evidence(
        source,
        spec["key"].as_str().unwrap(),
        from_code(&spec["category"]),
        from_code(&spec["kind"]),
    );
    if let Some(seconds) = spec["retryAfterSeconds"].as_u64() {
        evidence.retry_at = Some(RetryInstant::At {
            unix_seconds: at_ms / 1000 + seconds,
        });
    }
    if spec["retryUnresolved"].as_bool() == Some(true) {
        evidence.retry_at = Some(RetryInstant::Unresolved {
            hour: 15,
            minute: 0,
            zone: "Europe/Berlin".into(),
        });
    }
    if let Some(screen) = spec["screen"].as_str() {
        evidence.screen_hash = Some(screen.to_owned());
    }
    evidence
}

fn fixture_views(spec: &Value, at_ms: u64) -> Vec<SessionView> {
    spec["views"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            view(
                row["session"].as_str().unwrap_or(SESSION),
                row["evidence"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|spec| fixture_evidence(spec, at_ms))
                    .collect(),
                row["phase"].as_str().map(phase),
            )
        })
        .collect()
}

fn coverage(name: &str) -> SessionCoverage {
    SessionCoverage {
        coverage: from_code(&json!(name)),
        reason: None,
    }
}

/// Runs one timeline; returns the harness for further inspection.
fn run_timeline(name: &str, timeline: &Value) -> Harness {
    let mode = WatchdogMode::parse(timeline["mode"].as_str().unwrap_or("on"));
    let mut harness = Harness::new(mode);
    if let Some(stall) = timeline.get("stall") {
        let mut preferences = harness.engine().preferences();
        preferences.stall.enabled = stall["enabled"].as_bool().unwrap();
        preferences.stall.after_seconds = stall["afterSeconds"].as_u64().unwrap();
        harness.engine().set_preferences(preferences).unwrap();
    }
    let mut last = 0;
    for step in timeline["steps"].as_array().unwrap() {
        let at = step["at"].as_u64().unwrap();
        assert!(at >= last, "{name}: steps must be in time order");
        last = at;
        let session = step["session"].as_str().unwrap_or(SESSION).to_owned();
        let at_ms = BASE + at;
        let change = if let Some(value) = step.get("phase") {
            Some(WatchChange::Phase {
                phase: phase(value.as_str().unwrap()),
            })
        } else if let Some(spec) = step.get("observe") {
            Some(observed(fixture_evidence(spec, at_ms)))
        } else if let Some(spec) = step.get("clear") {
            Some(WatchChange::Cleared {
                source: from_code(&spec["source"]),
                key: spec["key"].as_str().unwrap().to_owned(),
                reason: spec.get("reason").map_or(ClearReason::Gone, |reason| {
                    match reason.as_str().unwrap() {
                        "gone" => ClearReason::Gone,
                        "session_exited" => ClearReason::SessionExited,
                        "unwatched" => ClearReason::Unwatched,
                        other => panic!("clear reason {other}"),
                    }
                }),
            })
        } else if let Some(value) = step.get("observation") {
            Some(WatchChange::Observation {
                observation: from_code(value),
            })
        } else if let Some(spec) = step.get("exited") {
            Some(WatchChange::Exited {
                status: spec["status"].as_i64().map(|status| status as i32),
                signal: spec["signal"].as_i64().map(|signal| signal as i32),
            })
        } else if let Some(value) = step.get("progress") {
            Some(WatchChange::Progress {
                signal: match value.as_str().unwrap() {
                    "screen" => ProgressSignal::Screen,
                    "transcript" => ProgressSignal::Transcript,
                    "foreground_command" => ProgressSignal::ForegroundCommand,
                    other => panic!("progress signal {other}"),
                },
            })
        } else if step.get("stopRequested").is_some() {
            Some(WatchChange::StopRequested)
        } else if let Some(value) = step.get("foreground") {
            Some(WatchChange::Foreground {
                agent: value.as_str().map(|agent| match agent {
                    "claude" => Agent::ClaudeCode,
                    "codex" => Agent::Codex,
                    other => panic!("agent {other}"),
                }),
            })
        } else if let Some(value) = step.get("watching") {
            Some(WatchChange::Watching {
                coverage: coverage(value.as_str().unwrap()),
            })
        } else if let Some(value) = step.get("unwatched") {
            Some(WatchChange::Unwatched {
                reason: match value.as_str().unwrap() {
                    "exited" => UnwatchReason::Exited,
                    "removed" => UnwatchReason::Removed,
                    "capacity" => UnwatchReason::Capacity,
                    "stopped" => UnwatchReason::Stopped,
                    other => panic!("unwatch reason {other}"),
                },
            })
        } else if let Some(spec) = step.get("restart") {
            harness.set_time(at);
            let views = fixture_views(spec, at_ms);
            harness.source.set_views(views.clone());
            harness.open();
            harness.engine().start_from(&views);
            None
        } else if let Some(spec) = step.get("runtime") {
            // What the runtime's snapshot holds from now on.
            harness.source.set_views(fixture_views(spec, at_ms));
            None
        } else if let Some(spec) = step.get("resync") {
            harness.set_time(at);
            let views = fixture_views(spec, at_ms);
            harness.source.set_views(views.clone());
            harness.engine().resync(&views, &[]);
            None
        } else {
            assert!(step.get("tick").is_some(), "{name}: unknown step {step}");
            None
        };
        if let Some(change) = change {
            harness.send_at(&session, at, change);
        }
        harness.tick_at(at);
    }

    let expect = &timeline["expect"];
    let journal = harness.journal();
    let mut labels: HashMap<String, String> = HashMap::new();
    let label_of =
        |label: &str, id: &str, labels: &mut HashMap<String, String>| match labels.get(label) {
            Some(known) => assert_eq!(known, id, "{name}: incident {label} changed identity"),
            None => {
                assert!(
                    !labels.values().any(|known| known == id),
                    "{name}: {label} reuses another incident's identity"
                );
                labels.insert(label.to_owned(), id.to_owned());
            }
        };
    let expected = expect["events"].as_array().unwrap();
    let summary: Vec<String> = journal
        .iter()
        .map(|event| {
            format!(
                "{:?} {} {:?} {:?} rev{} at {}",
                event.event_type,
                &event.incident_id[..10],
                event.category,
                event.urgency,
                event.revision,
                event.emitted_at
            )
        })
        .collect();
    assert_eq!(
        journal.len(),
        expected.len(),
        "{name}: journal {summary:#?}"
    );
    for (event, want) in journal.iter().zip(expected) {
        let context = format!("{name}: {want} vs {summary:#?}");
        assert_eq!(
            event.event_type,
            from_code::<AttentionEventType>(&want["type"]),
            "{context}"
        );
        label_of(
            want["incident"].as_str().unwrap(),
            &event.incident_id,
            &mut labels,
        );
        assert_eq!(event.category, from_code(&want["category"]), "{context}");
        assert_eq!(event.urgency, from_code(&want["urgency"]), "{context}");
        assert_eq!(
            event.revision,
            want["revision"].as_u64().unwrap(),
            "{context}"
        );
        assert_eq!(
            event.emitted_at,
            rfc3339(BASE + want["at"].as_u64().unwrap()),
            "{context}"
        );
        if let Some(occurred) = want["occurredAt"].as_u64() {
            assert_eq!(event.occurred_at, rfc3339(BASE + occurred), "{context}");
        }
    }
    let alerts: Vec<String> = expect["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|label| labels[label.as_str().unwrap()].clone())
        .collect();
    assert_eq!(harness.received_alerts, alerts, "{name}: alerts");
    if let Some(finals) = expect["final"].as_object() {
        for (label, fields) in finals {
            let id = labels[label].clone();
            let incident = harness.engine().get(&id).unwrap();
            let actual = serde_json::to_value(&incident).unwrap();
            for (field, want) in fields.as_object().unwrap() {
                let want = match (field.as_str(), want) {
                    ("retryAt", Value::Number(offset)) => {
                        json!(rfc3339(BASE + offset.as_u64().unwrap()))
                    }
                    _ => want.clone(),
                };
                assert_eq!(actual[field], want, "{name}: {label}.{field} in {actual:#}");
            }
        }
    }
    harness
}

fn timelines() -> Vec<(String, Value)> {
    let mut timelines: Vec<(String, Value)> = fs::read_dir(root().join("fixtures/watchdog"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| {
            let text = fs::read_to_string(&path).unwrap();
            (
                path.file_stem().unwrap().to_string_lossy().into_owned(),
                serde_json::from_str(&text).unwrap(),
            )
        })
        .collect();
    timelines.sort_by(|a, b| a.0.cmp(&b.0));
    timelines
}

#[test]
fn every_timeline_fixture_produces_its_expected_incidents() {
    let timelines = timelines();
    for required in [
        "connection-short-outage",
        "connection-sustained-retry",
        "connection-retries-exhausted",
        "sign-in-expired-login",
        "rate-limit-short",
        "rate-limit-long",
        "agent-crash",
        "agent-clean-exit",
        "agent-user-stop",
        "agent-returned-to-shell",
        "permission-prompt-one-incident",
        "quoted-prompt",
        "idle-shell",
        "quiet-build",
        "stall-on",
        "stall-off",
    ] {
        assert!(
            timelines.iter().any(|(name, _)| name == required),
            "missing fixtures/watchdog/{required}.json"
        );
    }
    for (name, timeline) in &timelines {
        assert_eq!(timeline["schema"], "latch.watchdog.timeline/1", "{name}");
        run_timeline(name, timeline);
    }
}

// ----- schema validation and privacy ---------------------------------------

fn json_files(directory: &Path) -> Vec<Value> {
    fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap())
        .collect()
}

fn validator(name: &str) -> Validator {
    let mut registry = Registry::new();
    for directory in ["schemas/attention/v1", "schemas/remote-access/v2"] {
        for schema in json_files(&root().join(directory)) {
            let id = schema["$id"].as_str().unwrap().to_owned();
            registry = registry.add(id, schema).unwrap();
        }
    }
    let registry = registry.prepare().unwrap();
    let id =
        format!("https://latch.cooperativ.dev/schemas/attention/v1/attention-{name}.schema.json");
    jsonschema::options()
        .with_registry(&registry)
        .build(&json!({ "$ref": id }))
        .unwrap()
}

fn assert_valid(validator: &Validator, value: &Value, what: &str) {
    let errors: Vec<String> = validator
        .iter_errors(value)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{what}: {errors:#?}\n{value:#}");
}

/// Captured content that must never reach the store: screen text, paths,
/// URLs, request ids and zone names the observations carried.
const FORBIDDEN: &[&str] = &[
    "Do you trust",
    "Retrying in",
    "/Users/",
    "/home/",
    "://",
    "alice",
    "secret-project",
    "Berlin",
    "claude.workspace_trust",
    "req1",
];

fn validate_store(dir: &Path, engine: &Engine) {
    let incident = validator("incident");
    let event = validator("event");
    let state: Value = serde_json::from_slice(&fs::read(dir.join(STATE_FILE)).unwrap()).unwrap();
    for open in state["open"].as_array().unwrap() {
        assert_valid(&incident, &open["incident"], "stored open incident");
    }
    for resolved in state["history"].as_array().unwrap() {
        assert_valid(&incident, resolved, "stored history incident");
    }
    for pending in state["pending"].as_array().unwrap() {
        assert_valid(&event, pending, "stored pending event");
    }
    assert_valid(
        &validator("preferences"),
        &state["preferences"],
        "preferences",
    );
    for destination in state["destinations"].as_array().unwrap() {
        assert_valid(&validator("destination"), destination, "destination");
    }
    for line in read_journal(dir) {
        assert_valid(
            &event,
            &serde_json::to_value(line).unwrap(),
            "journal event",
        );
    }
    let list = serde_json::to_value(engine.list(&ListFilter::default())).unwrap();
    assert_valid(&validator("list"), &list, "list");
    let resolved = serde_json::to_value(engine.list(&ListFilter {
        status: Some(AttentionStatus::Resolved),
        ..ListFilter::default()
    }))
    .unwrap();
    assert_valid(&validator("list"), &resolved, "list of resolved");
    let history = serde_json::to_value(engine.history(None, 2).unwrap()).unwrap();
    assert_valid(&validator("history"), &history, "history");
    let snapshot = validator("snapshot");
    for cursor in [
        None,
        Some(engine.stats().as_of.as_str()),
        Some("otherepoch:1"),
    ] {
        let page = serde_json::to_value(engine.events_after(cursor, 3).unwrap()).unwrap();
        assert_valid(&snapshot, &page, "events page");
    }
    // Privacy: no file under the store holds captured content.
    for path in walk(dir) {
        let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
        for forbidden in FORBIDDEN {
            assert!(!text.contains(forbidden), "{path:?} holds {forbidden:?}");
        }
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[test]
fn every_stored_and_emitted_record_validates_and_holds_no_captured_content() {
    for (name, timeline) in timelines() {
        let harness = run_timeline(&name, &timeline);
        validate_store(&harness.dir(), harness.engine.as_ref().unwrap());
    }
    // Observations that carry content in their keys and retry times.
    let mut harness = Harness::new(WatchdogMode::On);
    let mut request = permission("req1/Users/alice/secret-project");
    request.request_kind = Some("command".into());
    harness.send_at(SESSION, 0, observed(request.clone()));
    let mut limit = evidence(
        AttentionSource::Screen,
        "claude.rate_limit",
        AttentionCategory::RateLimited,
        AttentionKind::RateLimit,
    );
    limit.retry_at = Some(RetryInstant::Unresolved {
        hour: 15,
        minute: 0,
        zone: "Europe/Berlin".into(),
    });
    harness.send_at(SESSION, 10, observed(limit));
    harness.send_at(SESSION, 20, observed(trust()));
    let first = harness.open_ids()[0].clone();
    harness
        .engine()
        .acknowledge(
            &first,
            AttentionActorKind::Agent,
            "dst_dot",
            Some(AttentionNoteCode::Investigating),
        )
        .unwrap();
    harness
        .engine()
        .put_destination(destination("dst_dot", AttentionDestinationState::Active))
        .unwrap();
    let cursor = harness.engine().stats().as_of;
    harness
        .engine()
        .set_outbox_cursor("dst_dot", &cursor)
        .unwrap();
    harness.send_at(SESSION, 30, cleared(&request));
    let snapshot =
        serde_json::to_value(harness.engine().snapshot(AttentionGapReason::CursorExpired)).unwrap();
    assert_valid(&validator("snapshot"), &snapshot, "gap snapshot");
    validate_store(&harness.dir(), harness.engine.as_ref().unwrap());
}

// ----- identity and state machine -------------------------------------------

#[test]
fn one_identity_per_blocker_across_repeated_observations() {
    let mut harness = Harness::new(WatchdogMode::Shadow);
    for (offset, hash) in [(0, "a"), (2_000, "b"), (4_000, "c"), (6_000, "a")] {
        let mut prompt = trust();
        prompt.screen_hash = Some(hash.repeat(16));
        harness.send_at(SESSION, offset, observed(prompt));
    }
    let journal = harness.journal();
    assert_eq!(journal.len(), 1, "redraws are not changes: {journal:#?}");
    let first = journal[0].incident_id.clone();

    // A recurrence after resolution is a new incident; the identity is a
    // pure function of (session, category, key, occurrence).
    harness.send_at(SESSION, 7_000, cleared(&trust()));
    harness.send_at(SESSION, 8_000, observed(trust()));
    let second = harness.open_ids()[0].clone();
    assert_ne!(first, second);

    let mut other = Harness::new(WatchdogMode::Shadow);
    other.send_at(SESSION, 0, observed(trust()));
    assert_eq!(
        other.open_ids(),
        vec![first.clone()],
        "identity is deterministic"
    );
    other.send_at(SESSION, 1, cleared(&trust()));
    other.send_at(SESSION, 2, observed(trust()));
    assert_eq!(other.open_ids(), vec![second]);
}

#[test]
fn acknowledging_or_muting_never_resolves() {
    let mut harness = Harness::new(WatchdogMode::On);
    harness.send_at(SESSION, 0, observed(trust()));
    let id = harness.open_ids()[0].clone();
    let acked = harness
        .engine()
        .acknowledge(&id, AttentionActorKind::Person, "local", None)
        .unwrap();
    assert_eq!(acked.status, AttentionStatus::Open);
    assert_eq!(acked.revision, 2);
    for index in 0..20 {
        harness
            .engine()
            .acknowledge(
                &id,
                AttentionActorKind::Agent,
                &format!("agent{index}"),
                None,
            )
            .unwrap();
    }
    assert_eq!(
        harness.engine().get(&id).unwrap().acknowledgements.len(),
        16
    );
    assert!(harness
        .engine()
        .acknowledge("inc_nope", AttentionActorKind::Agent, "a", None)
        .is_err());
    assert!(harness
        .engine()
        .acknowledge(&id, AttentionActorKind::Agent, "not a ref", None)
        .is_err());

    let mut preferences = harness.engine().preferences();
    preferences.muted_sessions.push(SESSION.into());
    harness.engine().set_preferences(preferences).unwrap();
    let muted = harness.engine().get(&id).unwrap();
    assert!(muted.muted);
    assert_eq!(muted.status, AttentionStatus::Open);
    let types: Vec<_> = harness.journal().iter().map(|e| e.event_type).collect();
    assert_eq!(types[1], AttentionEventType::Acknowledged);
    assert_eq!(*types.last().unwrap(), AttentionEventType::Updated);

    // A muted incident becoming alertable records it but notifies nobody.
    let before = harness.received_alerts.len();
    harness.send_at(SESSION, 1_000, observed(sign_in()));
    assert_eq!(harness.received_alerts.len(), before);
    assert_eq!(harness.open_ids().len(), 2);
}

// ----- modes ------------------------------------------------------------

#[test]
fn off_mode_creates_and_writes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let home = LatchHome::new(root.path());
    fs::write(home.config_file(), "attention.watchdog = \"off\"\n").unwrap();
    assert!(!latch::watchdog::owner::enabled(&home));
    let source = FakeSource::new(16);
    let running = latch::attention::start(&home, source).unwrap();
    assert!(running.is_none());
    assert!(!attention_dir(&home).exists());
    let entries: Vec<_> = fs::read_dir(root.path()).unwrap().collect();
    assert_eq!(entries.len(), 1, "only the config file: {entries:?}");
}

#[test]
fn shadow_records_without_alerting_and_on_alerts_once() {
    let mut shadow = Harness::new(WatchdogMode::Shadow);
    shadow.send_at(SESSION, 0, observed(trust()));
    shadow.tick_at(120_000);
    assert_eq!(shadow.open_ids().len(), 1);
    assert!(shadow.received_alerts.is_empty());

    let mut on = Harness::new(WatchdogMode::On);
    on.send_at(SESSION, 0, observed(trust()));
    on.send_at(SESSION, 0, observed(permission("r9")));
    on.tick_at(120_000);
    assert_eq!(on.received_alerts.len(), 1, "one alert for one blocker");
}

#[test]
fn the_engine_runs_on_its_own_thread_from_the_owner_entry_point() {
    let root = tempfile::tempdir().unwrap();
    let home = LatchHome::new(root.path());
    let source = FakeSource::new(64);
    let running = latch::attention::start(&home, source.clone())
        .unwrap()
        .expect("shadow is the default");
    let attention = running.attention();
    assert_eq!(attention.mode(), WatchdogMode::Shadow);
    source
        .sender
        .send(WatchEvent {
            seq: 1,
            session: SESSION.into(),
            at_unix_ms: BASE,
            change: observed(trust()),
        })
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while attention.list(&ListFilter::default()).incidents.is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the driver applies events"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    running.stop();
    let dir = attention_dir(&home);
    let mode = |path: &Path| {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    };
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join(STATE_FILE)), 0o600);
    assert_eq!(mode(&dir.join(JOURNAL_FILE)), 0o600);
}

// ----- durability -------------------------------------------------------

#[test]
fn a_restart_in_the_middle_of_an_open_incident_announces_nothing_again() {
    let mut harness = Harness::new(WatchdogMode::On);
    harness.send_at(SESSION, 0, observed(trust()));
    let id = harness.open_ids()[0].clone();
    // Kill: the engine is dropped without any shutdown step.
    harness.source.set_views(vec![view(SESSION, vec![], None)]);
    harness.set_time(1_000);
    harness.open();
    harness.engine().start_from(&[view(SESSION, vec![], None)]);
    // The runtime confirms the prompt again on its second read.
    harness
        .source
        .set_views(vec![view(SESSION, vec![trust()], None)]);
    harness.send_at(SESSION, 2_500, observed(trust()));
    harness.tick_at(30_000);
    assert_eq!(harness.open_ids(), vec![id.clone()]);
    let opened = harness
        .journal()
        .iter()
        .filter(|event| event.event_type == AttentionEventType::Opened)
        .count();
    assert_eq!(opened, 1);
    assert_eq!(
        harness.received_alerts,
        vec![id],
        "one alert across the restart"
    );
}

#[test]
fn a_crash_between_the_state_write_and_the_journal_append_loses_and_repeats_nothing() {
    let mut harness = Harness::new(WatchdogMode::Shadow);
    harness.send_at(SESSION, 0, observed(trust()));
    harness.send_at(SESSION, 10, observed(sign_in()));
    let journal_path = harness.dir().join(JOURNAL_FILE);
    let text = fs::read_to_string(&journal_path).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    let lost = lines.pop().unwrap().to_owned();
    fs::write(&journal_path, lines.join("\n") + "\n").unwrap();
    harness.open();
    assert_eq!(harness.engine().load_report().replayed, 1);
    let journal = harness.journal();
    assert_eq!(journal.len(), 2);
    assert_eq!(serde_json::to_string(&journal[1]).unwrap(), lost);
    // And the next event continues the sequence.
    harness.send_at("ses_b2", 20, observed(trust()));
    let journal = harness.journal();
    assert_eq!(journal.len(), 3);
    assert!(journal[2].cursor.ends_with(":3"));
}

#[test]
fn a_torn_final_journal_line_is_dropped_and_the_rest_is_kept() {
    let mut harness = Harness::new(WatchdogMode::Shadow);
    harness.send_at(SESSION, 0, observed(trust()));
    harness.send_at(SESSION, 10, cleared(&trust()));
    let journal_path = harness.dir().join(JOURNAL_FILE);
    let mut bytes = fs::read(&journal_path).unwrap();
    bytes.extend_from_slice(br#"{"schema":"latch.attention.event/1","eventId":"evt_3"#);
    fs::write(&journal_path, bytes).unwrap();
    harness.open();
    assert!(harness.engine().load_report().journal_truncated);
    assert!(!harness.engine().load_report().epoch_changed);
    assert_eq!(harness.journal().len(), 2);
    harness.send_at(SESSION, 20, observed(trust()));
    assert_eq!(harness.journal().len(), 3, "appends after repair parse");
}

#[test]
fn a_corrupt_state_file_starts_a_new_epoch_and_old_cursors_resync() {
    let mut harness = Harness::new(WatchdogMode::Shadow);
    harness.send_at(SESSION, 0, observed(trust()));
    let stale = harness.engine().stats().as_of;
    fs::write(harness.dir().join(STATE_FILE), b"{ not json").unwrap();
    harness.open();
    assert!(harness.engine().load_report().state_reset);
    assert_ne!(
        harness.engine().stats().epoch,
        stale.split(':').next().unwrap()
    );
    assert!(harness.journal().is_empty());
    match harness.engine().events_after(Some(&stale), 10).unwrap() {
        AttentionEventsResponse::GapSnapshot(gap) => {
            assert_eq!(gap.gap_reason, AttentionGapReason::EpochChanged)
        }
        other => panic!("{other:?}"),
    }
    // The blocker is still on screen: rechecked, it opens again, and the
    // new sequence never reuses an old one.
    harness.send_at(SESSION, 1_000, observed(trust()));
    let journal = harness.journal();
    assert_eq!(journal.len(), 1);
    assert!(journal[0].cursor.ends_with(":2"));
}

#[test]
fn a_corrupt_journal_line_in_the_middle_starts_a_new_epoch_and_keeps_incidents() {
    let mut harness = Harness::new(WatchdogMode::Shadow);
    harness.send_at(SESSION, 0, observed(trust()));
    harness.send_at(SESSION, 10, observed(sign_in()));
    let journal_path = harness.dir().join(JOURNAL_FILE);
    let text = fs::read_to_string(&journal_path).unwrap();
    fs::write(&journal_path, format!("garbage\n{text}")).unwrap();
    let epoch = harness.engine().stats().epoch;
    harness.open();
    assert!(harness.engine().load_report().epoch_changed);
    assert_ne!(harness.engine().stats().epoch, epoch);
    assert_eq!(harness.open_ids().len(), 2);
    assert!(harness.journal().is_empty());
}

#[test]
fn a_crash_between_write_and_rename_leaves_a_readable_store() {
    let mut harness = Harness::new(WatchdogMode::Shadow);
    harness.send_at(SESSION, 0, observed(trust()));
    harness.send_at(SESSION, 10, cleared(&trust()));
    let before = harness.journal();
    // A pruning rewrite and a state write that died before their renames.
    fs::write(
        harness.dir().join(format!(".{JOURNAL_FILE}.tmp")),
        b"{\"half",
    )
    .unwrap();
    fs::write(harness.dir().join(format!(".{STATE_FILE}.tmp")), b"{\"half").unwrap();
    harness.open();
    assert_eq!(harness.engine().load_report(), &Default::default());
    assert_eq!(harness.journal(), before);
    assert!(!harness.dir().join(format!(".{JOURNAL_FILE}.tmp")).exists());
    assert_eq!(
        harness.engine().history(None, 10).unwrap().incidents.len(),
        1
    );
}

// ----- journal and cursors ------------------------------------------------

#[test]
fn the_journal_is_ordered_and_replays_from_any_cursor() {
    let mut harness = Harness::new(WatchdogMode::Shadow);
    for index in 0..5u64 {
        harness.send_at(SESSION, index * 100, observed(trust()));
        harness.send_at(SESSION, index * 100 + 50, cleared(&trust()));
    }
    let journal = harness.journal();
    assert_eq!(journal.len(), 10);
    let mut ids = std::collections::HashSet::new();
    for (index, event) in journal.iter().enumerate() {
        assert!(event.cursor.ends_with(&format!(":{}", index + 1)));
        assert!(ids.insert(event.event_id.clone()), "eventId is unique");
    }
    let page = |cursor: Option<&str>, limit| match harness
        .engine
        .as_ref()
        .unwrap()
        .events_after(cursor, limit)
        .unwrap()
    {
        AttentionEventsResponse::EventsPage(page) => page,
        other => panic!("{other:?}"),
    };
    assert_eq!(page(None, 100).events, journal);
    let mut cursor = None::<String>;
    let mut replayed = Vec::new();
    loop {
        let next = page(cursor.as_deref(), 3);
        if next.events.is_empty() {
            assert_eq!(Some(next.cursor), cursor);
            break;
        }
        replayed.extend(next.events);
        cursor = Some(next.cursor);
    }
    assert_eq!(replayed, journal);
    assert_eq!(page(Some(&journal[6].cursor), 100).events, journal[7..]);
    assert!(harness.engine().events_after(Some("bad"), 1).is_err());
    // A cursor from the future is not served either.
    let epoch = harness.engine().stats().epoch;
    assert!(matches!(
        harness
            .engine()
            .events_after(Some(&format!("{epoch}:999")), 1)
            .unwrap(),
        AttentionEventsResponse::GapSnapshot(_)
    ));
}

#[test]
fn the_live_channel_carries_every_journal_event() {
    let mut harness = Harness::new(WatchdogMode::Shadow);
    let mut live = harness.engine().subscribe_events();
    harness.send_at(SESSION, 0, observed(trust()));
    harness.send_at(SESSION, 5, cleared(&trust()));
    let mut seen = Vec::new();
    while let Ok(event) = live.try_recv() {
        seen.push(event);
    }
    assert_eq!(seen, harness.journal());
}

// ----- bounds and pruning ---------------------------------------------------

fn small_bounds() -> EngineConfig {
    EngineConfig {
        mode: WatchdogMode::Shadow,
        bounds: Bounds {
            max_open: 2,
            max_history: 3,
            max_journal: 6,
            ..Bounds::default()
        },
        ..EngineConfig::default()
    }
}

fn cycle(harness: &mut Harness, session: &str, offset: u64) {
    harness.send_at(session, offset, observed(trust()));
    harness.send_at(session, offset, cleared(&trust()));
}

#[test]
fn the_open_limit_refuses_and_reports_the_excess() {
    let mut harness = Harness::with(small_bounds());
    for (index, session) in ["ses_a1", "ses_a2", "ses_a3"].iter().enumerate() {
        harness.send_at(session, index as u64, observed(trust()));
    }
    let stats = harness.engine().stats();
    assert_eq!(stats.open, 2);
    assert_eq!(stats.open_limit, 2);
    assert_eq!(stats.refused_open, 1);
}

#[test]
fn count_bounds_hold_for_history_and_journal_and_truncation_answers_with_a_gap() {
    let mut harness = Harness::with(small_bounds());
    harness.send_at("ses_keep", 0, observed(trust()));
    let first = harness.engine().stats().as_of;
    for index in 0..5 {
        cycle(&mut harness, &format!("ses_b{index}"), 10 + index);
    }
    let removed = harness.engine().prune().unwrap();
    assert_eq!(removed.history_removed, 2);
    let stats = harness.engine().stats();
    assert_eq!(stats.history, 3);
    assert_eq!(stats.journal, 6);
    assert_eq!(stats.removed_through, 5);
    match harness.engine().events_after(Some(&first), 100).unwrap() {
        AttentionEventsResponse::GapSnapshot(gap) => {
            assert_eq!(gap.gap_reason, AttentionGapReason::CursorExpired);
            assert_eq!(gap.snapshot.incidents.len(), 1, "every open incident");
            // Resuming after the snapshot works.
            let resumed = harness
                .engine()
                .events_after(Some(&gap.snapshot.as_of), 100)
                .unwrap();
            assert!(matches!(resumed, AttentionEventsResponse::EventsPage(_)));
        }
        other => panic!("{other:?}"),
    }
    // Pruning never renumbers.
    let journal = harness.journal();
    assert!(journal[0].cursor.ends_with(":6"));
}

#[test]
fn age_bounds_expire_history_and_journal_on_the_hourly_pass_with_no_writes() {
    let mut harness = Harness::new(WatchdogMode::Shadow);
    cycle(&mut harness, SESSION, 0);
    let pruned_at = harness.engine().stats().last_prune_ms;
    harness.tick_at(59 * 60_000);
    assert_eq!(
        harness.engine().stats().last_prune_ms,
        pruned_at,
        "not yet an hour"
    );
    // Thirty days and an hour later, an owner that wrote nothing since.
    let later = 30 * 24 * 3_600_000 + 3_600_000;
    harness.tick_at(later);
    let stats = harness.engine().stats();
    assert_eq!(stats.last_prune_ms, BASE + later);
    assert_eq!(stats.history, 0);
    assert_eq!(stats.journal, 0);
    assert_eq!(stats.removed_through, 2);
}

#[test]
fn pruning_runs_at_startup() {
    let mut harness = Harness::new(WatchdogMode::Shadow);
    cycle(&mut harness, SESSION, 0);
    harness.set_time(31 * 24 * 3_600_000);
    harness.open();
    let stats = harness.engine().stats();
    assert_eq!(stats.history, 0);
    assert_eq!(stats.journal, 0);
    assert_eq!(stats.last_prune_ms, BASE + 31 * 24 * 3_600_000);
}

#[test]
fn pruning_runs_after_every_hundredth_append() {
    let config = EngineConfig {
        mode: WatchdogMode::Shadow,
        bounds: Bounds {
            journal_age: Duration::from_secs(3600),
            history_age: Duration::from_secs(3600),
            ..Bounds::default()
        },
        ..EngineConfig::default()
    };
    let mut harness = Harness::with(config);
    // Four old events, then appends two hours later. The hourly pass is
    // kept out of the way by ticking nothing; only appends count.
    cycle(&mut harness, SESSION, 0);
    cycle(&mut harness, SESSION, 1);
    let later = 2 * 3_600_000;
    for index in 0..47 {
        cycle(&mut harness, SESSION, later + index);
    }
    // 4 + 94 appends: the 100th has not happened.
    assert_eq!(harness.journal().len(), 98);
    harness.send_at(SESSION, later + 100, observed(trust()));
    assert_eq!(harness.journal().len(), 99);
    harness.send_at(SESSION, later + 101, cleared(&trust()));
    let journal = harness.journal();
    assert_eq!(
        journal.len(),
        96,
        "the 100th append pruned the 4 old events"
    );
    assert!(journal[0].cursor.ends_with(":5"));
    assert_eq!(harness.engine().stats().last_prune_ms, BASE + later + 101);
}

fn destination(id: &str, state: AttentionDestinationState) -> AttentionDestination {
    AttentionDestination {
        destination_id: id.into(),
        kind: AttentionDestinationKind::Webhook,
        filters: AttentionDestinationFilters {
            all_sessions: true,
            sessions: vec![],
            categories: vec![],
            urgencies: vec![],
            event_types: vec![],
        },
        grants: AttentionGrants {
            observe_incidents: true,
            inspect_terminal: false,
            manage_incidents: false,
            control_session: false,
        },
        state,
        last_delivery: None,
        failure_count: 0,
    }
}

#[test]
fn an_undelivered_event_survives_pruning_below_the_cap_and_is_dropped_at_it() {
    let mut harness = Harness::with(small_bounds());
    harness
        .engine()
        .put_destination(destination("dst_hook", AttentionDestinationState::Active))
        .unwrap();
    harness
        .engine()
        .put_destination(destination("dst_paused", AttentionDestinationState::Paused))
        .unwrap();
    cycle(&mut harness, SESSION, 0); // seq 1, 2
    harness.send_at(SESSION, 1, observed(trust())); // seq 3
    let epoch = harness.engine().stats().epoch;
    harness
        .engine()
        .set_outbox_cursor("dst_hook", &format!("{epoch}:2"))
        .unwrap();
    harness
        .engine()
        .set_outbox_cursor("dst_paused", &format!("{epoch}:0"))
        .unwrap();
    // Everything is past the age bound now.
    harness.set_time(31 * 24 * 3_600_000);
    harness.engine().prune().unwrap();
    let journal = harness.journal();
    assert_eq!(
        journal.len(),
        1,
        "only the undelivered event stays: {journal:#?}"
    );
    assert!(journal[0].cursor.ends_with(":3"));
    let sent = harness.engine().outbox_cursor("dst_hook");
    assert!(matches!(
        harness.engine().events_after(sent.as_deref(), 10).unwrap(),
        AttentionEventsResponse::EventsPage(_)
    ));
    // Past the hard count cap the undelivered events go too, and the
    // destination gets a gap.
    let base = 31 * 24 * 3_600_000;
    harness.send_at(SESSION, base, cleared(&trust()));
    for index in 0..3 {
        cycle(&mut harness, SESSION, base + 1 + index);
    }
    harness.engine().prune().unwrap();
    assert_eq!(harness.journal().len(), 6);
    let cursor = harness.engine().outbox_cursor("dst_hook").unwrap();
    assert!(matches!(
        harness.engine().events_after(Some(&cursor), 10).unwrap(),
        AttentionEventsResponse::GapSnapshot(_)
    ));
    // Revoking deletes the outbox.
    harness
        .engine()
        .put_destination(destination("dst_hook", AttentionDestinationState::Revoked))
        .unwrap();
    assert!(harness.engine().outbox_cursor("dst_hook").is_none());
    assert!(!harness
        .dir()
        .join(OUTBOX_DIR)
        .join("dst_hook.json")
        .exists());
}

// ----- clearing -------------------------------------------------------------

#[test]
fn clear_history_keeps_open_incidents_and_their_events() {
    let mut harness = Harness::new(WatchdogMode::Shadow);
    let before = harness.engine().stats().as_of;
    cycle(&mut harness, "ses_b1", 0);
    harness.send_at(SESSION, 10, observed(sign_in()));
    let open = harness.open_ids();
    let epoch = harness.engine().stats().epoch;
    harness.engine().clear_history().unwrap();
    assert_eq!(harness.open_ids(), open);
    assert_eq!(harness.engine().stats().epoch, epoch);
    assert!(harness
        .engine()
        .history(None, 10)
        .unwrap()
        .incidents
        .is_empty());
    let journal = harness.journal();
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].incident_id, open[0]);
    // A reader that may hold the removed events must resync.
    assert!(matches!(
        harness.engine().events_after(Some(&before), 10).unwrap(),
        AttentionEventsResponse::GapSnapshot(_)
    ));
    // The open incident still resolves normally afterwards.
    harness.send_at(SESSION, 20, cleared(&sign_in()));
    assert!(harness.open_ids().is_empty());
}

#[test]
fn clear_all_starts_a_new_epoch_and_a_present_blocker_opens_again_as_a_new_incident() {
    let mut harness = Harness::new(WatchdogMode::On);
    harness
        .engine()
        .put_destination(destination("dst_hook", AttentionDestinationState::Active))
        .unwrap();
    harness.send_at(SESSION, 0, observed(trust()));
    let old = harness.open_ids()[0].clone();
    let stale = harness.engine().stats().as_of;
    harness
        .engine()
        .set_outbox_cursor("dst_hook", &stale)
        .unwrap();
    harness.engine().clear_all().unwrap();
    assert!(harness.open_ids().is_empty());
    assert!(harness.journal().is_empty());
    assert_ne!(
        harness.engine().stats().epoch,
        stale.split(':').next().unwrap()
    );
    assert!(harness.engine().outbox_cursor("dst_hook").is_none());
    assert!(!harness.dir().join(OUTBOX_DIR).exists());
    assert_eq!(harness.engine().destinations().len(), 1, "records stay");
    match harness.engine().events_after(Some(&stale), 10).unwrap() {
        AttentionEventsResponse::GapSnapshot(gap) => {
            assert_eq!(gap.gap_reason, AttentionGapReason::EpochChanged)
        }
        other => panic!("{other:?}"),
    }
    harness.tick_at(1_000);
    let reopened = harness.open_ids();
    assert_eq!(reopened.len(), 1);
    assert_ne!(reopened[0], old);
}

// ----- receiver lag -----------------------------------------------------

#[test]
fn a_lagging_receiver_recovers_from_the_runtime_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(BASE));
    let source = FakeSource::new(4);
    let engine = Engine::open(
        &root.path().join("attention"),
        EngineConfig::default(),
        clock.clone(),
        Some(source.clone()),
    )
    .unwrap();
    let attention = latch::attention::Attention::new(engine);
    let mut driver = Driver::new(attention.clone(), source.clone());
    let send = |seq: u64, session: &str, change: WatchChange| {
        source
            .sender
            .send(WatchEvent {
                seq,
                session: session.into(),
                at_unix_ms: BASE,
                change,
            })
            .unwrap();
    };
    send(1, SESSION, observed(trust()));
    send(2, "ses_gone", observed(trust()));
    assert_eq!(driver.pump(), Some(2));
    assert_eq!(attention.list(&ListFilter::default()).incidents.len(), 2);

    // Ten events while the driver is not reading: the receiver lags.
    send(3, SESSION, cleared(&trust()));
    send(4, SESSION, observed(sign_in()));
    for seq in 5..13 {
        send(
            seq,
            SESSION,
            WatchChange::Phase {
                phase: AgentPhase::Working,
            },
        );
    }
    // What the runtime holds now: the trust prompt is gone, a sign-in
    // screen is up, and the other session ended during the gap.
    source.set_views(vec![view(
        SESSION,
        vec![sign_in()],
        Some(AgentPhase::Working),
    )]);
    driver.pump().unwrap();
    assert_eq!(driver.resyncs(), 1);
    let list = attention.list(&ListFilter::default());
    assert_eq!(list.incidents.len(), 1);
    assert_eq!(
        list.incidents[0].category,
        AttentionCategory::SignInRequired
    );
    let history = attention.history(None, 10).unwrap().incidents;
    let resolutions: Vec<_> = history
        .iter()
        .map(|incident| (incident.session_ref.clone(), incident.resolution))
        .collect();
    assert!(resolutions.contains(&(
        SESSION.to_owned(),
        Some(latch::attention::contract::AttentionResolution::Answered)
    )));
    assert!(resolutions.contains(&(
        "ses_gone".to_owned(),
        Some(latch::attention::contract::AttentionResolution::SessionExited)
    )));
    // Events after the resubscription flow normally.
    send(20, SESSION, cleared(&sign_in()));
    driver.pump().unwrap();
    assert!(attention.list(&ListFilter::default()).incidents.is_empty());
    let _: Vec<AttentionIncident> = history;
}

#[test]
fn revoked_destinations_do_not_count_toward_the_limit_and_are_bounded() {
    use latch::attention::{MAX_DESTINATIONS, MAX_REVOKED_DESTINATIONS};
    let mut harness = Harness::new(WatchdogMode::On);
    for index in 0..MAX_DESTINATIONS {
        let id = format!("dst_{index:02}");
        harness
            .engine()
            .put_destination(destination(&id, AttentionDestinationState::Active))
            .unwrap();
        harness
            .engine()
            .put_destination(destination(&id, AttentionDestinationState::Revoked))
            .unwrap();
    }
    // Every record is revoked, so a new active one fits.
    harness
        .engine()
        .put_destination(destination("dst_new", AttentionDestinationState::Active))
        .unwrap();
    let kept = harness.engine().destinations();
    assert!(
        kept.iter()
            .filter(|d| d.state == AttentionDestinationState::Revoked)
            .count()
            <= MAX_REVOKED_DESTINATIONS,
        "revoked records are bounded"
    );
    assert!(
        kept.iter()
            .any(|d| d.destination_id == "dst_15" && d.state == AttentionDestinationState::Revoked),
        "the newest revoked record stays readable"
    );
    // Fill to the active limit, then one more is refused.
    for index in 1..MAX_DESTINATIONS {
        harness
            .engine()
            .put_destination(destination(
                &format!("dst_act_{index:02}"),
                AttentionDestinationState::Active,
            ))
            .unwrap();
    }
    assert!(harness
        .engine()
        .put_destination(destination("dst_over", AttentionDestinationState::Active))
        .is_err());
    // Revoking one frees a slot again.
    harness
        .engine()
        .put_destination(destination(
            "dst_act_01",
            AttentionDestinationState::Revoked,
        ))
        .unwrap();
    harness
        .engine()
        .put_destination(destination("dst_over", AttentionDestinationState::Active))
        .unwrap();
}
