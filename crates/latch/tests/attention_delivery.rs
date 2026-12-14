//! Subscriptions and durable delivery (objective W12): filtered delivery,
//! duplicates and out-of-order events, coalescing and the per-destination
//! rate, an outage with the full backoff schedule and the `failing`
//! transition, replay from the cursor after an owner restart, an incident
//! that resolves before a retry, revocation and `clear --all` with events
//! queued, a slow destination beside a healthy one and the detector,
//! snapshots after a gap, an `mcp_events` destination without a
//! subscription left alone (its MCP Events delivery is in
//! `attention_dot.rs`), the
//! `local_stream` reader, webhook signatures checked by an independent
//! receiver, the address and scheme rules, and payload and secret scans.
//!
//! Every webhook here is a fake HTTP server on 127.0.0.1 reached with the
//! local-testing flag, or a name the test resolver maps; nothing leaves the
//! machine. Backoff and rate run on a fake clock; every store lives in a
//! temporary directory.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use jsonschema::{Registry, Validator};
use latch::attention::contract::{
    AttentionCategory, AttentionDeliveryFailure, AttentionDestinationKind,
    AttentionDestinationState, AttentionEventType, AttentionEventsResponse, AttentionKind,
    AttentionSource, AttentionUrgency,
};
use latch::attention::delivery::webhook::Resolver;
use latch::attention::delivery::{self, DeliveryConfig, Step, Worker};
use latch::attention::{
    Attention, Bounds, Clock, Engine, EngineConfig, FakeClock, SystemClock, WatchdogMode,
};
use latch::cli::attention::destinations::{NewDestination, DEFAULT_CATEGORIES};
use latch::cli::attention::service::Service;
use latch::cli::json::AttentionClearScope;
use latch::watchdog::{ClearReason, Evidence, WatchChange, WatchEvent};
use serde_json::{json, Value};
use sha2::Digest as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 2026-12-14T16:00:00Z.
const BASE: u64 = 1_797_264_000_000;

// ----- a fake webhook server ------------------------------------------------

#[derive(Debug, Clone)]
struct Received {
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

#[derive(Debug, Clone)]
enum Behaviour {
    Status(u16),
    /// Read the request, then never answer.
    Hang,
    /// Answer after a delay.
    Slow(Duration, u16),
    /// Redirect elsewhere.
    Redirect(String),
}

#[derive(Clone)]
struct Server {
    port: u16,
    received: Arc<Mutex<Vec<Received>>>,
    behaviour: Arc<Mutex<Behaviour>>,
}

impl Server {
    async fn start(behaviour: Behaviour) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Self {
            port: listener.local_addr().unwrap().port(),
            received: Arc::default(),
            behaviour: Arc::new(Mutex::new(behaviour)),
        };
        let serving = server.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    continue;
                };
                let serving = serving.clone();
                tokio::spawn(async move { serving.answer(stream).await });
            }
        });
        server
    }

    async fn answer(&self, mut stream: tokio::net::TcpStream) {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            let Ok(read) = stream.read(&mut chunk).await else {
                return;
            };
            if read == 0 {
                return;
            }
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(at) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break at + 4;
            }
        };
        let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
        let mut headers = HashMap::new();
        for line in head.lines().skip(1) {
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
            }
        }
        let length: usize = headers
            .get("content-length")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        while buffer.len() < head_end + length {
            let Ok(read) = stream.read(&mut chunk).await else {
                return;
            };
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        let body = buffer[head_end..].to_vec();
        self.received
            .lock()
            .unwrap()
            .push(Received { headers, body });
        let behaviour = self.behaviour.lock().unwrap().clone();
        let (status, location) = match behaviour {
            Behaviour::Status(status) => (status, None),
            Behaviour::Hang => {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                return;
            }
            Behaviour::Slow(delay, status) => {
                tokio::time::sleep(delay).await;
                (status, None)
            }
            Behaviour::Redirect(to) => (302, Some(to)),
        };
        let mut response =
            format!("HTTP/1.1 {status} X\r\nContent-Length: 2\r\nConnection: close\r\n");
        if let Some(location) = location {
            response.push_str(&format!("Location: {location}\r\n"));
        }
        response.push_str("\r\nok");
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
    }

    fn set(&self, behaviour: Behaviour) {
        *self.behaviour.lock().unwrap() = behaviour;
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/hook", self.port)
    }

    fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    fn bodies(&self) -> Vec<Value> {
        self.received()
            .iter()
            .map(|request| serde_json::from_slice(&request.body).unwrap())
            .collect()
    }
}

// ----- an independent receiver ----------------------------------------------

/// HMAC-SHA256 written from RFC 2104 over the `sha2` 0.10 digest, apart
/// from the `hmac` crate the sender uses.
fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&sha2::Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.iter().map(|k| k ^ byte).collect::<Vec<u8>>();
    let mut inner = sha2::Sha256::new();
    inner.update(pad(0x36));
    inner.update(message);
    let mut outer = sha2::Sha256::new();
    outer.update(pad(0x5c));
    outer.update(inner.finalize());
    outer.finalize().to_vec()
}

/// What a receiver must do: check the timestamp (5 minutes), verify the
/// signature in constant time, drop a `webhook-id` it has seen, and apply
/// an event only when its revision is newer than what it holds; a snapshot
/// replaces everything.
#[derive(Default)]
struct Receiver {
    seen: HashSet<String>,
    incidents: HashMap<String, u64>,
    applied: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Applied,
    Duplicate,
    Older,
}

