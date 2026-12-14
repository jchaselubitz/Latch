//! The headless forwarder against a fake control plane on loopback.
//!
//! Nothing here reaches a real control plane: every request goes to an
//! in-process server bound to 127.0.0.1, and every home is a temp dir.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::Router;
use zeroize::Zeroizing;

use super::credential::{
    CredentialProblem, CredentialSource, ForwardingCredential, ForwardingCredentialFile,
    HostCredentialsFile, FORWARDING_CREDENTIAL_FILE,
};
use super::lease::{self, Holder};
use super::*;
use crate::attention::{attention_dir, WatchdogMode};
use crate::cli::attention::service::Service;
use crate::cli::attention::testing::{clear, observe, permission, service};
use crate::cli::remote_access::DevicePermission;
use crate::cli::serve::attention::{AttentionWatcher, SessionLabel};
use crate::conversation::ConversationHub;

const SESSION: &str = "ses_w8bforward";
const NAME: &str = "secret-project-name";
const TITLE: &str = "Refactor the billing secrets";
const TOKEN: &str = "hostdevtoken_SECRET_0123456789abcdef";
const NOW: u64 = 1_800_000_000;
const BLOCKER: &str = "req_blocker";

/// One request the fake control plane received.
#[derive(Clone, Debug)]
struct Received {
    authorization: Option<String>,
    body: serde_json::Value,
    raw: String,
}

#[derive(Clone, Default)]
struct Plane {
    received: Arc<Mutex<Vec<Received>>>,
    /// Statuses to answer with, in order; 202 once empty.
    script: Arc<Mutex<VecDeque<u16>>>,
}

