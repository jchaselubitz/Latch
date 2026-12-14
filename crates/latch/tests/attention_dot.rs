//! The Dot adapter (objective W13): MCP Events on the Latch MCP server,
//! delivered through the durable delivery engine.
//!
//! Covered: `events/list` and the `events` capability; `events/subscribe`
//! with the signed single-use challenge (and nothing stored when it fails);
//! grants, state and the tunnel principal's callback rule; each matching
//! event delivered once, in the MCP Events envelope, across an owner
//! restart; filters and the subscription argument; refresh; a lapsed
//! subscription; unsubscribe; `410` and `413`; pause and revoke with events
//! queued; a slow assistant endpoint beside a healthy webhook; `destinations
//! test`; signature checks by an independent receiver; the token-less tunnel
//! mode of the loopback endpoint; and scans for the secret.
//!
//! The assistant here is a fake HTTP server on 127.0.0.1 that speaks the
//! request and response shapes W2 recorded on the wire
//! (`docs/experiments/assistant-delivery/RESULTS.md` §4). Nothing leaves the
//! machine: callbacks are loopback, reached only because the test service
//! is built with `allow_local_mcp_callbacks_for_testing`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use jsonschema::{Registry, Validator};
use latch::attention::contract::{
    AttentionCategory, AttentionDestinationKind, AttentionDestinationState, AttentionEventType,
    AttentionKind, AttentionSource, AttentionUrgency,
};
use latch::attention::delivery::files::SubscriptionStatus;
use latch::attention::delivery::webhook::Resolver;
use latch::attention::delivery::{self, DeliveryConfig, Step, Worker};
use latch::attention::{
    Attention, Bounds, Clock, Engine, EngineConfig, FakeClock, SystemClock, WatchdogMode,
};
use latch::cli::attention::destinations::{NewDestination, DEFAULT_CATEGORIES};
use latch::cli::attention::mcp::{http, Server as McpServer, ServiceBackend, Session};
use latch::cli::attention::service::Service;
use latch::watchdog::{ClearReason, Evidence, WatchChange, WatchEvent};
use serde_json::{json, Value};
use sha2::Digest as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 2026-12-14T16:00:00Z.
const BASE: u64 = 1_797_264_000_000;
const DAY: u64 = 24 * 3600 * 1000;

// ----- a fake assistant callback ---------------------------------------------

#[derive(Debug, Clone)]
struct Received {
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Received {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn is_verification(&self) -> bool {
        self.json()["type"] == "verification"
    }
}

/// How the fake answers the verification challenge.
#[derive(Debug, Clone, Copy)]
enum Challenge {
    Echo,
    WrongEcho,
    Status(u16),
}

/// How it answers an event.
#[derive(Debug, Clone)]
enum Events {
    Status(u16),
    Hang,
}

#[derive(Clone)]
struct Assistant {
    port: u16,
    received: Arc<Mutex<Vec<Received>>>,
    challenge: Arc<Mutex<Challenge>>,
    events: Arc<Mutex<Events>>,
}

impl Assistant {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let assistant = Self {
            port: listener.local_addr().unwrap().port(),
            received: Arc::default(),
            challenge: Arc::new(Mutex::new(Challenge::Echo)),
            events: Arc::new(Mutex::new(Events::Status(200))),
        };
        let serving = assistant.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    continue;
                };
                let serving = serving.clone();
                tokio::spawn(async move { serving.answer(stream).await });
            }
        });
        assistant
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
        let request = Received {
            headers,
            body: buffer[head_end..].to_vec(),
        };
        self.received.lock().unwrap().push(request.clone());
        let (status, body) = if request.is_verification() {
            match *self.challenge.lock().unwrap() {
                Challenge::Echo => (
                    200,
                    json!({ "challenge": request.json()["challenge"] }).to_string(),
                ),
                Challenge::WrongEcho => (200, json!({ "challenge": "something else" }).to_string()),
                Challenge::Status(status) => (status, String::new()),
            }
        } else {
            let events = self.events.lock().unwrap().clone();
            match events {
                Events::Status(status) => (status, String::new()),
                Events::Hang => {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                    return;
                }
            }
        };
        let response = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/callback/opaque", self.port)
    }

    fn set_challenge(&self, challenge: Challenge) {
        *self.challenge.lock().unwrap() = challenge;
    }

    fn set_events(&self, events: Events) {
        *self.events.lock().unwrap() = events;
    }

    fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    fn verifications(&self) -> Vec<Received> {
        self.received()
            .into_iter()
            .filter(Received::is_verification)
            .collect()
    }

    fn deliveries(&self) -> Vec<Received> {
        self.received()
            .into_iter()
            .filter(|request| !request.is_verification())
            .collect()
    }

    fn types(&self) -> Vec<String> {
        self.deliveries()
            .iter()
            .map(|request| {
                request.json()["data"]["type"]
                    .as_str()
                    .unwrap_or("snapshot")
                    .to_owned()
            })
            .collect()
    }
}

// ----- an independent receiver -----------------------------------------------

/// HMAC-SHA256 written from RFC 2104 over `sha2`, apart from the `hmac`
/// crate the sender uses.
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

/// What OpenAI's side does with a delivery, as far as W2 observed: verify
/// the Standard Webhooks signature and drop an `eventId` it has seen.
#[derive(Default)]
struct Receiver {
    seen: HashSet<String>,
    applied: Vec<String>,
}