impl Receiver {
    fn accept(&mut self, request: &Received, secret: &str, now_s: u64) -> Result<Verdict, String> {
        let id = request.headers.get("webhook-id").ok_or("no webhook-id")?;
        let timestamp: u64 = request
            .headers
            .get("webhook-timestamp")
            .and_then(|value| value.parse().ok())
            .ok_or("no timestamp")?;
        if now_s.abs_diff(timestamp) > 300 {
            return Err("timestamp outside the 5 minute tolerance".to_owned());
        }
        let key = base64::engine::general_purpose::STANDARD
            .decode(secret.strip_prefix("whsec_").ok_or("secret")?)
            .map_err(|error| error.to_string())?;
        let mut signed = format!("{id}.{timestamp}.").into_bytes();
        signed.extend_from_slice(&request.body);
        let expected = base64::engine::general_purpose::STANDARD.encode(hmac_sha256(&key, &signed));
        let header = request
            .headers
            .get("webhook-signature")
            .ok_or("no signature")?;
        let valid = header.split(' ').any(|candidate| {
            candidate.strip_prefix("v1,").is_some_and(|signature| {
                signature.len() == expected.len()
                    && signature
                        .bytes()
                        .zip(expected.bytes())
                        .fold(0, |diff, (a, b)| diff | (a ^ b))
                        == 0
            })
        });
        if !valid {
            return Err("bad signature".to_owned());
        }
        if !self.seen.insert(id.clone()) {
            return Ok(Verdict::Duplicate);
        }
        let body: Value = serde_json::from_slice(&request.body).map_err(|e| e.to_string())?;
        if body["gap"] == json!(true) {
            self.incidents = body["snapshot"]["incidents"]
                .as_array()
                .unwrap()
                .iter()
                .map(|incident| {
                    (
                        incident["incidentId"].as_str().unwrap().to_owned(),
                        incident["revision"].as_u64().unwrap(),
                    )
                })
                .collect();
            return Ok(Verdict::Applied);
        }
        let incident = body["incidentId"].as_str().unwrap().to_owned();
        let revision = body["revision"].as_u64().unwrap();
        if self
            .incidents
            .get(&incident)
            .is_some_and(|held| *held >= revision)
        {
            return Ok(Verdict::Older);
        }
        if body["type"] == "resolved" {
            self.incidents.remove(&incident);
        } else {
            self.incidents.insert(incident, revision);
        }
        self.applied.push(id.clone());
        Ok(Verdict::Applied)
    }
}

// ----- contract ---------------------------------------------------------------

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn validator(name: &str) -> Validator {
    let mut registry = Registry::new();
    for directory in ["schemas/attention/v1", "schemas/remote-access/v2"] {
        for entry in fs::read_dir(root().join(directory)).unwrap() {
            let schema: Value =
                serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap();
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

fn assert_valid(validator: &Validator, value: &Value) {
    let errors: Vec<String> = validator
        .iter_errors(value)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:#?}\n{value:#}");
}

/// Content that must never leave the host in a webhook.
const FORBIDDEN: &[&str] = &[
    "/Users/",
    "/home/",
    "/tmp/",
    "claude.workspace_trust",
    "claude.login_required",
    "0011223344556677",
    "req-",
    "127.0.0.1",
    "whsec_",
];

/// Every body is a contract document with nothing else in it, and no
/// request carries the secret or captured content.
fn scan(server: &Server, secret: &str) {
    let event = validator("event");
    let snapshot = validator("snapshot");
    for request in server.received() {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert!(request.body.len() <= 16 * 1024);
        if body["gap"] == json!(true) {
            assert_valid(&snapshot, &body);
        } else {
            assert_valid(&event, &body);
            assert_eq!(
                request.headers["webhook-id"],
                body["eventId"].as_str().unwrap()
            );
        }
        let text = String::from_utf8_lossy(&request.body);
        for forbidden in FORBIDDEN {
            assert!(!text.contains(forbidden), "{forbidden} in {text}");
        }
        let key = secret.strip_prefix("whsec_").unwrap();
        for (name, value) in &request.headers {
            assert!(!value.contains(key), "secret in header {name}");
        }
        assert!(!text.contains(key));
    }
}

// ----- harness ----------------------------------------------------------------

fn evidence(key: &str, category: AttentionCategory, kind: AttentionKind) -> Evidence {
    Evidence {
        source: AttentionSource::Screen,
        key: key.to_owned(),
        category,
        kind,
        retry_at: None,
        rule: None,
        request_kind: None,
        agent: None,
        screen_hash: Some("0011223344556677".to_owned()),
    }
}

fn trust() -> Evidence {
    evidence(
        "claude.workspace_trust",
        AttentionCategory::NeedsInput,
        AttentionKind::WorkspaceTrust,
    )
}

fn sign_in() -> Evidence {
    evidence(
        "claude.login_required",
        AttentionCategory::SignInRequired,
        AttentionKind::SignIn,
    )
}

struct Harness {
    _temp: tempfile::TempDir,
    dir: PathBuf,
    clock: Arc<FakeClock>,
    attention: Attention,
    service: Service,
    seq: u64,
}

fn engine_config(bounds: Bounds) -> EngineConfig {
    EngineConfig {
        mode: WatchdogMode::On,
        bounds,
        ..EngineConfig::default()
    }
}

impl Harness {
    fn new() -> Self {
        Self::with_bounds(Bounds::default())
    }

    fn with_bounds(bounds: Bounds) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("attention");
        let clock = Arc::new(FakeClock::new(BASE));
        let engine = Engine::open(&dir, engine_config(bounds), clock.clone(), None).unwrap();
        let attention = Attention::new(engine);
        Self {
            _temp: temp,
            dir,
            clock,
            service: Service::new(attention.clone(), None),
            attention,
            seq: 0,
        }
    }

    /// Closes the engine and opens the store again, as an owner restart.
    fn restart(&mut self) {
        let engine = Engine::open(
            &self.dir,
            engine_config(Bounds::default()),
            self.clock.clone(),
            None,
        )
        .unwrap();
        self.attention = Attention::new(engine);
        self.service = Service::new(self.attention.clone(), None);
    }

    fn send(&mut self, session: &str, change: WatchChange) {
        self.seq += 1;
        let event = WatchEvent {
            seq: self.seq,
            session: session.to_owned(),
            at_unix_ms: self.clock.now_ms(),
            change,
        };
        self.attention.with(|engine| engine.apply(&event));
    }

    fn observe(&mut self, session: &str, evidence: Evidence) {
        self.send(session, WatchChange::Observed { evidence });
    }

    fn clear(&mut self, session: &str, evidence: &Evidence) {
        self.send(
            session,
            WatchChange::Cleared {
                source: evidence.source,
                key: evidence.key.clone(),
                reason: ClearReason::Gone,
            },
        );
    }

    /// One `updated` revision of every open incident of `session`.
    fn toggle_mute(&mut self, session: &str) {
        let muted = self
            .service
            .preferences()
            .muted_sessions
            .iter()
            .any(|known| known == session);
        self.service.mute_session(session, !muted).unwrap();
    }

    fn webhook(
        &self,
        server: &Server,
        change: impl FnOnce(&mut NewDestination),
    ) -> (String, String) {
        let mut new = NewDestination {
            kind: AttentionDestinationKind::Webhook,
            url: Some(server.url()),
            allow_local_testing: true,
            observe: true,
            all_sessions: true,
            sessions: Vec::new(),
            categories: DEFAULT_CATEGORIES.to_vec(),
            urgencies: vec![AttentionUrgency::ActionRequired, AttentionUrgency::Advisory],
            event_types: vec![
                AttentionEventType::Opened,
                AttentionEventType::Updated,
                AttentionEventType::Acknowledged,
                AttentionEventType::Resolved,
            ],
        };
        change(&mut new);
        let created = self.service.add_destination(&new).unwrap();
        (created.destination.destination_id, created.secret.unwrap())
    }

    fn worker(&self, id: &str) -> Worker {
        self.worker_with(id, DeliveryConfig::default(), Arc::new(Loopback))
    }

    fn worker_with(&self, id: &str, config: DeliveryConfig, resolver: Arc<dyn Resolver>) -> Worker {
        Worker::new(
            id,
            self.attention.clone(),
            self.clock.clone(),
            Arc::new(config),
            resolver,
        )
    }

    fn record(&self, id: &str) -> latch::attention::contract::AttentionDestination {
        self.attention
            .destinations()
            .into_iter()
            .find(|destination| destination.destination_id == id)
            .unwrap()
    }
}

/// Resolves every name to 127.0.0.1, or to what a test set.
#[derive(Default)]
struct Loopback;

impl Resolver for Loopback {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn std::future::Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>>
    {
        Box::pin(async move { Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))]) })
    }
}