impl Plane {
    fn requests(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    fn answer(&self, statuses: &[u16]) {
        self.script.lock().unwrap().extend(statuses.iter().copied());
    }
}

async fn attention(
    State(plane): State<Plane>,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, String) {
    plane.received.lock().unwrap().push(Received {
        authorization: headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
        body: serde_json::from_str(&body).unwrap_or_default(),
        raw: format!("{headers:?} {body}"),
    });
    let status = plane.script.lock().unwrap().pop_front().unwrap_or(202);
    (
        StatusCode::from_u16(status).unwrap(),
        r#"{"delivered":true}"#.to_owned(),
    )
}

/// Starts the fake control plane; returns it and its base URL.
async fn fake_control_plane() -> (Plane, String) {
    let plane = Plane::default();
    let app = Router::new()
        .route("/v1/attention", post(attention))
        .with_state(plane.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (plane, format!("http://{address}"))
}

/// A credential source the test controls.
struct Fake(Mutex<Result<String, CredentialProblem>>);

impl CredentialSource for Fake {
    fn load(&self) -> Result<ForwardingCredential, CredentialProblem> {
        let address = self.0.lock().unwrap().clone()?;
        ForwardingCredential::new(&address, Zeroizing::new(TOKEN.to_owned()))
    }
}

struct Rig {
    directory: tempfile::TempDir,
    home: LatchHome,
    devices: Vec<String>,
    service: Service,
    alerts: tokio::sync::broadcast::Receiver<crate::attention::AttentionAlert>,
    watcher: AttentionWatcher,
    plane: Plane,
    source: Arc<Fake>,
    logs: Arc<Mutex<Vec<String>>>,
    seq: u64,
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

/// A home in mode `on` with Remote Access on and two paired phones (the
/// first with a notification key), an engine, a producer, and a fake
/// control plane the credential source points at.
async fn make_rig() -> Rig {
    let directory = tempfile::tempdir().unwrap();
    let home = LatchHome::new(directory.path());
    fs::write(
        directory.path().join("config.toml"),
        "attention.watchdog = \"on\"\n",
    )
    .unwrap();
    remote_access::set_enabled(&home, true).unwrap();
    for (enrollment, key, name, permission, cloud) in [
        ("1", "ab", "Phone", DevicePermission::Interact, "2"),
        ("3", "cd", "Tablet", DevicePermission::Observe, "4"),
    ] {
        remote_access::authorize_enrollment(
            &home,
            &format!("enr_{}", enrollment.repeat(32)),
            &key.repeat(32),
            name,
            permission,
            &format!("dev_{}", cloud.repeat(32)),
        )
        .unwrap();
    }
    let devices: Vec<String> = remote_access::list_devices(&home)
        .unwrap()
        .into_iter()
        .map(|device| device.device_id)
        .collect();
    remote_access::set_notification_key(&home, &devices[0], &"11".repeat(32)).unwrap();
    let service = service(&attention_dir(&home), WatchdogMode::On);
    let alerts = service.attention().subscribe_alerts();
    let hub = ConversationHub::new(directory.path().join("hub")).unwrap();
    let watcher = AttentionWatcher::new(home.clone(), hub);
    label(&watcher);
    let (plane, base) = fake_control_plane().await;
    Rig {
        directory,
        home,
        devices,
        service,
        alerts,
        watcher,
        plane,
        source: Arc::new(Fake(Mutex::new(Ok(base)))),
        logs: Arc::new(Mutex::new(Vec::new())),
        seq: 0,
    }
}

impl Rig {
    fn forwarder(&self) -> Forwarder {
        self.forwarder_with(self.source.clone())
    }

    /// A forwarder that reads its credential from `source`.
    fn forwarder_with(&self, source: Arc<dyn CredentialSource>) -> Forwarder {
        let logs = self.logs.clone();
        Forwarder::new(self.home.clone(), source)
            .unwrap()
            .with_log(Arc::new(move |line| {
                logs.lock().unwrap().push(line.to_owned())
            }))
    }

    /// Feeds every alert the engine offered to the producer.
    fn pump(&mut self, now: u64) -> usize {
        let mut spooled = 0;
        while let Ok(alert) = self.alerts.try_recv() {
            spooled += self.watcher.spool_alert(&self.service, &alert, now).len();
        }
        spooled
    }

    /// Reports `evidence` for the session with the next sequence number.
    fn see(&mut self, evidence: crate::watchdog::Evidence) {
        self.seq += 1;
        observe(&self.service, SESSION, self.seq, evidence);
    }

    /// A blocker for the session (the same one each time), spooled as the
    /// producer would.
    fn block(&mut self, now: u64) -> usize {
        self.see(permission(BLOCKER));
        self.pump(now)
    }

    /// Resolves the current blocker and opens a distinct new incident.
    fn next_blocker(&mut self, request: &str, now: u64) -> usize {
        self.seq += 1;
        clear(&self.service, SESSION, self.seq, &permission(BLOCKER));
        self.see(permission(request));
        self.pump(now)
    }

    fn restart(&mut self) {
        self.service = service(&attention_dir(&self.home), WatchdogMode::On);
        self.alerts = self.service.attention().subscribe_alerts();
        self.seq += 1;
        let hub =
            ConversationHub::new(self.directory.path().join(format!("hub{}", self.seq))).unwrap();
        self.watcher = AttentionWatcher::new(self.home.clone(), hub);
        label(&self.watcher);
    }

    fn spooled(&self) -> usize {
        super::super::spool_entries(&self.home).len()
    }
}

/// A process that exists until killed, to stand in for a lease holder.
fn holder_process() -> std::process::Child {
    std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn sleep")
}

// ----- one incident, one request per device ---------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_incident_is_exactly_one_request_per_device() {
    let mut rig = make_rig().await;
    assert_eq!(rig.block(NOW), 2, "one entry per paired device");
    let mut forwarder = rig.forwarder();
    let report = forwarder.pass(NOW + 1).await;
    assert_eq!(report.state, Some(ForwarderState::Forwarding));
    assert_eq!(report.forwarded, 2);
    let requests = rig.plane.requests();
    assert_eq!(requests.len(), 2);
    let clients: std::collections::HashSet<_> = requests
        .iter()
        .map(|request| request.body["clientDeviceId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        clients,
        [
            format!("dev_{}", "2".repeat(32)),
            format!("dev_{}", "4".repeat(32))
        ]
        .into_iter()
        .collect(),
        "each phone by its control-plane id"
    );
    let incident = rig.service.list(&Default::default()).incidents[0]
        .incident_id
        .clone();
    for request in &requests {
        assert_eq!(request.body["incidentId"], incident.as_str());
        assert_eq!(request.body["eventId"].as_str().unwrap().len(), 32);
    }
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.body.get("sealed").is_some())
            .count(),
        1,
        "only the phone with a notification key gets a sealed payload"
    );
    assert_eq!(rig.spooled(), 0, "forwarded entries are acknowledged");

    // Redraws, more passes and a producer restart add nothing.
    rig.block(NOW + 2);
    forwarder.pass(NOW + 3).await;
    rig.restart();
    assert_eq!(rig.watcher.rescan_incidents(&rig.service, NOW + 4).len(), 0);
    forwarder.pass(NOW + 5).await;
    assert_eq!(rig.plane.requests().len(), 2, "never a second request");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requests_and_logs_hold_no_forbidden_field_and_no_credential() {
    let mut rig = make_rig().await;
    rig.block(NOW);
    let mut forwarder = rig.forwarder();
    forwarder.pass(NOW + 1).await;
    // A refusal and a failure are logged too.
    rig.next_blocker("req_private", NOW + 2);
    rig.plane.answer(&[400, 503]);
    forwarder.pass(NOW + 3).await;
    let requests = rig.plane.requests();
    assert!(requests.len() >= 3);
    let allowed = ["clientDeviceId", "eventId", "sealed", "incidentId"];
    for request in &requests {
        let object = request.body.as_object().unwrap();
        assert!(object.keys().all(|key| allowed.contains(&key.as_str())));
        assert_eq!(
            request.authorization.as_deref(),
            Some(format!("Bearer {TOKEN}").as_str())
        );
        let body = request.body.to_string();
        for forbidden in [
            SESSION,
            NAME,
            TITLE,
            "needs_input",
            "workspace_trust",
            "req_private",
            "Phone",
            "Tablet",
            TOKEN,
        ] {
            assert!(
                !body.contains(forbidden),
                "request body carries {forbidden}"
            );
        }
        assert!(!request.raw.contains(SESSION));
    }
    let logs = rig.logs.lock().unwrap().join("\n");
    assert!(!logs.is_empty());
    for forbidden in [TOKEN, SESSION, NAME, TITLE, "127.0.0.1", "dev_", "inc_"] {
        assert!(!logs.contains(forbidden), "log carries {forbidden}: {logs}");
    }
    let status = fs::read_to_string(status_path(&rig.home)).unwrap();
    assert!(!status.contains(TOKEN) && !status.contains("127.0.0.1"));
    assert!(!format!("{:?}", rig.source.load().unwrap()).contains(TOKEN));
}

// ----- failures --------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_5xx_keeps_the_entry_and_backs_off_before_retrying() {
    let mut rig = make_rig().await;
    rig.block(NOW);
    rig.plane.answer(&[503]);
    let mut forwarder = rig.forwarder();
    let report = forwarder.pass(NOW + 1).await;
    assert_eq!(report.state, Some(ForwarderState::BackingOff));
    assert_eq!(report.forwarded, 0);
    assert_eq!(
        rig.plane.requests().len(),
        1,
        "the pass stops at the failure"
    );
    assert_eq!(rig.spooled(), 2, "nothing acknowledged");

    // Inside the backoff nothing is sent.
    let report = forwarder.pass(NOW + 2).await;
    assert_eq!(report.state, Some(ForwarderState::BackingOff));
    assert_eq!(rig.plane.requests().len(), 1);

    // A second failure doubles the wait.
    rig.plane.answer(&[429]);
    forwarder.pass(NOW + 1 + BACKOFF_BASE.as_secs()).await;
    assert_eq!(rig.plane.requests().len(), 2);
    let after_second = NOW + 1 + BACKOFF_BASE.as_secs();
    forwarder.pass(after_second + BACKOFF_BASE.as_secs()).await;
    assert_eq!(
        rig.plane.requests().len(),
        2,
        "still waiting: the wait doubled"
    );

    let report = forwarder
        .pass(after_second + 2 * BACKOFF_BASE.as_secs())
        .await;
    assert_eq!(report.state, Some(ForwarderState::Forwarding));
    assert_eq!(report.forwarded, 2);
    assert_eq!(rig.spooled(), 0);
    let ids: std::collections::HashSet<_> = rig
        .plane
        .requests()
        .iter()
        .map(|request| request.body["eventId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 2, "retries reuse the same event ids");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_4xx_refusal_is_permanent_and_never_retried() {
    for status in [400, 403, 404] {
        let mut rig = make_rig().await;
        rig.block(NOW);
        rig.plane.answer(&[status, status]);
        let mut forwarder = rig.forwarder();
        let report = forwarder.pass(NOW + 1).await;
        assert_eq!(report.skipped, 2, "{status} acknowledges the entry");
        assert_eq!(report.state, Some(ForwarderState::Forwarding));
        assert_eq!(rig.spooled(), 0);
        forwarder.pass(NOW + 2).await;
        assert_eq!(rig.plane.requests().len(), 2, "{status} is not retried");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_credential_keeps_entries_and_is_not_used_again() {
    let mut rig = make_rig().await;
    rig.block(NOW);
    rig.plane.answer(&[401]);
    let mut forwarder = rig.forwarder();
    let report = forwarder.pass(NOW + 1).await;
    assert_eq!(report.state, Some(ForwarderState::CredentialRejected));
    assert_eq!(rig.spooled(), 2);
    assert_eq!(
        delivery_problem(&rig.home, NOW + 1),
        Some(ForwarderState::CredentialRejected.reason())
    );
    // Long past any backoff, the same credential is never sent again.
    for offset in [2, 60, 600] {
        let report = forwarder.pass(NOW + offset).await;
        assert_eq!(report.state, Some(ForwarderState::CredentialRejected));
    }
    assert_eq!(rig.plane.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreachable_control_plane_is_transient() {
    let mut rig = make_rig().await;
    rig.block(NOW);
    // Nothing listens on this port once the listener is dropped.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    *rig.source.0.lock().unwrap() = Ok(format!("http://{address}"));
    let mut forwarder = rig.forwarder();
    let report = forwarder.pass(NOW + 1).await;
    assert_eq!(report.state, Some(ForwarderState::BackingOff));
    assert_eq!(rig.spooled(), 2);
}

// ----- entries that must never be sent ---------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expired_resolved_revoked_and_muted_entries_are_never_sent() {
    // Expired: the pass runs after the alert's own expiry.
    let mut rig = make_rig().await;
    rig.block(NOW);
    rig.forwarder()
        .pass(NOW + super::super::INCIDENT_ALERT_TTL.as_secs())
        .await;
    assert!(rig.plane.requests().is_empty(), "expired entry sent");
    assert_eq!(rig.spooled(), 0, "expired entry dropped");

    // Resolved before the pass.
    let mut rig = make_rig().await;
    rig.block(NOW);
    rig.seq += 1;
    clear(&rig.service, SESSION, rig.seq, &permission(BLOCKER));
    rig.forwarder().pass(NOW + 1).await;
    assert!(rig.plane.requests().is_empty(), "resolved incident sent");

    // Revoked after spooling: only the other device is sent.
    let mut rig = make_rig().await;
    rig.block(NOW);
    remote_access::revoke(&rig.home, &rig.devices[0]).unwrap();
    rig.forwarder().pass(NOW + 1).await;
    let requests = rig.plane.requests();
    assert_eq!(requests.len(), 1, "revoked device sent");
    assert_eq!(
        requests[0].body["clientDeviceId"],
        format!("dev_{}", "4".repeat(32))
    );

    // Muted after spooling.
    let mut rig = make_rig().await;
    rig.block(NOW);
    rig.service.mute_session(SESSION, true).unwrap();
    rig.forwarder().pass(NOW + 1).await;
    assert!(rig.plane.requests().is_empty(), "muted incident sent");

    // A legacy entry past the spool's own age.
    let rig = make_rig().await;
    let legacy = AttentionEvent {
        event_id: "ab".repeat(16),
        device_id: rig.devices[0].clone(),
        kind: super::super::AttentionKind::Completion,
        request_kind: None,
        created_at: NOW,
        session_id: Some(SESSION.to_owned()),
        sealed: None,
        incident_id: None,
        expires_at: None,
    };
    super::super::spool(&rig.home, &legacy).unwrap();
    let mut forwarder = rig.forwarder();
    forwarder
        .pass(NOW + super::super::SPOOL_TTL.as_secs() + 1)
        .await;
    assert!(rig.plane.requests().is_empty(), "stale legacy entry sent");
}

// ----- not enrolled, Remote Access off ---------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_enrolled_sends_nothing_and_says_so() {
    let mut rig = make_rig().await;
    rig.block(NOW);
    *rig.source.0.lock().unwrap() = Err(CredentialProblem::NotEnrolled);
    let mut forwarder = rig.forwarder();
    let report = forwarder.pass(crate::util::unix_secs()).await;
    assert_eq!(report.state, Some(ForwarderState::NotEnrolled));
    assert!(rig.plane.requests().is_empty());
    assert_eq!(rig.spooled(), 2, "entries wait; they expire on their own");
    let warning = crate::cli::attention::render::push_warning(&rig.home).unwrap();
    assert!(warning.contains("no control-plane enrollment"), "{warning}");
    assert!(
        lease::read(&rig.home).is_none(),
        "an idle forwarder takes no lease"
    );

    *rig.source.0.lock().unwrap() = Err(CredentialProblem::Malformed);
    forwarder.pass(crate::util::unix_secs()).await;
    let warning = crate::cli::attention::render::push_warning(&rig.home).unwrap();
    assert!(warning.contains("not owner-only"), "{warning}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_access_off_sends_nothing_and_says_so() {
    let mut rig = make_rig().await;
    rig.block(NOW);
    remote_access::set_enabled(&rig.home, false).unwrap();
    let mut forwarder = rig.forwarder();
    let report = forwarder.pass(crate::util::unix_secs()).await;
    assert_eq!(report.state, Some(ForwarderState::RemoteAccessOff));
    assert!(rig.plane.requests().is_empty());
    let warning = crate::cli::attention::render::push_warning(&rig.home).unwrap();
    assert!(warning.contains("Remote Access is off"), "{warning}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_warning_while_a_forwarder_delivers_or_outside_mode_on() {
    let rig = make_rig().await;
    assert!(
        crate::cli::attention::render::push_warning(&rig.home)
            .unwrap()
            .contains("neither Latch Desktop nor the headless owner"),
        "nobody forwarding is reported"
    );
    rig.forwarder().pass(crate::util::unix_secs()).await;
    assert_eq!(crate::cli::attention::render::push_warning(&rig.home), None);
    fs::write(
        rig.directory.path().join("config.toml"),
        "attention.watchdog = \"shadow\"\n",
    )
    .unwrap();
    *rig.source.0.lock().unwrap() = Err(CredentialProblem::NotEnrolled);
    rig.forwarder().pass(crate::util::unix_secs()).await;
    assert_eq!(crate::cli::attention::render::push_warning(&rig.home), None);
}

// ----- the single-forwarder lease ---------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn while_desktop_holds_the_lease_the_headless_owner_never_sends() {
    let mut rig = make_rig().await;
    rig.block(NOW);
    let mut desktop = holder_process();
    let now = crate::util::unix_secs();
    assert!(lease::claim_desktop(
        &rig.home,
        desktop.id(),
        now,
        lease::CLAIM_WAIT
    ));
    let mut forwarder = rig.forwarder();
    for offset in 0..3 {
        let report = forwarder.pass(now + offset).await;
        assert_eq!(report.state, Some(ForwarderState::Standby));
    }
    assert!(rig.plane.requests().is_empty(), "both forwarded");
    assert_eq!(rig.spooled(), 2, "left for Desktop");
    assert_eq!(delivery_problem(&rig.home, now), None);
    let _ = desktop.kill();
    let _ = desktop.wait();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_starting_mid_run_takes_over_with_exactly_one_send_per_entry() {
    let mut rig = make_rig().await;
    let now = crate::util::unix_secs();
    rig.block(now);
    let mut forwarder = rig.forwarder();
    assert_eq!(forwarder.pass(now).await.forwarded, 2);
    assert_eq!(lease::read(&rig.home).unwrap().holder, Holder::Headless);

    // Desktop starts: its poll claims the lease.
    let mut desktop = holder_process();
    assert!(lease::claim_desktop(
        &rig.home,
        desktop.id(),
        now,
        lease::CLAIM_WAIT
    ));
    assert_eq!(rig.next_blocker("req_second", now + 1), 2);
    assert_eq!(
        forwarder.pass(now + 1).await.state,
        Some(ForwarderState::Standby)
    );
    assert_eq!(
        rig.plane.requests().len(),
        2,
        "headless sent the new entries"
    );
    // Desktop reads them (and would send them); the headless owner did not.
    let desktop_reads = super::super::pending_events(&rig.home).unwrap();
    assert_eq!(desktop_reads.len(), 2);
    let sent_by_headless: std::collections::HashSet<_> = rig
        .plane
        .requests()
        .iter()
        .map(|request| request.body["eventId"].as_str().unwrap().to_owned())
        .collect();
    assert!(desktop_reads
        .iter()
        .all(|event| !sent_by_headless.contains(&event.event_id)));
    let _ = desktop.kill();
    let _ = desktop.wait();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_headless_owner_takes_over_when_the_holder_dies() {
    let mut rig = make_rig().await;
    let now = crate::util::unix_secs();
    rig.block(now);
    let mut desktop = holder_process();
    assert!(lease::claim_desktop(
        &rig.home,
        desktop.id(),
        now,
        lease::CLAIM_WAIT
    ));
    let mut forwarder = rig.forwarder();
    assert_eq!(
        forwarder.pass(now).await.state,
        Some(ForwarderState::Standby)
    );
    desktop.kill().unwrap();
    desktop.wait().unwrap();
    let report = forwarder.pass(now + 1).await;
    assert_eq!(report.state, Some(ForwarderState::Forwarding));
    assert_eq!(report.forwarded, 2);
    assert_eq!(lease::read(&rig.home).unwrap().holder, Holder::Headless);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_holder_that_stops_renewing_loses_the_lease_after_the_ttl() {
    let mut rig = make_rig().await;
    let now = crate::util::unix_secs();
    rig.block(now);
    let mut desktop = holder_process();
    assert!(lease::claim_desktop(
        &rig.home,
        desktop.id(),
        now,
        lease::CLAIM_WAIT
    ));
    let mut forwarder = rig.forwarder();
    let later = now + lease::LEASE_TTL.as_secs() - 1;
    assert_eq!(
        forwarder.pass(later).await.state,
        Some(ForwarderState::Standby)
    );
    // Past the TTL the entries have expired too; spool fresh ones.
    let after = now + lease::LEASE_TTL.as_secs();
    rig.next_blocker("req_after", after);
    let report = forwarder.pass(after).await;
    assert_eq!(report.state, Some(ForwarderState::Forwarding));
    let _ = desktop.kill();
    let _ = desktop.wait();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_headless_forwarders_never_both_send() {
    let mut rig = make_rig().await;
    let now = crate::util::unix_secs();
    rig.block(now);
    let mut other = holder_process();
    let mut first = rig.forwarder();
    let mut second = rig.forwarder().with_pid(other.id());
    assert_eq!(first.pass(now).await.forwarded, 2);
    rig.next_blocker("req_more", now);
    assert_eq!(second.pass(now).await.state, Some(ForwarderState::Standby));
    assert_eq!(rig.plane.requests().len(), 2);
    let _ = other.kill();
    let _ = other.wait();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_cannot_claim_while_a_headless_pass_runs() {
    let rig = make_rig().await;
    let now = crate::util::unix_secs();
    let guard = match lease::acquire_headless(&rig.home, std::process::id(), now) {
        lease::Acquire::Granted(guard) => guard,
        _ => panic!("lease not granted"),
    };
    assert!(!lease::claim_desktop(
        &rig.home,
        std::process::id(),
        now,
        std::time::Duration::from_millis(100)
    ));
    drop(guard);
    assert!(lease::claim_desktop(
        &rig.home,
        std::process::id(),
        now,
        std::time::Duration::from_millis(100)
    ));
    assert_eq!(lease::read(&rig.home).unwrap().holder, Holder::Desktop);
}

// ----- startup rescan --------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_startup_rescan_recovers_a_lost_alert_once() {
    let mut rig = make_rig().await;
    let now = crate::util::unix_secs();
    // The engine commits an alertable incident; the producer stops before
    // spooling it (the alert is never pumped).
    rig.see(permission(BLOCKER));
    assert_eq!(rig.spooled(), 0);
    rig.restart();
    assert_eq!(rig.pump(now), 0, "the engine never offers it again");
    assert_eq!(rig.watcher.rescan_incidents(&rig.service, now).len(), 2);
    let mut forwarder = rig.forwarder();
    assert_eq!(forwarder.pass(now).await.forwarded, 2);
    // Another restart: already spooled and sent, nothing new.
    rig.restart();
    assert!(rig
        .watcher
        .rescan_incidents(&rig.service, now + 1)
        .is_empty());
    forwarder.pass(now + 1).await;
    assert_eq!(rig.plane.requests().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_rescan_skips_alerts_already_spooled_and_old_or_quiet_incidents() {
    let mut rig = make_rig().await;
    let now = crate::util::unix_secs();
    // Spooled live, then the incident changes (a higher revision).
    assert_eq!(rig.block(now), 2);
    rig.restart();
    assert!(rig.watcher.rescan_incidents(&rig.service, now).is_empty());

    // An incident last changed before the alert window is not re-alerted.
    let mut rig = make_rig().await;
    rig.see(permission(BLOCKER));
    rig.restart();
    let late = now + super::super::INCIDENT_ALERT_TTL.as_secs() + 5;
    assert!(rig.watcher.rescan_incidents(&rig.service, late).is_empty());

    // Muted and shadow mode: nothing.
    let mut rig = make_rig().await;
    rig.see(permission(BLOCKER));
    rig.service.mute_session(SESSION, true).unwrap();
    assert!(rig.watcher.rescan_incidents(&rig.service, now).is_empty());
    let shadow = service(&attention_dir(&rig.home), WatchdogMode::Shadow);
    rig.service.mute_session(SESSION, false).unwrap();
    assert!(rig.watcher.rescan_incidents(&shadow, now).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_rescan_respects_entries_spooled_before_the_incident_record_existed() {
    let mut rig = make_rig().await;
    let now = crate::util::unix_secs();
    assert_eq!(rig.block(now), 2);
    // A dedupe file as the W8 producer wrote it: event ids only.
    {
        let mut state = rig.watcher.state.lock().unwrap();
        state.persisted.alerted.clear();
        super::super::persist(&rig.home, &state.persisted).unwrap();
    }
    rig.restart();
    assert!(
        rig.watcher.rescan_incidents(&rig.service, now).is_empty(),
        "the same revision is found by its event id"
    );
    // The incident has moved on since it was alerted: the earlier
    // revision's event id still marks it as spooled.
    let mut incident = rig.service.list(&Default::default()).incidents.remove(0);
    let alerted_at = incident.revision;
    incident.revision = alerted_at + 3;
    assert!(rig
        .watcher
        .spool_incident(&incident, incident.revision, now)
        .is_empty());
}

// ----- the production producer and forwarder together -------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_incidents_and_run_forward_one_alert_end_to_end() {
    let mut rig = make_rig().await;
    tokio::spawn(rig.watcher.clone().run_incidents(rig.service.clone()));
    let (stop, stopped) = tokio::sync::watch::channel(false);
    tokio::spawn(rig.forwarder().run(stopped));
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    rig.see(permission(BLOCKER));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while rig.plane.requests().len() < 2 && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tokio::time::sleep(INTERVAL * 2).await;
    assert_eq!(rig.plane.requests().len(), 2, "one request per device");
    let _ = stop.send(true);
}

// ----- pieces ----------------------------------------------------------------

#[test]
fn status_codes_are_classified_like_desktop() {
    assert_eq!(classify(202), Sent::Accepted(202));
    assert_eq!(classify(200), Sent::Accepted(200));
    for permanent in [400, 403, 404, 410, 413, 422] {
        assert_eq!(classify(permanent), Sent::Refused(permanent));
    }
    assert_eq!(classify(401), Sent::Unauthorized);
    for transient in [408, 429, 500, 502, 503, 504] {
        assert_eq!(classify(transient), Sent::Transient(Some(transient)));
    }
}

#[test]
fn backoff_doubles_and_is_bounded() {
    let mut backoff = Backoff::default();
    backoff.fail(0, ForwarderState::BackingOff);
    assert_eq!(backoff.until, BACKOFF_BASE.as_secs());
    backoff.fail(0, ForwarderState::BackingOff);
    assert_eq!(backoff.until, 2 * BACKOFF_BASE.as_secs());
    for _ in 0..40 {
        backoff.fail(0, ForwarderState::BackingOff);
    }
    assert_eq!(backoff.until, BACKOFF_MAX.as_secs());
    backoff.reset();
    assert_eq!(backoff.waiting(0), None);
}

#[test]
fn a_wall_clock_jump_means_the_host_slept() {
    use std::time::Duration;
    assert!(!woke(Duration::from_secs(2), Duration::from_secs(2)));
    assert!(!woke(Duration::from_secs(20), Duration::from_secs(2)));
    assert!(woke(Duration::from_secs(3600), Duration::from_secs(2)));
}

#[test]
fn credentials_are_https_or_loopback_and_never_printed() {
    let token = || Zeroizing::new(TOKEN.to_owned());
    assert!(ForwardingCredential::new("https://control.example", token()).is_ok());
    assert!(ForwardingCredential::new("http://127.0.0.1:9", token()).is_ok());
    assert_eq!(
        ForwardingCredential::new("http://control.example", token()).unwrap_err(),
        CredentialProblem::Malformed
    );
    assert!(
        ForwardingCredential::new("https://control.example", Zeroizing::new(String::new()))
            .is_err()
    );
    let credential = ForwardingCredential::new("https://control.example/api", token()).unwrap();
    assert_eq!(
        credential.base_url.join("v1/attention").unwrap().as_str(),
        "https://control.example/api/v1/attention"
    );
    assert!(!format!("{credential:?}").contains(TOKEN));
}

#[test]
fn the_linux_credential_file_must_be_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let home = LatchHome::new(directory.path());
    let source = HostCredentialsFile::new(&home);
    assert_eq!(source.load().unwrap_err(), CredentialProblem::NotEnrolled);
    let dir = home.remote_access_dir();
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.join(super::credential::HOST_CREDENTIALS_FILE);
    fs::write(
        &path,
        format!(
            r#"{{"address":"https://control.example","accountToken":"acct","deviceID":"dev_x","deviceToken":"{TOKEN}","publicKey":"k"}}"#
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(source.load().unwrap_err(), CredentialProblem::Malformed);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let credential = source.load().unwrap();
    assert_eq!(credential.token.as_str(), TOKEN);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(source.load().unwrap_err(), CredentialProblem::Malformed);
}

// ----- the alert-only forwarding credential file (option B) -------------------

/// A forwarding credential as the control plane mints it.
const FORWARDING: &str =
    "afc_0123456789abcdef0123456789abcdef.00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const REPLACED: &str =
    "afc_fedcba9876543210fedcba9876543210.ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

/// Writes the credential file as Desktop does (`0600` in the `0700`
/// directory) and returns its path.
fn write_credential_file(home: &LatchHome, address: &str, token: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let dir = home.remote_access_dir();
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.join(FORWARDING_CREDENTIAL_FILE);
    let temporary = dir.join(".attention-forwarder.credential.tmp");
    fs::write(
        &temporary,
        serde_json::json!({"version": 1, "address": address, "token": token}).to_string(),
    )
    .unwrap();
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&temporary, &path).unwrap();
    path
}

/// The fake control plane's base URL, as the rig's credential source holds it.
fn plane_address(rig: &Rig) -> String {
    rig.source.0.lock().unwrap().clone().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_minted_credential_file_sends_exactly_one_alert_per_device_with_only_the_headless_owner()
{
    let mut rig = make_rig().await;
    write_credential_file(&rig.home, &plane_address(&rig), FORWARDING);
    let source = Arc::new(ForwardingCredentialFile::new(&rig.home));
    assert_eq!(rig.block(NOW), 2);
    assert!(lease::read(&rig.home).is_none(), "no Desktop lease");
    let mut forwarder = rig.forwarder_with(source);
    let report = forwarder.pass(NOW + 1).await;
    assert_eq!(report.state, Some(ForwarderState::Forwarding));
    assert_eq!(report.forwarded, 2);
    let requests = rig.plane.requests();
    assert_eq!(requests.len(), 2);
    let clients: std::collections::HashSet<_> = requests
        .iter()
        .map(|request| request.body["clientDeviceId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(clients.len(), 2, "one request per device");
    for request in &requests {
        assert_eq!(
            request.authorization.as_deref(),
            Some(format!("Bearer {FORWARDING}").as_str()),
            "sent with the forwarding credential, never a host device token"
        );
    }
    assert_eq!(lease::read(&rig.home).unwrap().holder, Holder::Headless);
    // More passes send nothing more.
    forwarder.pass(NOW + 2).await;
    forwarder.pass(NOW + 3).await;
    assert_eq!(rig.plane.requests().len(), 2);
    assert_eq!(rig.spooled(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_credential_file_never_reaches_a_body_a_log_or_the_status_file() {
    let mut rig = make_rig().await;
    write_credential_file(&rig.home, &plane_address(&rig), FORWARDING);
    let source = Arc::new(ForwardingCredentialFile::new(&rig.home));
    rig.block(NOW);
    let mut forwarder = rig.forwarder_with(source.clone());
    forwarder.pass(NOW + 1).await;
    rig.next_blocker("req_private", NOW + 2);
    rig.plane.answer(&[401]);
    forwarder.pass(NOW + 3).await;
    let secret = FORWARDING.split_once('.').unwrap().1;
    let id = FORWARDING.split_once('.').unwrap().0;
    let requests = rig.plane.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests {
        let body = request.body.to_string();
        assert!(!body.contains(secret) && !body.contains(id), "body: {body}");
        // Only the Authorization header carries it.
        let without_header = request
            .raw
            .replace(&format!("Bearer {FORWARDING}"), "Bearer <credential>");
        assert!(
            !without_header.contains(secret),
            "request: {without_header}"
        );
    }
    let logs = rig.logs.lock().unwrap().join("\n");
    for forbidden in [secret, id, "afc_", "127.0.0.1", FORWARDING_CREDENTIAL_FILE] {
        assert!(!logs.contains(forbidden), "log carries {forbidden}: {logs}");
    }
    let status = fs::read_to_string(status_path(&rig.home)).unwrap();
    assert!(
        !status.contains(secret) && !status.contains(id) && !status.contains("127.0.0.1"),
        "{status}"
    );
    assert!(status.contains("credential_rejected"), "{status}");
    let credential = source.load().unwrap();
    assert!(!format!("{credential:?}").contains(secret));
    assert!(!format!("{source:?}").contains(secret));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_credential_file_is_not_enrolled_and_sends_nothing() {
    let mut rig = make_rig().await;
    rig.block(NOW);
    let source = Arc::new(ForwardingCredentialFile::new(&rig.home));
    assert_eq!(source.load().unwrap_err(), CredentialProblem::NotEnrolled);
    let mut forwarder = rig.forwarder_with(source);
    let report = forwarder.pass(crate::util::unix_secs()).await;
    assert_eq!(report.state, Some(ForwarderState::NotEnrolled));
    assert!(rig.plane.requests().is_empty());
    assert_eq!(rig.spooled(), 2);
    let warning = crate::cli::attention::render::push_warning(&rig.home).unwrap();
    assert!(
        warning.contains("this host has no control-plane enrollment the headless owner can use"),
        "{warning}"
    );
    assert!(lease::read(&rig.home).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_credential_file_with_the_wrong_owner_or_mode_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let mut rig = make_rig().await;
    rig.block(NOW);
    let path = write_credential_file(&rig.home, &plane_address(&rig), FORWARDING);
    let dir = rig.home.remote_access_dir();
    let source = ForwardingCredentialFile::new(&rig.home);
    assert!(source.load().is_ok(), "the well-formed file is accepted");

    // Owned by someone else: the expected owner is injected, so this holds
    // whether or not the test runs as root.
    // SAFETY: geteuid has no preconditions.
    let other = unsafe { libc::geteuid() }.wrapping_add(4242);
    let foreign = Arc::new(ForwardingCredentialFile::new(&rig.home).with_expected_owner(other));
    assert_eq!(foreign.load().unwrap_err(), CredentialProblem::Malformed);
    let mut forwarder = rig.forwarder_with(foreign);
    assert_eq!(
        forwarder.pass(crate::util::unix_secs()).await.state,
        Some(ForwarderState::CredentialInvalid)
    );
    let warning = crate::cli::attention::render::push_warning(&rig.home).unwrap();
    assert!(warning.contains("not owner-only"), "{warning}");

    // Group- or world-readable file, then directory.
    for mode in [0o640, 0o604, 0o644, 0o660, 0o700, 0o400, 0o4600] {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(
            source.load().unwrap_err(),
            CredentialProblem::Malformed,
            "file mode {mode:o}"
        );
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    for mode in [0o750, 0o755, 0o705, 0o1700] {
        fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(
            source.load().unwrap_err(),
            CredentialProblem::Malformed,
            "directory mode {mode:o}"
        );
    }
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(source.load().is_ok());

    // A symlink to a private file elsewhere is refused.
    let elsewhere = rig.directory.path().join("elsewhere.credential");
    fs::rename(&path, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    assert_eq!(source.load().unwrap_err(), CredentialProblem::Malformed);
    fs::remove_file(&path).unwrap();

    // A host device token, a wrong version, junk and an insecure address.
    for (version, address, token) in [
        (1, "https://control.example", TOKEN),
        (
            1,
            "https://control.example",
            "dev_0123456789abcdef0123456789abcdef.00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
        ),
        (2, "https://control.example", FORWARDING),
        (1, "http://control.example", FORWARDING),
    ] {
        write_credential_file(&rig.home, address, token);
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["version"] = version.into();
        fs::write(&path, value.to_string()).unwrap();
        assert_eq!(
            source.load().unwrap_err(),
            CredentialProblem::Malformed,
            "{version} {address}"
        );
    }
    fs::write(&path, "not json").unwrap();
    assert_eq!(source.load().unwrap_err(), CredentialProblem::Malformed);
    assert!(rig.plane.requests().is_empty(), "nothing was ever sent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_401_stops_sending_until_the_credential_file_changes() {
    let mut rig = make_rig().await;
    let address = plane_address(&rig);
    write_credential_file(&rig.home, &address, FORWARDING);
    let source = Arc::new(ForwardingCredentialFile::new(&rig.home));
    rig.block(NOW);
    rig.plane.answer(&[401]);
    let mut forwarder = rig.forwarder_with(source);
    let report = forwarder.pass(NOW + 1).await;
    assert_eq!(report.state, Some(ForwarderState::CredentialRejected));
    assert_eq!(rig.plane.requests().len(), 1, "the pass stops at the 401");
    assert_eq!(rig.spooled(), 2, "nothing acknowledged");
    assert!(crate::cli::attention::render::push_warning(&rig.home)
        .unwrap()
        .contains("refused the headless owner's forwarding credential"));
    assert!(rig
        .logs
        .lock()
        .unwrap()
        .iter()
        .any(|line| line.contains("401")));

    // The same file: never retried, however long it waits.
    for offset in [2, BACKOFF_MAX.as_secs(), 2 * BACKOFF_MAX.as_secs()] {
        let report = forwarder.pass(NOW + 1 + offset).await;
        assert_eq!(report.state, Some(ForwarderState::CredentialRejected));
    }
    // Rewritten with the same token (Desktop rewrote the file unchanged).
    write_credential_file(&rig.home, &address, FORWARDING);
    forwarder.pass(NOW + 5).await;
    assert_eq!(rig.plane.requests().len(), 1, "no retry after a 401");

    // Desktop mints a new one: the next pass sends with it.
    write_credential_file(&rig.home, &address, REPLACED);
    let report = forwarder.pass(NOW + 6).await;
    assert_eq!(report.state, Some(ForwarderState::Forwarding));
    assert_eq!(report.forwarded, 2);
    let requests = rig.plane.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[2].authorization.as_deref(),
        Some(format!("Bearer {REPLACED}").as_str())
    );
    // And a removed file is "not enrolled" again.
    fs::remove_file(
        rig.home
            .remote_access_dir()
            .join(FORWARDING_CREDENTIAL_FILE),
    )
    .unwrap();
    assert_eq!(
        forwarder.pass(NOW + 7).await.state,
        Some(ForwarderState::NotEnrolled)
    );
}

#[test]
fn the_headless_owner_reads_only_the_forwarding_credential_file() {
    let directory = tempfile::tempdir().unwrap();
    let home = LatchHome::new(directory.path());
    // A Linux host credentials file with the full host token is present...
    let dir = home.remote_access_dir();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join(super::credential::HOST_CREDENTIALS_FILE);
        fs::write(
            &path,
            format!(r#"{{"address":"https://control.example","deviceToken":"{TOKEN}"}}"#),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    // ...but the platform source does not use it.
    assert_eq!(
        super::credential::platform_source(&home)
            .load()
            .unwrap_err(),
        CredentialProblem::NotEnrolled
    );
    write_credential_file(&home, "https://control.example", FORWARDING);
    assert_eq!(
        super::credential::platform_source(&home)
            .load()
            .unwrap()
            .token
            .as_str(),
        FORWARDING
    );
}