impl Receiver {
    fn accept(&mut self, request: &Received, secret: &str, subscription: &str) -> bool {
        let id = &request.headers["webhook-id"];
        let timestamp = &request.headers["webhook-timestamp"];
        let key = base64::engine::general_purpose::STANDARD
            .decode(secret.strip_prefix("whsec_").unwrap())
            .unwrap();
        let mut signed = format!("{id}.{timestamp}.").into_bytes();
        signed.extend_from_slice(&request.body);
        let expected = format!(
            "v1,{}",
            base64::engine::general_purpose::STANDARD.encode(hmac_sha256(&key, &signed))
        );
        assert_eq!(request.headers["webhook-signature"], expected, "signature");
        assert_eq!(
            request.headers["x-mcp-subscription-id"], subscription,
            "subscription header"
        );
        if !self.seen.insert(id.clone()) {
            return false;
        }
        self.applied.push(id.clone());
        true
    }
}

// ----- contract ----------------------------------------------------------------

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

/// Every delivery is an MCP Events envelope around a contract document and
/// nothing else, its `webhook-id` is the event id, and nothing carries the
/// secret or captured content.
fn scan(assistant: &Assistant, secret: &str) {
    let event = validator("event");
    let snapshot = validator("snapshot");
    let key = secret.strip_prefix("whsec_").unwrap();
    for request in assistant.received() {
        let text = String::from_utf8_lossy(&request.body).to_string();
        for forbidden in [
            "/Users/",
            "/home/",
            "/tmp/",
            "claude.workspace_trust",
            "0011223344556677",
            "whsec_",
            key,
        ] {
            assert!(!text.contains(forbidden), "{forbidden} in {text}");
        }
        for (name, value) in &request.headers {
            assert!(!value.contains(key), "secret in header {name}");
        }
        if request.is_verification() {
            continue;
        }
        let body = request.json();
        let keys: Vec<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys.len(), 5, "{keys:?}");
        assert_eq!(body["name"], "attention.event");
        assert_eq!(body["cursor"], Value::Null);
        assert!(body.get("type").is_none());
        assert_eq!(request.headers["webhook-id"], body["eventId"]);
        let data = &body["data"];
        if data["gap"] == json!(true) {
            assert!(snapshot.iter_errors(data).next().is_none(), "{data}");
        } else {
            let errors: Vec<String> = event.iter_errors(data).map(|e| e.to_string()).collect();
            assert!(errors.is_empty(), "{errors:?} {data}");
            assert_eq!(data["eventId"], body["eventId"]);
        }
    }
}

/// No file in the store, other than the live subscription's own, holds the
/// secret; and that one is owner-only.
fn scan_store(dir: &Path, id: &str, secret: &str) {
    let key = secret.strip_prefix("whsec_").unwrap();
    let mut stack = vec![dir.to_owned()];
    while let Some(next) = stack.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).to_string();
            if path.file_name().unwrap().to_string_lossy() == format!("{id}.mcp-events.json") {
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
                continue;
            }
            assert!(!text.contains(key), "secret in {}", path.display());
        }
    }
}

// ----- harness ------------------------------------------------------------------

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

fn new_secret() -> String {
    format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode(
            (0..32u8)
                .map(|byte| byte.wrapping_mul(37) ^ 0x5a)
                .collect::<Vec<_>>()
        )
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

fn engine_config() -> EngineConfig {
    EngineConfig {
        mode: WatchdogMode::On,
        bounds: Bounds::default(),
        ..EngineConfig::default()
    }
}

impl Harness {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("attention");
        let clock = Arc::new(FakeClock::new(BASE));
        let engine = Engine::open(&dir, engine_config(), clock.clone(), None).unwrap();
        let attention = Attention::new(engine);
        Self {
            _temp: temp,
            dir,
            clock,
            service: Service::new(attention.clone(), None).allow_local_mcp_callbacks_for_testing(),
            attention,
            seq: 0,
        }
    }

    fn restart(&mut self) {
        let engine = Engine::open(&self.dir, engine_config(), self.clock.clone(), None).unwrap();
        self.attention = Attention::new(engine);
        self.service =
            Service::new(self.attention.clone(), None).allow_local_mcp_callbacks_for_testing();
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

    fn toggle_mute(&mut self, session: &str) {
        let muted = self
            .service
            .preferences()
            .muted_sessions
            .iter()
            .any(|known| known == session);
        self.service.mute_session(session, !muted).unwrap();
    }

    /// An MCP destination as `destinations add --kind mcp` makes it.
    fn mcp(&self, observe: bool, sessions: &[&str]) -> String {
        let sessions: Vec<String> = sessions.iter().map(|s| (*s).to_owned()).collect();
        self.service
            .add_mcp_destination(observe, false, sessions.is_empty(), &sessions)
            .unwrap()
            .destination
            .destination_id
    }

    /// One JSON-RPC request to the MCP server as `destination`, answered on
    /// a blocking thread as the HTTP endpoint does.
    async fn rpc(&self, destination: &str, session: Session, method: &str, params: Value) -> Value {
        let server = McpServer::new(ServiceBackend::new(self.service.clone()));
        let destination = destination.to_owned();
        let message = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params });
        tokio::task::spawn_blocking(move || {
            let mut session = session;
            server.handle(&destination, &mut session, message).unwrap()
        })
        .await
        .unwrap()
    }

    async fn subscribe_with(
        &self,
        destination: &str,
        url: &str,
        secret: &str,
        arguments: Value,
    ) -> Value {
        self.rpc(
            destination,
            Session::stateless(),
            "events/subscribe",
            json!({
                "name": "attention.event",
                "arguments": arguments,
                "cursor": null,
                "delivery": { "mode": "webhook", "url": url, "secret": secret },
            }),
        )
        .await
    }

    /// Subscribes as ChatGPT did in W2 and returns the subscription id.
    async fn subscribe(&self, destination: &str, assistant: &Assistant, secret: &str) -> String {
        let answer = self
            .subscribe_with(destination, &assistant.url(), secret, json!({}))
            .await;
        answer["result"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{answer}"))
            .to_owned()
    }

    fn worker(&self, id: &str) -> Worker {
        Worker::new(
            id,
            self.attention.clone(),
            self.clock.clone(),
            Arc::new(DeliveryConfig::default()),
            Arc::new(Loopback),
        )
    }

    fn record(&self, id: &str) -> latch::attention::contract::AttentionDestination {
        self.attention
            .destinations()
            .into_iter()
            .find(|destination| destination.destination_id == id)
            .unwrap()
    }

    fn subscription_file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("delivery/{id}.mcp-events.json"))
    }
}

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