struct Fixed(Vec<std::net::IpAddr>);

impl Resolver for Fixed {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn std::future::Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>>
    {
        let addresses = self.0.iter().map(|ip| SocketAddr::new(*ip, port)).collect();
        Box::pin(async move { Ok(addresses) })
    }
}

/// Steps until nothing more is due now.
async fn drain(worker: &mut Worker) -> Vec<Step> {
    let mut steps = Vec::new();
    for _ in 0..1000 {
        let step = worker.step().await;
        let done = !matches!(step, Step::Delivered(_));
        steps.push(step);
        if done {
            return steps;
        }
    }
    panic!("never settled: {steps:?}");
}

fn delivered(steps: &[Step]) -> usize {
    steps
        .iter()
        .filter(|step| matches!(step, Step::Delivered(_)))
        .count()
}

fn types(server: &Server) -> Vec<String> {
    server
        .bodies()
        .iter()
        .map(|body| body["type"].as_str().unwrap_or("snapshot").to_owned())
        .collect()
}

// ----- tests ------------------------------------------------------------------

#[tokio::test]
async fn each_destination_gets_exactly_what_its_filters_name_signed() {
    let mut harness = Harness::new();
    let all = Server::start(Behaviour::Status(204)).await;
    let only_b = Server::start(Behaviour::Status(200)).await;
    let only_resolved = Server::start(Behaviour::Status(200)).await;
    let (all_id, all_secret) = harness.webhook(&all, |new| {
        new.categories = vec![AttentionCategory::NeedsInput];
    });
    let (b_id, b_secret) = harness.webhook(&only_b, |new| {
        new.all_sessions = false;
        new.sessions = vec!["ses_b".to_owned()];
        new.event_types = vec![AttentionEventType::Opened];
    });
    let (resolved_id, _) = harness.webhook(&only_resolved, |new| {
        new.event_types = vec![AttentionEventType::Resolved];
        new.urgencies = vec![AttentionUrgency::Waiting];
    });

    harness.observe("ses_a", trust());
    harness.observe("ses_b", sign_in());
    harness.observe("ses_b", trust());
    for id in [&all_id, &b_id, &resolved_id] {
        drain(&mut harness.worker(id)).await;
    }
    harness.clear("ses_a", &trust());
    for id in [&all_id, &b_id, &resolved_id] {
        drain(&mut harness.worker(id)).await;
    }
    // Categories: no sign-in; sessions and all event types.
    assert_eq!(types(&all), ["opened", "opened", "resolved"]);
    assert!(all
        .bodies()
        .iter()
        .all(|body| body["category"] == "needs_input"));
    // Sessions and event types.
    assert_eq!(types(&only_b), ["opened", "opened"]);
    assert!(only_b
        .bodies()
        .iter()
        .all(|body| body["sessionRef"] == "ses_b"));
    // Urgency: these incidents are action_required, not waiting.
    assert!(only_resolved.received().is_empty());

    let now_s = harness.clock.now_ms() / 1000;
    for (server, secret) in [(&all, &all_secret), (&only_b, &b_secret)] {
        let mut receiver = Receiver::default();
        for request in server.received() {
            assert_eq!(
                receiver.accept(&request, secret, now_s),
                Ok(Verdict::Applied)
            );
            // A tampered body or another secret fails.
            let mut tampered = request.clone();
            tampered.body.push(b' ');
            assert!(Receiver::default()
                .accept(&tampered, secret, now_s)
                .is_err());
            assert!(Receiver::default()
                .accept(&request, "whsec_b3RoZXIta2V5LW90aGVyLWtleQ==", now_s)
                .is_err());
            // A replay outside the tolerance is refused.
            assert!(Receiver::default()
                .accept(&request, secret, now_s + 301)
                .is_err());
        }
        scan(server, secret);
    }
    let record = harness.record(&all_id);
    assert_eq!(record.state, AttentionDestinationState::Active);
    assert_eq!(record.failure_count, 0);
    assert_eq!(
        record.last_delivery.unwrap().event_id,
        all.bodies().last().unwrap()["eventId"].as_str().unwrap()
    );
    // The secret lives only in the owner-only delivery file.
    let state = fs::read_to_string(harness.dir.join("state.json")).unwrap();
    assert!(!state.contains(all_secret.strip_prefix("whsec_").unwrap()));
    assert!(!state.contains("127.0.0.1"));
}

#[tokio::test]
async fn a_retry_repeats_the_event_id_and_the_receiver_applies_it_once() {
    let mut harness = Harness::new();
    let server = Server::start(Behaviour::Slow(Duration::from_secs(3), 200)).await;
    let (id, secret) = harness.webhook(&server, |_| {});
    harness.observe("ses_a", trust());
    let mut worker = harness.worker_with(
        &id,
        DeliveryConfig {
            send_timeout: Duration::from_millis(500),
            ..DeliveryConfig::default()
        },
        Arc::new(Loopback),
    );
    // The receiver got it but answered too late: the sender cannot know.
    assert!(matches!(
        worker.step().await,
        Step::Failed(AttentionDeliveryFailure::Timeout, _)
    ));
    server.set(Behaviour::Status(200));
    harness.clock.advance(1_000);
    assert!(matches!(worker.step().await, Step::Delivered(_)));
    let requests = server.received();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].headers["webhook-id"],
        requests[1].headers["webhook-id"]
    );
    let now_s = harness.clock.now_ms() / 1000;
    let mut receiver = Receiver::default();
    assert_eq!(
        receiver.accept(&requests[0], &secret, now_s),
        Ok(Verdict::Applied)
    );
    assert_eq!(
        receiver.accept(&requests[1], &secret, now_s),
        Ok(Verdict::Duplicate)
    );
    assert_eq!(receiver.applied.len(), 1);

    // Out of order: a later revision arrives, then an older one is replayed
    // under another id; the receiver keeps the newer.
    harness.toggle_mute("ses_a");
    drain(&mut worker).await;
    let requests = server.received();
    let updated = requests.last().unwrap();
    assert_eq!(
        receiver.accept(updated, &secret, now_s),
        Ok(Verdict::Applied)
    );
    let mut replayed = requests[0].clone();
    replayed
        .headers
        .insert("webhook-id".into(), "evt_replayed".into());
    let id = "evt_replayed";
    let ts = replayed.headers["webhook-timestamp"].clone();
    let key = base64::engine::general_purpose::STANDARD
        .decode(secret.strip_prefix("whsec_").unwrap())
        .unwrap();
    let mut signed = format!("{id}.{ts}.").into_bytes();
    signed.extend_from_slice(&replayed.body);
    replayed.headers.insert(
        "webhook-signature".into(),
        format!(
            "v1,{}",
            base64::engine::general_purpose::STANDARD.encode(hmac_sha256(&key, &signed))
        ),
    );
    assert_eq!(
        receiver.accept(&replayed, &secret, now_s),
        Ok(Verdict::Older)
    );

    // After the cursor moved, nothing is sent again.
    assert_eq!(drain(&mut worker).await, vec![Step::Idle]);
    assert_eq!(server.received().len(), 3);
}

#[tokio::test]
async fn an_outage_follows_the_backoff_schedule_then_marks_failing_and_recovers() {
    let mut harness = Harness::new();
    let server = Server::start(Behaviour::Status(500)).await;
    let (id, _) = harness.webhook(&server, |_| {});
    harness.observe("ses_a", trust());
    let mut worker = harness.worker(&id);
    let mut waits = Vec::new();
    for attempt in 1..=20u64 {
        let now = harness.clock.now_ms();
        let Step::Failed(class, next) = worker.step().await else {
            panic!("attempt {attempt} did not fail");
        };
        assert_eq!(class, AttentionDeliveryFailure::Rejected);
        waits.push((next - now) / 1000);
        // Nothing is sent before it is due.
        assert_eq!(worker.step().await, Step::WaitUntil(next));
        let record = harness.record(&id);
        assert_eq!(record.failure_count, attempt);
        let expected = if attempt < 20 {
            AttentionDestinationState::Active
        } else {
            AttentionDestinationState::Failing
        };
        assert_eq!(record.state, expected, "after attempt {attempt}");
        harness.clock.set(next);
    }
    let mut schedule = vec![1, 5, 30, 120];
    schedule.extend([600; 16]);
    assert_eq!(waits, schedule);
    assert_eq!(server.received().len(), 20);
    let record = harness.record(&id);
    let last = record.last_delivery.unwrap();
    assert_eq!(last.failure, Some(AttentionDeliveryFailure::Rejected));
    let shown = harness.service.show_destination(&id).unwrap();
    assert!(shown.next_attempt_at.is_some());
    assert!(shown.endpoint.unwrap().starts_with("http://127.0.0.1:"));

    // Failing destinations keep being retried every 10 minutes.
    assert!(matches!(worker.step().await, Step::Failed(..)));
    assert_eq!(
        harness.record(&id).state,
        AttentionDestinationState::Failing
    );
    // A person resuming it retries at once, not at the end of the wait.
    server.set(Behaviour::Status(200));
    harness
        .service
        .set_destination_state(&id, AttentionDestinationState::Active)
        .unwrap();
    assert!(matches!(worker.step().await, Step::Delivered(_)));
    let record = harness.record(&id);
    assert_eq!(record.state, AttentionDestinationState::Active);
    assert_eq!(record.failure_count, 0);
}

#[tokio::test]
async fn a_day_of_failures_marks_failing_before_twenty_attempts() {
    let mut harness = Harness::new();
    let server = Server::start(Behaviour::Status(503)).await;
    let (id, _) = harness.webhook(&server, |_| {});
    harness.observe("ses_a", trust());
    let mut worker = harness.worker(&id);
    assert!(matches!(worker.step().await, Step::Failed(..)));
    harness.clock.advance(24 * 3_600_000);
    assert!(matches!(worker.step().await, Step::Failed(..)));
    let record = harness.record(&id);
    assert_eq!(record.failure_count, 2);
    assert_eq!(record.state, AttentionDestinationState::Failing);
}