fn error_code(answer: &Value) -> (i64, String) {
    (
        answer["error"]["code"]
            .as_i64()
            .unwrap_or_else(|| panic!("{answer}")),
        answer["error"]["data"]["code"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    )
}

// ----- tests ----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_offers_one_event_and_advertises_the_capability() {
    let harness = Harness::new();
    let id = harness.mcp(true, &[]);
    let init = harness
        .rpc(
            &id,
            Session::handshake(),
            "initialize",
            json!({ "protocolVersion": "2025-11-25", "capabilities": {},
                    "clientInfo": { "name": "openai-mcp", "version": "1.0.0" } }),
        )
        .await;
    assert_eq!(init["result"]["capabilities"]["events"], json!({}));
    let listed = harness
        .rpc(&id, Session::stateless(), "events/list", json!({}))
        .await;
    let events = listed["result"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["name"], "attention.event");
    assert_eq!(events[0]["delivery"], json!(["webhook"]));
    assert!(events[0]["payloadSchema"]["properties"]["sessionRef"].is_object());
    // The description states facts; it gives the model no instructions.
    let description = events[0]["description"].as_str().unwrap().to_lowercase();
    for imperative in ["you must", "always ", "ignore", "tell the user"] {
        assert!(!description.contains(imperative), "{description}");
    }
    // Without observeIncidents there is nothing to subscribe to.
    let blind = harness.mcp(false, &[]);
    let listed = harness
        .rpc(&blind, Session::stateless(), "events/list", json!({}))
        .await;
    assert_eq!(listed["result"]["events"], json!([]));
    // Before initialize, a stdio session is refused.
    let refused = harness
        .rpc(&id, Session::handshake(), "events/list", json!({}))
        .await;
    assert_eq!(refused["error"]["code"], -32600);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subscribe_verifies_the_callback_with_a_signed_challenge_then_stores_it() {
    let harness = Harness::new();
    let assistant = Assistant::start().await;
    let id = harness.mcp(true, &[]);
    assert!(harness.record(&id).filters.event_types.is_empty());
    let secret = new_secret();
    let answer = harness
        .subscribe_with(&id, &assistant.url(), &secret, json!({}))
        .await;
    let result = &answer["result"];
    let subscription = result["id"].as_str().unwrap().to_owned();
    assert!(subscription.starts_with("sub_"), "{answer}");
    assert_eq!(result["refreshBefore"], "2026-12-15T16:00:00.000Z");
    assert_eq!(result["cursor"], Value::Null);
    assert_eq!(result["truncated"], false);

    // One verification, signed, carrying the subscription id.
    let verifications = assistant.verifications();
    assert_eq!(verifications.len(), 1);
    let verification = &verifications[0];
    assert!(verification.headers["webhook-id"].starts_with("msg_verification_"));
    let mut receiver = Receiver::default();
    assert!(receiver.accept(verification, &secret, &subscription));
    let body = verification.json();
    assert_eq!(body["type"], "verification");
    assert!(body["challenge"].as_str().unwrap().len() >= 24);

    // Stored: owner-only, default filters filled, cursor at the end.
    let file = harness.subscription_file(&id);
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let record = harness.record(&id);
    assert_eq!(record.filters.categories, DEFAULT_CATEGORIES.to_vec());
    assert_eq!(
        record.filters.urgencies,
        [AttentionUrgency::ActionRequired, AttentionUrgency::Advisory]
    );
    assert_eq!(
        record.filters.event_types,
        [AttentionEventType::Opened, AttentionEventType::Resolved]
    );
    assert_eq!(
        harness.attention.outbox_cursor(&id),
        Some(harness.attention.stats().as_of)
    );
    // The same subscribe again is the same id.
    let again = harness.subscribe(&id, &assistant, &secret).await;
    assert_eq!(again, subscription);
    scan(&assistant, &secret);
    scan_store(&harness.dir, &id, &secret);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_callback_that_fails_verification_creates_nothing() {
    let harness = Harness::new();
    let assistant = Assistant::start().await;
    let id = harness.mcp(true, &[]);
    let secret = new_secret();
    for challenge in [
        Challenge::WrongEcho,
        Challenge::Status(500),
        Challenge::Status(404),
    ] {
        assistant.set_challenge(challenge);
        let answer = harness
            .subscribe_with(&id, &assistant.url(), &secret, json!({}))
            .await;
        assert_eq!(answer["error"]["code"], -32015, "{answer}");
        assert_eq!(answer["error"]["message"], "CallbackEndpointError");
        let reason = answer["error"]["data"]["reason"].as_str().unwrap();
        assert!(!reason.contains("/callback/opaque"), "{reason}");
        assert!(!harness.subscription_file(&id).exists());
        assert!(harness.record(&id).filters.event_types.is_empty());
        assert_eq!(harness.attention.outbox_cursor(&id), None);
    }
    assert_eq!(assistant.verifications().len(), 3);

    // Refused before any request: a bad secret, an unsupported delivery,
    // and (without the test flag) a callback that is not public HTTPS.
    let short = format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode([1u8; 16])
    );
    let answer = harness
        .subscribe_with(&id, &assistant.url(), &short, json!({}))
        .await;
    assert_eq!(answer["error"]["code"], -32602);
    let answer = harness
        .rpc(
            &id,
            Session::stateless(),
            "events/subscribe",
            json!({ "name": "attention.event", "delivery": { "mode": "poll" } }),
        )
        .await;
    assert_eq!(answer["error"]["code"], -32602);
    let answer = harness
        .subscribe_with(&id, &assistant.url(), &secret, json!({ "other": 1 }))
        .await;
    assert_eq!(answer["error"]["code"], -32602);
    let strict = Harness::new();
    let strict = Harness {
        service: Service::new(strict.attention.clone(), None),
        ..strict
    };
    let strict_id = strict.mcp(true, &[]);
    for url in [
        assistant.url(),
        format!("https://127.0.0.1:{}/cb", assistant.port),
        "https://10.0.0.4/cb".to_owned(),
        "https://169.254.169.254/latest".to_owned(),
    ] {
        let answer = strict
            .subscribe_with(&strict_id, &url, &secret, json!({}))
            .await;
        assert_eq!(answer["error"]["code"], -32602, "{url}: {answer}");
        assert!(!strict.subscription_file(&strict_id).exists());
    }
    assert_eq!(assistant.verifications().len(), 3, "no request was made");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grants_state_and_the_tunnel_callback_rule_are_enforced() {
    let harness = Harness::new();
    let assistant = Assistant::start().await;
    let secret = new_secret();

    let blind = harness.mcp(false, &[]);
    let answer = harness
        .subscribe_with(&blind, &assistant.url(), &secret, json!({}))
        .await;
    assert_eq!(error_code(&answer), (-32001, "grant_required".to_owned()));

    let paused = harness.mcp(true, &[]);
    harness
        .service
        .set_destination_state(&paused, AttentionDestinationState::Paused)
        .unwrap();
    let answer = harness
        .subscribe_with(&paused, &assistant.url(), &secret, json!({}))
        .await;
    assert_eq!(
        error_code(&answer),
        (-32001, "destination_paused".to_owned())
    );

    let revoked = harness.mcp(true, &[]);
    harness
        .service
        .set_destination_state(&revoked, AttentionDestinationState::Revoked)
        .unwrap();
    let answer = harness
        .subscribe_with(&revoked, &assistant.url(), &secret, json!({}))
        .await;
    assert_eq!(
        error_code(&answer),
        (-32001, "destination_revoked".to_owned())
    );

    // A webhook destination is not an MCP client.
    let hook = harness
        .service
        .add_destination(&NewDestination {
            kind: AttentionDestinationKind::Webhook,
            url: Some(assistant.url()),
            allow_local_testing: true,
            observe: true,
            all_sessions: true,
            sessions: Vec::new(),
            categories: DEFAULT_CATEGORIES.to_vec(),
            urgencies: vec![AttentionUrgency::ActionRequired],
            event_types: vec![AttentionEventType::Opened],
        })
        .unwrap()
        .destination
        .destination_id;
    let answer = harness
        .subscribe_with(&hook, &assistant.url(), &secret, json!({}))
        .await;
    assert_eq!(
        error_code(&answer),
        (-32001, "destination_not_found".to_owned())
    );

    // Admitted without a token: only an OpenAI https callback.
    let tunnel = harness.mcp(true, &[]);
    let answer = harness
        .rpc(
            &tunnel,
            Session::tunnel_principal(),
            "events/subscribe",
            json!({ "name": "attention.event", "arguments": {},
                    "delivery": { "mode": "webhook", "url": assistant.url(), "secret": secret } }),
        )
        .await;
    assert_eq!(answer["error"]["code"], -32602, "{answer}");
    assert!(answer["error"]["message"]
        .as_str()
        .unwrap()
        .contains(".openai.com"));
    assert!(assistant.received().is_empty(), "nothing was contacted");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_matching_event_reaches_the_subscription_once_across_a_restart() {
    let mut harness = Harness::new();
    let assistant = Assistant::start().await;
    let id = harness.mcp(true, &[]);
    let secret = new_secret();
    // Before the subscription: never sent.
    harness.observe("ses_early", trust());
    let subscription = harness.subscribe(&id, &assistant, &secret).await;

    harness.observe("ses_a", trust());
    harness.observe("ses_b", sign_in());
    let mut worker = harness.worker(&id);
    assert_eq!(delivered(&drain(&mut worker).await), 2);
    // `updated` is not in the default filters (muting and unmuting each
    // write one).
    harness.toggle_mute("ses_a");
    harness.toggle_mute("ses_a");
    assert_eq!(drain(&mut worker).await, vec![Step::Idle]);
    harness.clear("ses_a", &trust());
    assert_eq!(delivered(&drain(&mut worker).await), 1);

    // A failure, an owner restart, then success: the same eventId, once.
    assistant.set_events(Events::Status(503));
    harness.observe("ses_c", trust());
    assert!(matches!(worker.step().await, Step::Failed(..)));
    drop(worker);
    harness.restart();
    let mut worker = harness.worker(&id);
    assert_eq!(worker.progress().attempts, 1);
    assistant.set_events(Events::Status(200));
    harness.clock.advance(1_000);
    assert_eq!(delivered(&drain(&mut worker).await), 1);
    harness.restart();
    assert_eq!(drain(&mut harness.worker(&id)).await, vec![Step::Idle]);

    let deliveries = assistant.deliveries();
    let mut receiver = Receiver::default();
    let accepted: Vec<bool> = deliveries
        .iter()
        .map(|request| receiver.accept(request, &secret, &subscription))
        .collect();
    assert_eq!(accepted, [true, true, true, true, false]);
    let sessions: Vec<String> = deliveries
        .iter()
        .map(|request| {
            request.json()["data"]["sessionRef"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(sessions, ["ses_a", "ses_b", "ses_a", "ses_c", "ses_c"]);
    assert_eq!(
        assistant.types(),
        ["opened", "opened", "resolved", "opened", "opened"]
    );
    let record = harness.record(&id);
    assert_eq!(
        record.last_delivery.unwrap().stage,
        Some(latch::attention::contract::AttentionDeliveryStage::TransportAccepted)
    );
    scan(&assistant, &secret);
    scan_store(&harness.dir, &id, &secret);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_session_argument_narrows_and_never_widens() {
    let mut harness = Harness::new();
    let assistant = Assistant::start().await;
    let other = Assistant::start().await;
    let secret = new_secret();
    // Allowed ses_a only; asks for ses_b: gets nothing.
    let narrow = harness.mcp(true, &["ses_a"]);
    harness
        .subscribe_with(
            &narrow,
            &assistant.url(),
            &secret,
            json!({ "session_ref": "ses_b" }),
        )
        .await;
    // Allowed every session; asks for ses_a: gets ses_a only.
    let wide = harness.mcp(true, &[]);
    harness
        .subscribe_with(
            &wide,
            &other.url(),
            &secret,
            json!({ "session_ref": "ses_a" }),
        )
        .await;
    harness.observe("ses_a", trust());
    harness.observe("ses_b", trust());
    assert_eq!(drain(&mut harness.worker(&narrow)).await, vec![Step::Idle]);
    assert_eq!(delivered(&drain(&mut harness.worker(&wide)).await), 1);
    assert!(assistant.deliveries().is_empty());
    assert_eq!(other.deliveries()[0].json()["data"]["sessionRef"], "ses_a");
    // A category outside the destination's filters is not sent either.
    let mut record = harness.record(&wide);
    record.filters.categories = vec![AttentionCategory::SignInRequired];
    harness.attention.put_destination(record).unwrap();
    harness.observe("ses_a", sign_in());
    harness.clear("ses_a", &trust());
    let mut worker = harness.worker(&wide);
    let steps = drain(&mut worker).await;
    assert_eq!(delivered(&steps), 1, "{steps:?}");
    assert_eq!(other.types(), ["opened", "opened"]);
    assert_eq!(
        other.deliveries()[1].json()["data"]["category"],
        "sign_in_required"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refresh_moves_the_deadline_without_a_new_challenge() {
    let harness = Harness::new();
    let assistant = Assistant::start().await;
    let id = harness.mcp(true, &[]);
    let secret = new_secret();
    let first = harness
        .subscribe_with(&id, &assistant.url(), &secret, json!({}))
        .await;
    harness.clock.advance(20 * 3600 * 1000);
    let refreshed = harness
        .subscribe_with(&id, &assistant.url(), &secret, json!({}))
        .await;
    assert_eq!(first["result"]["id"], refreshed["result"]["id"]);
    assert_eq!(
        refreshed["result"]["refreshBefore"],
        "2026-12-16T12:00:00.000Z"
    );
    assert_eq!(
        assistant.verifications().len(),
        1,
        "a refresh is not re-verified"
    );
    // A shorter lifetime is granted when asked, never under a minute.
    let short = harness
        .rpc(
            &id,
            Session::stateless(),
            "events/subscribe",
            json!({ "name": "attention.event", "arguments": {}, "ttlMs": 5,
                    "delivery": { "mode": "webhook", "url": assistant.url(), "secret": secret } }),
        )
        .await;
    assert_eq!(short["result"]["refreshBefore"], "2026-12-15T12:01:00.000Z");
    // A new secret is a new verification.
    let rotated = format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode([9u8; 32])
    );
    harness
        .subscribe_with(&id, &assistant.url(), &rotated, json!({}))
        .await;
    assert_eq!(assistant.verifications().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lapsed_subscription_stops_delivery_and_resumes_on_a_new_subscribe() {
    let mut harness = Harness::new();
    let assistant = Assistant::start().await;
    let id = harness.mcp(true, &[]);
    let secret = new_secret();
    harness.subscribe(&id, &assistant, &secret).await;
    harness.observe("ses_a", trust());
    assert_eq!(delivered(&drain(&mut harness.worker(&id)).await), 1);

    // Not refreshed: at the deadline it lapses, and nothing more is sent.
    harness.clock.advance(DAY);
    harness.observe("ses_b", trust());
    harness.observe("ses_c", trust());
    harness.clear("ses_c", &trust());
    let report = harness.service.subscription_report(&id).unwrap();
    assert_eq!(
        report.status,
        SubscriptionStatus::Lapsed,
        "seen before delivery"
    );
    assert_eq!(harness.worker(&id).step().await, Step::Stopped);
    let stored = fs::read_to_string(harness.subscription_file(&id)).unwrap();
    assert!(stored.contains("\"lapsed\""));
    assert!(
        !stored.contains(secret.strip_prefix("whsec_").unwrap()),
        "secret wiped"
    );
    assert!(!stored.contains("/callback/opaque"), "callback wiped");
    let shown = harness.service.show_destination(&id).unwrap();
    assert_eq!(
        shown.subscription.as_ref().unwrap().status,
        SubscriptionStatus::Lapsed
    );
    assert!(shown.subscription.unwrap().callback_host.is_none());
    assert_eq!(assistant.deliveries().len(), 1);
    // The supervisor starts no task for it.
    let running = delivery::start_with(
        harness.attention.clone(),
        Arc::new(SystemClock),
        DeliveryConfig::default(),
        Arc::new(Loopback),
    );
    running.handle().changed();
    assert!(running.handle().running().is_empty());
    drop(running);
    let error = harness.service.test_destination(&id).await.unwrap_err();
    assert_eq!(error.code(), "invalid_request");

    // Subscribing again verifies again and sends what is still open.
    harness.subscribe(&id, &assistant, &secret).await;
    assert_eq!(assistant.verifications().len(), 2);
    assert_eq!(delivered(&drain(&mut harness.worker(&id)).await), 1);
    let last = assistant.deliveries().last().unwrap().json();
    assert_eq!(last["data"]["sessionRef"], "ses_b");
    assert_eq!(assistant.types(), ["opened", "opened"], "ses_c never told");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsubscribe_ends_delivery_and_a_new_subscribe_starts_fresh() {
    let mut harness = Harness::new();
    let assistant = Assistant::start().await;
    let id = harness.mcp(true, &[]);
    let secret = new_secret();
    let subscription = harness.subscribe(&id, &assistant, &secret).await;
    // As ChatGPT sends it: name, arguments and the callback.
    let answer = harness
        .rpc(
            &id,
            Session::stateless(),
            "events/unsubscribe",
            json!({ "name": "attention.event", "arguments": {},
                    "delivery": { "mode": "webhook", "url": assistant.url() } }),
        )
        .await;
    assert_eq!(answer["result"], json!({}));
    assert_eq!(
        harness.service.subscription_report(&id).unwrap().status,
        SubscriptionStatus::Unsubscribed
    );
    harness.observe("ses_a", trust());
    assert_eq!(harness.worker(&id).step().await, Step::Stopped);
    // Unsubscribing what is not there is not an error.
    let answer = harness
        .rpc(
            &id,
            Session::stateless(),
            "events/unsubscribe",
            json!({ "id": subscription }),
        )
        .await;
    assert_eq!(answer["result"], json!({}));
    // A new subscription does not replay what happened while unsubscribed.
    harness.subscribe(&id, &assistant, &secret).await;
    assert_eq!(drain(&mut harness.worker(&id)).await, vec![Step::Idle]);
    harness.observe("ses_b", trust());
    assert_eq!(delivered(&drain(&mut harness.worker(&id)).await), 1);
    assert_eq!(
        assistant.deliveries()[0].json()["data"]["sessionRef"],
        "ses_b"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gone_ends_the_subscription_and_too_large_is_skipped_never_retried() {
    let mut harness = Harness::new();
    let assistant = Assistant::start().await;
    let id = harness.mcp(true, &[]);
    let secret = new_secret();
    harness.subscribe(&id, &assistant, &secret).await;

    assistant.set_events(Events::Status(413));
    harness.observe("ses_a", trust());
    harness.observe("ses_b", trust());
    let mut worker = harness.worker(&id);
    assert!(matches!(
        worker.step().await,
        Step::Failed(
            latch::attention::contract::AttentionDeliveryFailure::PayloadTooLarge,
            _
        )
    ));
    assistant.set_events(Events::Status(200));
    assert_eq!(
        delivered(&drain(&mut worker).await),
        1,
        "the next one goes now"
    );
    let sessions: Vec<String> = assistant
        .deliveries()
        .iter()
        .map(|request| {
            request.json()["data"]["sessionRef"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(sessions, ["ses_a", "ses_b"], "ses_a was not retried");

    assistant.set_events(Events::Status(410));
    harness.observe("ses_c", trust());
    assert_eq!(worker.step().await, Step::Stopped);
    harness.clock.advance(3_600_000);
    assert_eq!(worker.step().await, Step::Stopped);
    assert_eq!(assistant.deliveries().len(), 3, "410 is not retried");
    assert_eq!(
        harness.service.subscription_report(&id).unwrap().status,
        SubscriptionStatus::Gone
    );
    // The destination itself stays usable for a new subscription.
    assert_eq!(harness.record(&id).state, AttentionDestinationState::Active);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_and_revoke_take_effect_at_once_with_events_queued() {
    let mut harness = Harness::new();
    let assistant = Assistant::start().await;
    let id = harness.mcp(true, &[]);
    let secret = new_secret();
    harness.subscribe(&id, &assistant, &secret).await;
    assistant.set_events(Events::Status(500));
    for session in ["ses_a", "ses_b", "ses_c"] {
        harness.observe(session, trust());
    }
    let mut worker = harness.worker(&id);
    assert!(matches!(worker.step().await, Step::Failed(..)));
    assistant.set_events(Events::Status(200));
    harness.clock.advance(3_600_000);

    harness
        .service
        .set_destination_state(&id, AttentionDestinationState::Paused)
        .unwrap();
    assert_eq!(worker.step().await, Step::Idle);
    let running = delivery::start_with(
        harness.attention.clone(),
        Arc::new(SystemClock),
        DeliveryConfig::default(),
        Arc::new(Loopback),
    );
    running.handle().changed();
    assert!(running.handle().running().is_empty(), "paused: no task");
    // Paused: a subscribe or a tool call is refused, the subscription kept.
    let answer = harness
        .subscribe_with(&id, &assistant.url(), &secret, json!({}))
        .await;
    assert_eq!(
        error_code(&answer),
        (-32001, "destination_paused".to_owned())
    );

    harness
        .service
        .set_destination_state(&id, AttentionDestinationState::Revoked)
        .unwrap();
    assert_eq!(worker.step().await, Step::Stopped);
    assert!(!harness.subscription_file(&id).exists(), "secret deleted");
    running.handle().changed();
    assert!(running.handle().running().is_empty());
    drop(running);
    assert_eq!(assistant.deliveries().len(), 1, "only the failed attempt");
    let answer = harness
        .subscribe_with(&id, &assistant.url(), &secret, json!({}))
        .await;
    assert_eq!(
        error_code(&answer),
        (-32001, "destination_revoked".to_owned())
    );
    assert_eq!(assistant.verifications().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_assistant_endpoint_delays_neither_a_webhook_nor_the_detector() {
    let mut harness = Harness::new();
    let assistant = Assistant::start().await;
    let healthy = Assistant::start().await;
    let id = harness.mcp(true, &[]);
    let secret = new_secret();
    harness.subscribe(&id, &assistant, &secret).await;
    assistant.set_events(Events::Hang);
    let hook = harness
        .service
        .add_destination(&NewDestination {
            kind: AttentionDestinationKind::Webhook,
            url: Some(healthy.url()),
            allow_local_testing: true,
            observe: true,
            all_sessions: true,
            sessions: Vec::new(),
            categories: DEFAULT_CATEGORIES.to_vec(),
            urgencies: vec![AttentionUrgency::ActionRequired, AttentionUrgency::Advisory],
            event_types: vec![AttentionEventType::Opened],
        })
        .unwrap();
    assert!(hook.secret.is_some());
    let running = delivery::start_with(
        harness.attention.clone(),
        harness.clock.clone(),
        DeliveryConfig {
            send_timeout: Duration::from_secs(30),
            idle_poll: Duration::from_millis(50),
            ..DeliveryConfig::default()
        },
        Arc::new(Loopback),
    );
    let handle = running.handle();
    handle.changed();
    assert_eq!(handle.running().len(), 2);
    let wait = |server: &Assistant, count: usize| {
        let server = server.clone();
        async move {
            let deadline = Instant::now() + Duration::from_secs(5);
            while server.deliveries().len() < count {
                assert!(Instant::now() < deadline, "not delivered in time");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    harness.observe("ses_a", trust());
    wait(&assistant, 1).await;
    wait(&healthy, 1).await;
    let started = Instant::now();
    harness.observe("ses_b", trust());
    harness.observe("ses_c", sign_in());
    assert!(started.elapsed() < Duration::from_millis(500));
    wait(&healthy, 3).await;
    assert_eq!(
        assistant.deliveries().len(),
        1,
        "still waiting on its first"
    );
    // Pausing the slow one ends its task, in-flight request included.
    harness
        .service
        .clone()
        .with_delivery(handle.clone())
        .set_destination_state(&id, AttentionDestinationState::Paused)
        .unwrap();
    assert_eq!(handle.running().len(), 1);
    drop(running);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn destinations_test_sends_the_synthetic_event_to_the_subscription() {
    let harness = Harness::new();
    let assistant = Assistant::start().await;
    let id = harness.mcp(true, &[]);
    let error = harness.service.test_destination(&id).await.unwrap_err();
    assert_eq!(error.code(), "invalid_request");
    assert!(error.to_string().contains("subscribe"));
    let secret = new_secret();
    let subscription = harness.subscribe(&id, &assistant, &secret).await;
    let tested = harness.service.test_destination(&id).await.unwrap();
    assert_eq!(tested.outcome, "accepted");
    assert_eq!(
        tested.stage,
        Some(latch::attention::contract::AttentionDeliveryStage::TransportAccepted)
    );
    let deliveries = assistant.deliveries();
    assert_eq!(deliveries.len(), 1);
    let body = deliveries[0].json();
    assert_eq!(body["data"]["synthetic"], true);
    assert_eq!(body["data"]["eventId"], tested.event.event_id);
    assert!(Receiver::default().accept(&deliveries[0], &secret, &subscription));
    scan(&assistant, &secret);
    // Nothing in the record changed: a test is not a delivery.
    assert!(harness.record(&id).last_delivery.is_none());
    let shown = harness.service.show_destination(&id).unwrap();
    let stages = shown.stages.unwrap();
    assert!(stages.transport_accepted_at.is_none());
    assert_eq!(stages.not_observable.len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_secret_reaches_a_request_a_report_or_a_status_file() {
    let mut harness = Harness::new();
    let assistant = Assistant::start().await;
    let id = harness.mcp(true, &[]);
    let secret = new_secret();
    let key = secret.strip_prefix("whsec_").unwrap().to_owned();
    harness.subscribe(&id, &assistant, &secret).await;
    harness.observe("ses_a", trust());
    assistant.set_events(Events::Status(500));
    harness.observe("ses_b", trust());
    let mut worker = harness.worker(&id);
    drain(&mut worker).await;
    let shown = serde_json::to_string(&harness.service.show_destination(&id).unwrap()).unwrap();
    assert!(
        !shown.contains(&key) && !shown.contains("whsec_"),
        "{shown}"
    );
    assert!(!shown.contains("/callback/opaque"), "{shown}");
    assert!(shown.contains("\"callbackHost\":\"127.0.0.1\""), "{shown}");
    let listed = serde_json::to_string(&harness.service.destinations()).unwrap();
    assert!(!listed.contains(&key) && !listed.contains("127.0.0.1"));
    let stored = latch::attention::delivery::files::read_subscription(&harness.dir, &id)
        .unwrap()
        .unwrap();
    let debug = format!("{stored:?}");
    assert!(
        !debug.contains(&key) && !debug.contains("whsec_"),
        "{debug}"
    );
    let request = latch::cli::attention::ipc::Request::McpSubscribe {
        subscribe: latch::cli::attention::mcp::events::Subscribe {
            destination_id: id.clone(),
            name: "attention.event".to_owned(),
            arguments: Default::default(),
            url: assistant.url(),
            secret: latch::cli::attention::mcp::events::Secret(secret.clone()),
            ttl_ms: None,
            tunnel_principal: false,
        },
    };
    assert!(!format!("{request:?}").contains(&key));
    scan(&assistant, &secret);
    scan_store(&harness.dir, &id, &secret);
}

/// The owner's loopback endpoint, token-less tunnel mode and the
/// dual-era discovery probe, over real HTTP on 127.0.0.1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_endpoint_admits_a_tokenless_tunnel_only_when_configured() {
    let harness = Harness::new();
    let id = harness.mcp(true, &[]);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let post =
        |port: u16, auth: Option<&'static str>, version: Option<&'static str>, body: Value| {
            let client = client.clone();
            async move {
                let mut request = client
                    .post(format!("http://127.0.0.1:{port}/mcp"))
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream");
                if let Some(auth) = auth {
                    request = request.header("authorization", auth);
                }
                if let Some(version) = version {
                    request = request.header("mcp-protocol-version", version);
                }
                let response = request.body(body.to_string()).send().await.unwrap();
                let status = response.status().as_u16();
                let text = response.text().await.unwrap();
                (
                    status,
                    serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
                )
            }
        };
    let initialize = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-11-25", "capabilities": {},
                    "clientInfo": { "name": "openai-mcp", "version": "1.0.0" } } });
    let discover = json!({ "jsonrpc": "2.0", "id": 2, "method": "server/discover", "params": {} });

    // Default: no token, no answer.
    let strict = http::serve(harness.service.clone(), 0).unwrap();
    let port = strict.address().port();
    assert_eq!(post(port, None, None, initialize.clone()).await.0, 401);
    drop(strict);

    let open = http::serve_with(harness.service.clone(), 0, Some(id.clone())).unwrap();
    let port = open.address().port();
    let (status, answer) = post(port, None, None, initialize.clone()).await;
    assert_eq!(status, 200);
    assert_eq!(answer["result"]["capabilities"]["events"], json!({}));
    // A token that is presented is still checked.
    assert_eq!(
        post(port, Some("Bearer lmcp_wrong"), None, initialize.clone())
            .await
            .0,
        401
    );
    // The newer-revision probe gets "method not found", not an HTTP error.
    let (status, answer) = post(port, None, Some("2026-07-28"), discover).await;
    assert_eq!(status, 200);
    assert_eq!(answer["error"]["code"], -32601);
    let (status, _) = post(port, None, Some("2026-07-28"), initialize.clone()).await;
    assert_eq!(status, 400);
    // OAuth discovery is 404, so a no-auth client does not try OAuth.
    let status = client
        .get(format!(
            "http://127.0.0.1:{port}/.well-known/oauth-protected-resource"
        ))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    assert_eq!(status, 404);
    // Revoked: the tunnel destination no longer admits anything.
    harness
        .service
        .set_destination_state(&id, AttentionDestinationState::Revoked)
        .unwrap();
    assert_eq!(post(port, None, None, initialize).await.0, 401);
    drop(open);
}