#[tokio::test]
async fn an_owner_restart_resumes_from_the_cursor_and_the_retry_schedule() {
    let mut harness = Harness::new();
    let server = Server::start(Behaviour::Status(500)).await;
    let (id, secret) = harness.webhook(&server, |_| {});
    harness.observe("ses_a", trust());
    harness.observe("ses_b", trust());
    {
        let mut worker = harness.worker(&id);
        assert!(matches!(worker.step().await, Step::Failed(..)));
        harness.clock.advance(1_000);
        assert!(matches!(worker.step().await, Step::Failed(..)));
    }
    harness.restart();
    let mut worker = harness.worker(&id);
    assert_eq!(worker.progress().attempts, 2);
    assert!(matches!(worker.step().await, Step::WaitUntil(_)));
    server.set(Behaviour::Status(200));
    harness.clock.advance(5_000);
    let steps = drain(&mut worker).await;
    assert_eq!(delivered(&steps), 2);
    let bodies = server.bodies();
    let sessions: Vec<&str> = bodies[2..]
        .iter()
        .map(|body| body["sessionRef"].as_str().unwrap())
        .collect();
    assert_eq!(sessions, ["ses_a", "ses_b"]);
    assert_eq!(bodies[0]["eventId"], bodies[2]["eventId"]);
    scan(&server, &secret);
    // A further restart sends nothing again.
    harness.restart();
    assert_eq!(drain(&mut harness.worker(&id)).await, vec![Step::Idle]);
    assert_eq!(server.received().len(), 4);
}

#[tokio::test]
async fn an_incident_that_resolves_before_the_retry_is_never_sent_stale() {
    // Never told: opened and resolved are both dropped.
    let mut harness = Harness::new();
    let server = Server::start(Behaviour::Status(500)).await;
    let (id, _) = harness.webhook(&server, |_| {});
    harness.observe("ses_a", trust());
    let mut worker = harness.worker(&id);
    assert!(matches!(worker.step().await, Step::Failed(..)));
    harness.clear("ses_a", &trust());
    server.set(Behaviour::Status(200));
    harness.clock.advance(1_000);
    assert_eq!(drain(&mut worker).await, vec![Step::Idle]);
    assert_eq!(types(&server), ["opened"], "only the failed attempt");
    assert_eq!(
        harness.attention.outbox_cursor(&id),
        Some(harness.attention.stats().as_of),
        "the cursor moved past the dropped events"
    );

    // Told: the pending update is replaced by one resolved.
    let mut harness = Harness::new();
    let server = Server::start(Behaviour::Status(200)).await;
    let (id, _) = harness.webhook(&server, |_| {});
    harness.observe("ses_a", trust());
    let mut worker = harness.worker(&id);
    assert_eq!(delivered(&drain(&mut worker).await), 1);
    server.set(Behaviour::Status(500));
    harness.toggle_mute("ses_a");
    assert!(matches!(worker.step().await, Step::Failed(..)));
    harness.clear("ses_a", &trust());
    server.set(Behaviour::Status(200));
    harness.clock.advance(1_000);
    assert_eq!(delivered(&drain(&mut worker).await), 1);
    assert_eq!(types(&server), ["opened", "updated", "resolved"]);
}

#[tokio::test]
async fn revoking_with_events_queued_sends_nothing_more_and_deletes_the_secret() {
    let mut harness = Harness::new();
    let server = Server::start(Behaviour::Status(500)).await;
    let (id, _) = harness.webhook(&server, |_| {});
    for session in ["ses_a", "ses_b", "ses_c"] {
        harness.observe(session, trust());
    }
    let mut worker = harness.worker(&id);
    assert!(matches!(worker.step().await, Step::Failed(..)));
    let delivery_file = harness.dir.join(format!("delivery/{id}.webhook.json"));
    assert!(delivery_file.exists());
    harness
        .service
        .set_destination_state(&id, AttentionDestinationState::Revoked)
        .unwrap();
    server.set(Behaviour::Status(200));
    harness.clock.advance(3_600_000);
    assert_eq!(worker.step().await, Step::Stopped);
    assert_eq!(server.received().len(), 1);
    assert!(!delivery_file.exists());
    assert!(!harness.dir.join(format!("outbox/{id}.json")).exists());
    assert!(!harness
        .dir
        .join(format!("delivery/{id}.progress.json"))
        .exists());
    let error = harness.service.test_destination(&id).await.unwrap_err();
    assert_eq!(error.code(), "destination_revoked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_or_failing_destination_delays_neither_another_nor_the_detector() {
    let mut harness = Harness::new();
    let hanging = Server::start(Behaviour::Hang).await;
    let failing = Server::start(Behaviour::Status(500)).await;
    let healthy = Server::start(Behaviour::Status(200)).await;
    let (hanging_id, _) = harness.webhook(&hanging, |_| {});
    let (failing_id, _) = harness.webhook(&failing, |_| {});
    harness.webhook(&healthy, |_| {});
    // Real time here: the tasks run as they do in the owner.
    let running = delivery::start_with(
        harness.attention.clone(),
        Arc::new(SystemClock),
        DeliveryConfig {
            send_timeout: Duration::from_secs(30),
            idle_poll: Duration::from_millis(50),
            ..DeliveryConfig::default()
        },
        Arc::new(Loopback),
    );
    let handle = running.handle();
    handle.changed();
    assert_eq!(handle.running().len(), 3);

    harness.observe("ses_a", trust());
    let wait = |server: &Server, count: usize| {
        let server = server.clone();
        async move {
            let deadline = Instant::now() + Duration::from_secs(5);
            while server.received().len() < count {
                assert!(Instant::now() < deadline, "not delivered in time");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    wait(&healthy, 1).await;
    wait(&hanging, 1).await;
    wait(&failing, 1).await;
    // The hanging request is still open; the detector writes on unhindered.
    let started = Instant::now();
    harness.observe("ses_b", trust());
    harness.observe("ses_c", sign_in());
    assert!(started.elapsed() < Duration::from_millis(500));
    wait(&healthy, 3).await;
    assert_eq!(hanging.received().len(), 1, "still waiting on its first");

    // Pause ends the hanging task at once; revoke the failing one.
    harness
        .service
        .clone()
        .with_delivery(handle.clone())
        .set_destination_state(&hanging_id, AttentionDestinationState::Paused)
        .unwrap();
    harness
        .service
        .clone()
        .with_delivery(handle.clone())
        .set_destination_state(&failing_id, AttentionDestinationState::Revoked)
        .unwrap();
    assert_eq!(handle.running().len(), 1);
    drop(running);
}

#[tokio::test]
async fn the_rate_is_sixty_a_minute_and_waiting_updates_coalesce() {
    let mut harness = Harness::new();
    let server = Server::start(Behaviour::Status(200)).await;
    let (id, _) = harness.webhook(&server, |_| {});
    for index in 0..70 {
        harness.observe(&format!("ses_r{index}"), trust());
    }
    let mut worker = harness.worker(&id);
    let steps = drain(&mut worker).await;
    assert_eq!(delivered(&steps), 60);
    assert_eq!(steps.last(), Some(&Step::WaitUntil(BASE + 60_000)));
    harness.clock.advance(60_000);
    assert_eq!(delivered(&drain(&mut worker).await), 10);

    // Five updates of one incident while it waits: only the latest goes.
    harness.observe("ses_c", trust());
    harness.clock.advance(60_000);
    assert_eq!(delivered(&drain(&mut worker).await), 1);
    for _ in 0..5 {
        harness.toggle_mute("ses_c");
    }
    let before = server.received().len();
    assert_eq!(delivered(&drain(&mut worker).await), 1);
    let bodies = server.bodies();
    assert_eq!(bodies.len(), before + 1);
    let last = bodies.last().unwrap();
    assert_eq!(last["type"], "updated");
    assert_eq!(last["revision"], 6);
}

#[tokio::test]
async fn clear_all_with_events_queued_sends_a_snapshot_instead() {
    let mut harness = Harness::new();
    let server = Server::start(Behaviour::Status(500)).await;
    let (id, secret) = harness.webhook(&server, |_| {});
    harness.observe("ses_a", trust());
    harness.observe("ses_b", trust());
    let mut worker = harness.worker(&id);
    assert!(matches!(worker.step().await, Step::Failed(..)));
    harness.service.clear(AttentionClearScope::All).unwrap();
    server.set(Behaviour::Status(200));
    harness.clock.advance(1_000);
    assert_eq!(delivered(&drain(&mut worker).await), 1);
    let bodies = server.bodies();
    let snapshot = bodies.last().unwrap();
    assert_eq!(snapshot["gap"], true);
    assert_eq!(snapshot["gapReason"], "epoch_changed");
    assert_eq!(snapshot["snapshot"]["incidents"], json!([]));
    // Delivery resumes in the new epoch.
    harness.observe("ses_c", trust());
    assert_eq!(delivered(&drain(&mut worker).await), 1);
    assert_eq!(server.bodies().last().unwrap()["sessionRef"], "ses_c");
    scan(&server, &secret);
}

#[tokio::test]
async fn a_cursor_pruned_away_gets_a_filtered_snapshot() {
    let mut harness = Harness::with_bounds(Bounds {
        max_journal: 5,
        ..Bounds::default()
    });
    let server = Server::start(Behaviour::Status(200)).await;
    let (id, secret) = harness.webhook(&server, |new| {
        new.categories = vec![AttentionCategory::SignInRequired];
    });
    harness
        .service
        .set_destination_state(&id, AttentionDestinationState::Paused)
        .unwrap();
    for index in 0..6 {
        harness.observe(&format!("ses_p{index}"), trust());
    }
    harness.observe("ses_s", sign_in());
    harness.attention.with(|engine| engine.prune()).unwrap();
    harness
        .service
        .set_destination_state(&id, AttentionDestinationState::Active)
        .unwrap();
    let mut worker = harness.worker(&id);
    assert_eq!(delivered(&drain(&mut worker).await), 1);
    let snapshot = &server.bodies()[0];
    assert_eq!(snapshot["gapReason"], "cursor_expired");
    let incidents = snapshot["snapshot"]["incidents"].as_array().unwrap();
    assert_eq!(incidents.len(), 1, "filtered to its category");
    assert_eq!(incidents[0]["sessionRef"], "ses_s");
    scan(&server, &secret);
    // What the snapshot told is not told again.
    harness.toggle_mute("ses_s");
    assert_eq!(delivered(&drain(&mut worker).await), 1);
    assert_eq!(server.bodies()[1]["type"], "updated");
}

#[tokio::test]
async fn an_mcp_events_destination_without_a_subscription_gets_nothing() {
    let mut harness = Harness::new();
    let created = harness
        .service
        .add_mcp_destination(true, false, true, &[])
        .unwrap();
    let id = created.destination.destination_id;
    // Even with filters that would match.
    let mut record = harness.record(&id);
    record.filters.categories = DEFAULT_CATEGORIES.to_vec();
    record.filters.urgencies = vec![AttentionUrgency::ActionRequired];
    record.filters.event_types = vec![AttentionEventType::Opened];
    harness.attention.put_destination(record).unwrap();
    harness.observe("ses_a", trust());
    assert_eq!(harness.worker(&id).step().await, Step::Stopped);
    let running = delivery::start_with(
        harness.attention.clone(),
        Arc::new(SystemClock),
        DeliveryConfig::default(),
        Arc::new(Loopback),
    );
    running.handle().changed();
    assert!(running.handle().running().is_empty());
    assert_eq!(harness.attention.outbox_cursor(&id), None);
    let error = harness.service.test_destination(&id).await.unwrap_err();
    assert_eq!(error.code(), "invalid_request");
}

#[tokio::test]
async fn shadow_mode_delivers_nothing_until_the_watchdog_is_on() {
    let temp = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(BASE));
    let engine = Engine::open(
        temp.path(),
        EngineConfig {
            mode: WatchdogMode::Shadow,
            ..EngineConfig::default()
        },
        clock.clone(),
        None,
    )
    .unwrap();
    let attention = Attention::new(engine);
    let service = Service::new(attention.clone(), None);
    let server = Server::start(Behaviour::Status(200)).await;
    let created = service
        .add_destination(&NewDestination {
            kind: AttentionDestinationKind::Webhook,
            url: Some(server.url()),
            allow_local_testing: true,
            observe: true,
            all_sessions: true,
            sessions: Vec::new(),
            categories: DEFAULT_CATEGORIES.to_vec(),
            urgencies: vec![AttentionUrgency::ActionRequired],
            event_types: vec![AttentionEventType::Opened],
        })
        .unwrap();
    attention.with(|engine| {
        engine.apply(&WatchEvent {
            seq: 1,
            session: "ses_a".to_owned(),
            at_unix_ms: BASE,
            change: WatchChange::Observed { evidence: trust() },
        })
    });
    let mut worker = Worker::new(
        &created.destination.destination_id,
        attention,
        clock,
        Arc::new(DeliveryConfig::default()),
        Arc::new(Loopback),
    );
    assert_eq!(worker.step().await, Step::Idle);
    assert!(server.received().is_empty());
}

#[tokio::test]
async fn webhook_targets_follow_the_address_and_scheme_rules() {
    let mut harness = Harness::new();
    let add = |url: &str, local: bool| {
        harness.service.add_destination(&NewDestination {
            kind: AttentionDestinationKind::Webhook,
            url: Some(url.to_owned()),
            allow_local_testing: local,
            observe: true,
            all_sessions: true,
            sessions: Vec::new(),
            categories: DEFAULT_CATEGORIES.to_vec(),
            urgencies: vec![AttentionUrgency::ActionRequired],
            event_types: vec![AttentionEventType::Opened],
        })
    };
    for (url, local) in [
        ("http://hooks.example.com/x", false),
        ("https://127.0.0.1/x", false),
        ("https://localhost/x", false),
        ("https://10.0.0.2/x", false),
        ("https://[::1]/x", false),
        ("https://169.254.169.254/latest", true),
        ("https://[fe80::1]/x", true),
        ("https://user:pw@hooks.example.com/x", false),
        ("http://93.184.216.34/x", true),
        ("file:///etc/passwd", true),
    ] {
        let error = add(url, local).unwrap_err();
        assert_eq!(error.code(), "invalid_request", "{url}");
    }
    assert!(
        harness.attention.destinations().is_empty(),
        "nothing created"
    );
    let error = harness
        .service
        .add_destination(&NewDestination {
            kind: AttentionDestinationKind::Webhook,
            url: Some("https://hooks.example.com/x".to_owned()),
            allow_local_testing: false,
            observe: false,
            all_sessions: true,
            sessions: Vec::new(),
            categories: DEFAULT_CATEGORIES.to_vec(),
            urgencies: vec![AttentionUrgency::ActionRequired],
            event_types: vec![AttentionEventType::Opened],
        })
        .unwrap_err();
    assert_eq!(
        error.code(),
        "invalid_request",
        "no sharing without --observe"
    );
    let created = add("https://hooks.example.com/latch?token=abc", false).unwrap();
    let id = created.destination.destination_id;
    assert_eq!(
        created.endpoint.as_deref(),
        Some("https://hooks.example.com/latch?…")
    );
    harness.observe("ses_a", trust());

    // The name resolves somewhere forbidden: refused before connecting.
    for ips in [
        vec!["169.254.169.254".parse().unwrap()],
        vec!["127.0.0.1".parse().unwrap()],
        vec![
            "93.184.216.34".parse().unwrap(),
            "10.0.0.1".parse().unwrap(),
        ],
        vec!["::ffff:127.0.0.1".parse().unwrap()],
    ] {
        let mut worker =
            harness.worker_with(&id, DeliveryConfig::default(), Arc::new(Fixed(ips.clone())));
        let step = worker.step().await;
        assert!(
            matches!(
                step,
                Step::Failed(AttentionDeliveryFailure::ConnectionFailed, _)
            ),
            "{ips:?}: {step:?}"
        );
        harness.clock.advance(3_600_000);
    }

    // With the flag, a name is pinned to the address the resolver gave:
    // hooks.test exists nowhere, yet the fake server gets the request.
    let server = Server::start(Behaviour::Status(200)).await;
    let target = Server::start(Behaviour::Status(200)).await;
    let (pinned, _) = harness.webhook(&server, |new| {
        new.url = Some(format!("http://hooks.test:{}/hook", server.port));
    });
    harness.observe("ses_b", trust());
    assert!(matches!(
        harness.worker(&pinned).step().await,
        Step::Delivered(_)
    ));
    assert_eq!(server.received().len(), 1);

    // Redirects are not followed.
    let (redirected, _) = harness.webhook(&server, |_| {});
    server.set(Behaviour::Redirect(target.url()));
    harness.observe("ses_c", trust());
    let step = harness.worker(&redirected).step().await;
    assert!(
        matches!(step, Step::Failed(AttentionDeliveryFailure::Rejected, _)),
        "{step:?}"
    );
    assert!(target.received().is_empty());
}

#[tokio::test]
async fn a_local_stream_reads_its_filtered_events_from_its_own_cursor() {
    let mut harness = Harness::new();
    let created = harness
        .service
        .add_destination(&NewDestination {
            kind: AttentionDestinationKind::LocalStream,
            url: None,
            allow_local_testing: false,
            observe: true,
            all_sessions: false,
            sessions: vec!["ses_a".to_owned()],
            categories: DEFAULT_CATEGORIES.to_vec(),
            urgencies: vec![AttentionUrgency::ActionRequired],
            event_types: vec![AttentionEventType::Opened, AttentionEventType::Resolved],
        })
        .unwrap();
    assert!(created.secret.is_none());
    let id = created.destination.destination_id;
    harness.observe("ses_a", trust());
    harness.observe("ses_b", trust());
    harness.clear("ses_a", &trust());
    let page = harness.service.stream_read(&id, None, None).unwrap();
    let AttentionEventsResponse::EventsPage(events) = page.response else {
        panic!("expected events");
    };
    let kinds: Vec<_> = events.events.iter().map(|event| event.event_type).collect();
    assert_eq!(
        kinds,
        [AttentionEventType::Opened, AttentionEventType::Resolved]
    );
    assert!(events
        .events
        .iter()
        .all(|event| event.session_ref == "ses_a"));
    // Not acknowledged: the same page again.
    let again = harness.service.stream_read(&id, None, None).unwrap();
    assert!(
        matches!(&again.response, AttentionEventsResponse::EventsPage(p) if p.events.len() == 2)
    );
    // Acknowledged: nothing new.
    let after = harness
        .service
        .stream_read(&id, Some(&events.cursor), None)
        .unwrap();
    assert!(
        matches!(&after.response, AttentionEventsResponse::EventsPage(p) if p.events.is_empty())
    );
    // A test event comes first, once.
    let tested = harness.service.test_destination(&id).await.unwrap();
    assert_eq!(tested.outcome, "queued");
    let page = harness.service.stream_read(&id, None, None).unwrap();
    assert_eq!(page.test.as_ref().unwrap().synthetic, Some(true));
    assert_valid(
        &validator("event"),
        &serde_json::to_value(page.test.unwrap()).unwrap(),
    );
    assert!(harness
        .service
        .stream_read(&id, None, None)
        .unwrap()
        .test
        .is_none());
    // Clear: the reader resyncs from a snapshot.
    harness.service.clear(AttentionClearScope::All).unwrap();
    let page = harness.service.stream_read(&id, None, None).unwrap();
    assert!(matches!(
        page.response,
        AttentionEventsResponse::GapSnapshot(_)
    ));
    // Paused and revoked readers are refused at once.
    harness
        .service
        .set_destination_state(&id, AttentionDestinationState::Paused)
        .unwrap();
    assert_eq!(
        harness
            .service
            .stream_read(&id, None, None)
            .unwrap_err()
            .code(),
        "destination_paused"
    );
    harness
        .service
        .set_destination_state(&id, AttentionDestinationState::Revoked)
        .unwrap();
    assert_eq!(
        harness
            .service
            .stream_read(&id, None, None)
            .unwrap_err()
            .code(),
        "destination_revoked"
    );
}

// ----- the CLI ------------------------------------------------------------------

fn latch(home: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_latch"))
        .env("LATCH_HOME", home)
        .env("LATCHD_SOCKET_DIR", home.join("s"))
        .arg("attention")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let value = text
        .lines()
        .last()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| json!({ "raw": line })))
        .unwrap_or(Value::Null);
    (output.status.code().unwrap_or(-1), value)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cli_adds_tests_shows_and_revokes_a_webhook() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().to_owned();
    fs::create_dir_all(home.join("sessions")).unwrap();
    let server = Server::start(Behaviour::Status(200)).await;
    let url = server.url();
    let run = |args: Vec<String>| {
        let home = home.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                latch(&home, &args)
            })
            .await
            .unwrap()
        }
    };
    let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();

    let (code, refused) = run(args(&[
        "destinations",
        "add",
        "--kind",
        "webhook",
        "--url",
        &url,
        "--observe",
        "--all-sessions",
    ]))
    .await;
    assert_eq!(code, 1, "{refused}");
    assert_eq!(refused["error"]["code"], "invalid_request");

    let (code, created) = run(args(&[
        "destinations",
        "add",
        "--kind",
        "webhook",
        "--url",
        &url,
        "--allow-local-testing",
        "--observe",
        "--all-sessions",
        "--category",
        "needs_input",
    ]))
    .await;
    assert_eq!(code, 0, "{created}");
    assert_eq!(created["schema"], "latch.attention.destination-created/1");
    assert_valid(&validator("destination"), &created["destination"]);
    assert_eq!(
        created["destination"]["filters"]["urgencies"],
        json!(["action_required", "advisory"])
    );
    let id = created["destination"]["destinationId"]
        .as_str()
        .unwrap()
        .to_owned();
    let secret = created["secret"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("whsec_"));
    let key = secret.strip_prefix("whsec_").unwrap().to_owned();
    let file = home.join(format!("attention/delivery/{id}.webhook.json"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let (code, shown) = run(args(&["destinations", "show", &id])).await;
    assert_eq!(code, 0, "{shown}");
    assert_eq!(shown["schema"], "latch.attention.destination/1");
    assert_valid(&validator("destination"), &shown["destination"]);
    assert!(
        !shown.to_string().contains(&key),
        "the secret is never shown again"
    );
    assert_eq!(shown["endpoint"], url.as_str());
    let (_, listed) = run(args(&["destinations", "list"])).await;
    assert!(!listed.to_string().contains(&key));

    let (code, tested) = run(args(&["destinations", "test", &id])).await;
    assert_eq!(code, 0, "{tested}");
    assert_eq!(tested["schema"], "latch.attention.destination-test/1");
    assert_eq!(tested["outcome"], "accepted");
    assert_eq!(tested["stage"], "transport_accepted");
    let requests = server.received();
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["synthetic"], true);
    assert_valid(&validator("event"), &body);
    let now_s = SystemClock.now_ms() / 1000;
    assert_eq!(
        Receiver::default().accept(&requests[0], &secret, now_s),
        Ok(Verdict::Applied)
    );

    server.set(Behaviour::Status(401));
    let (code, failed) = run(args(&["destinations", "test", &id])).await;
    assert_eq!(code, 1);
    assert_eq!(failed["error"]["code"], "delivery_failed");

    let (code, revoked) = run(args(&["destinations", "revoke", &id])).await;
    assert_eq!(code, 0, "{revoked}");
    assert_eq!(revoked["destination"]["state"], "revoked");
    assert!(!file.exists());
    let (code, again) = run(args(&["destinations", "test", &id])).await;
    assert_eq!(code, 1);
    assert_eq!(again["error"]["code"], "destination_revoked");

    let (code, stream) = run(args(&[
        "destinations",
        "add",
        "--kind",
        "local_stream",
        "--observe",
        "--all-sessions",
    ]))
    .await;
    assert_eq!(code, 0, "{stream}");
    assert!(stream.get("secret").is_none());
    let stream_id = stream["destination"]["destinationId"]
        .as_str()
        .unwrap()
        .to_owned();
    run(args(&["destinations", "test", &stream_id])).await;
    let (code, read) = run(args(&[
        "watch",
        "--destination",
        &stream_id,
        "--timeout",
        "1",
    ]))
    .await;
    assert_eq!(code, 0, "{read}");
    assert_eq!(read["synthetic"], true);

    let (code, manage) = run(args(&[
        "destinations",
        "add",
        "--kind",
        "webhook",
        "--url",
        &url,
        "--allow-local-testing",
        "--observe",
        "--manage",
        "--all-sessions",
    ]))
    .await;
    assert_eq!(code, 2, "{manage}");
}
