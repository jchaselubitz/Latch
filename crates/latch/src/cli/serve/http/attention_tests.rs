//! The attention routes over a real socket: grants (including every refusal),
//! W1 schema conformance of every response, cursor replay and gaps, the long
//! poll, and that acknowledging or muting never changes an incident's status.

use std::net::SocketAddr;
use std::path::Path;

use jsonschema::{Registry, Validator};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::attention::WatchdogMode;
use crate::cli::attention::testing::{clear, observe, permission, service, trust};
use crate::cli::serve::routes::DEVICE_GRANT_HEADER;

const SESSION: &str = "ses_a1";
const ATTENTION: &str = "https://latch.cooperativ.dev/schemas/attention/v1";
const REMOTE: &str = "https://latch.cooperativ.dev/schemas/remote-access/v2";

struct Gateway {
    _dir: tempfile::TempDir,
    address: SocketAddr,
    home: LatchHome,
    service: Option<Service>,
}

async fn gateway(attention: bool) -> Gateway {
    let dir = tempfile::tempdir().expect("temp");
    let home = LatchHome::new(dir.path().join("latch"));
    home.ensure().expect("home");
    let token_file = dir.path().join("serve.token");
    std::fs::write(&token_file, "gateway-token").expect("token");
    let hub = crate::conversation::ConversationHub::new(dir.path().join("hub")).expect("hub");
    let service = attention.then(|| service(&dir.path().join("attention"), WatchdogMode::Shadow));
    let app = match &service {
        Some(service) => test_router_with_attention(
            home.clone(),
            token_file,
            hub,
            dir.path().join("stub-latch"),
            service.clone(),
        ),
        None => test_router(home.clone(), token_file, hub, dir.path().join("stub-latch")),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    Gateway {
        _dir: dir,
        address,
        home,
        service,
    }
}

impl Gateway {
    fn service(&self) -> &Service {
        self.service.as_ref().unwrap()
    }

    /// Opens one workspace-trust incident and returns its id.
    fn open_incident(&self) -> String {
        observe(self.service(), SESSION, 1, trust());
        self.service().list(&Default::default()).incidents[0]
            .incident_id
            .clone()
    }
}

async fn call(
    gateway: &Gateway,
    method: &str,
    target: &str,
    grant: Option<&str>,
    body: &str,
) -> (u16, Value) {
    let grant = grant.map_or_else(String::new, |grant| {
        format!("{DEVICE_GRANT_HEADER}: {grant}\r\n")
    });
    let request = format!(
        "{method} {target} HTTP/1.1\r\nHost: gateway\r\nAuthorization: Bearer gateway-token\r\nContent-Type: application/json\r\nConnection: close\r\n{grant}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(gateway.address)
        .await
        .expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read");
    let text = String::from_utf8_lossy(&response).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .expect("status line");
    let body = text.split("\r\n\r\n").nth(1).unwrap_or_default();
    let body = if body.trim_start().starts_with('{') {
        serde_json::from_str(body).unwrap_or(Value::Null)
    } else {
        // A chunked body: take the one JSON document between the sizes.
        body.lines()
            .find(|line| line.trim_start().starts_with('{'))
            .and_then(|line| serde_json::from_str(line).ok())
            .unwrap_or(Value::Null)
    };
    (status, body)
}

fn validator(name: &str) -> Validator {
    let mut registry = Registry::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for directory in ["schemas/attention/v1", "schemas/remote-access/v2"] {
        for entry in std::fs::read_dir(root.join(directory)).unwrap() {
            let path = entry.unwrap().path();
            let schema: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let id = schema["$id"].as_str().unwrap().to_owned();
            registry = registry.add(id, schema).unwrap();
        }
    }
    let registry = registry.prepare().unwrap();
    let id = if name.contains("://") {
        name.to_owned()
    } else {
        format!("{ATTENTION}/{name}.schema.json")
    };
    jsonschema::options()
        .with_registry(&registry)
        .build(&json!({ "$ref": id }))
        .unwrap()
}

fn assert_valid(schema: &str, value: &Value) {
    let errors: Vec<_> = validator(schema)
        .iter_errors(value)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{schema}: {errors:?}\n{value}");
}

#[tokio::test]
async fn every_response_validates_against_the_w1_schemas() {
    let gateway = gateway(true).await;
    let id = gateway.open_incident();

    let (status, list) = call(&gateway, "GET", "/v2/attention", Some("observe"), "").await;
    assert_eq!(status, 200, "{list}");
    assert_valid("attention-list", &list);
    assert_eq!(list["incidents"][0]["incidentId"], id);

    let (status, one) = call(
        &gateway,
        "GET",
        &format!("/v2/attention/{id}"),
        Some("observe"),
        "",
    )
    .await;
    assert_eq!(status, 200, "{one}");
    assert_valid("attention-incident", &one);
    assert_eq!(one["incidentId"], id);

    let (status, history) = call(
        &gateway,
        "GET",
        "/v2/attention/history",
        Some("observe"),
        "",
    )
    .await;
    assert_eq!(status, 200, "{history}");
    assert_valid("attention-history", &history);

    let (status, prefs) = call(
        &gateway,
        "GET",
        "/v2/attention/preferences",
        Some("observe"),
        "",
    )
    .await;
    assert_eq!(status, 200, "{prefs}");
    assert_valid("attention-preferences", &prefs);
    assert_eq!(prefs["completionAlertsEnabled"], true);

    let (status, page) = call(&gateway, "GET", "/v2/attention/events", Some("observe"), "").await;
    assert_eq!(status, 200, "{page}");
    assert_valid("attention-snapshot", &page);
    assert_eq!(page["gap"], false);

    let (status, acked) = call(
        &gateway,
        "POST",
        &format!("/v2/attention/{id}/acknowledge"),
        Some("interact"),
        "{}",
    )
    .await;
    assert_eq!(status, 200, "{acked}");
    assert_valid("attention-incident", &acked);

    let (status, muted) = call(
        &gateway,
        "PUT",
        &format!("/v2/attention/sessions/{SESSION}/mute"),
        Some("control"),
        r#"{"muted":true}"#,
    )
    .await;
    assert_eq!(status, 200, "{muted}");
    assert_valid("attention-preferences", &muted);

    let (status, watched) = call(
        &gateway,
        "PUT",
        &format!("/v2/attention/sessions/{SESSION}/watch"),
        Some("control"),
        r#"{"agent":"claude"}"#,
    )
    .await;
    assert_eq!(status, 200, "{watched}");
    assert_valid("attention-preferences", &watched);

    let (status, completions_off) = call(
        &gateway,
        "PUT",
        "/v2/attention/preferences/completion-alerts",
        Some("control"),
        r#"{"enabled":false}"#,
    )
    .await;
    assert_eq!(status, 200, "{completions_off}");
    assert_valid("attention-preferences", &completions_off);
    assert_eq!(completions_off["completionAlertsEnabled"], false);
    assert_eq!(completions_off["mutedSessions"], watched["mutedSessions"]);
    assert_eq!(
        completions_off["explicitWatches"],
        watched["explicitWatches"]
    );

    let mut legacy_preferences = muted;
    legacy_preferences
        .as_object_mut()
        .unwrap()
        .remove("completionAlertsEnabled");
    let (status, stored) = call(
        &gateway,
        "PUT",
        "/v2/attention/preferences",
        Some("control"),
        &legacy_preferences.to_string(),
    )
    .await;
    assert_eq!(status, 200, "{stored}");
    assert_valid("attention-preferences", &stored);
    assert_eq!(stored["completionAlertsEnabled"], false);
}

/// Every attention route, the grant it needs, and a request that is valid at
/// that grant. `{id}` is the open incident.
fn matrix(id: &str, preferences: &Value) -> Vec<(&'static str, String, &'static str, String)> {
    vec![
        ("GET", "/v2/attention".into(), "observe", String::new()),
        (
            "GET",
            "/v2/attention/history".into(),
            "observe",
            String::new(),
        ),
        (
            "GET",
            "/v2/attention/events".into(),
            "observe",
            String::new(),
        ),
        (
            "GET",
            "/v2/attention/preferences".into(),
            "observe",
            String::new(),
        ),
        (
            "GET",
            format!("/v2/attention/{id}"),
            "observe",
            String::new(),
        ),
        (
            "POST",
            format!("/v2/attention/{id}/acknowledge"),
            "interact",
            "{}".into(),
        ),
        (
            "PUT",
            "/v2/attention/preferences".into(),
            "control",
            preferences.to_string(),
        ),
        (
            "PUT",
            "/v2/attention/preferences/completion-alerts".into(),
            "control",
            r#"{"enabled":true}"#.into(),
        ),
        (
            "PUT",
            format!("/v2/attention/sessions/{SESSION}/mute"),
            "control",
            r#"{"muted":true}"#.into(),
        ),
        (
            "PUT",
            format!("/v2/attention/sessions/{SESSION}/watch"),
            "control",
            r#"{"agent":null}"#.into(),
        ),
        (
            "POST",
            "/v2/attention/clear".into(),
            "control",
            r#"{"scope":"history"}"#.into(),
        ),
    ]
}

#[tokio::test]
async fn each_route_needs_exactly_its_grant() {
    let gateway = gateway(true).await;
    let id = gateway.open_incident();
    let rank = |grant: &str| match grant {
        "observe" => 0,
        "interact" => 1,
        _ => 2,
    };
    let (_, preferences) = call(
        &gateway,
        "GET",
        "/v2/attention/preferences",
        Some("observe"),
        "",
    )
    .await;
    for (method, target, needs, body) in matrix(&id, &preferences) {
        for grant in ["observe", "interact", "control"] {
            let (status, report) = call(&gateway, method, &target, Some(grant), &body).await;
            if rank(grant) < rank(needs) {
                assert_eq!(status, 403, "{method} {target} at {grant}: {report}");
                assert!(report.get("incidents").is_none() && report.get("incidentId").is_none());
            } else {
                assert!(
                    status == 200,
                    "{method} {target} at {grant} should be allowed: {status} {report}"
                );
            }
        }
        // A loopback request with no grant header is the local owner: Control.
        let (status, report) = call(&gateway, method, &target, None, &body).await;
        assert_eq!(status, 200, "{method} {target} on loopback: {report}");
    }
}

#[tokio::test]
async fn an_unknown_grant_or_a_missing_token_gets_nothing() {
    let gateway = gateway(true).await;
    let id = gateway.open_incident();
    for target in ["/v2/attention", &format!("/v2/attention/{id}")] {
        let (status, body) = call(&gateway, "GET", target, Some("root"), "").await;
        assert!(status == 400 || status == 401 || status == 403, "{status}");
        assert!(body.get("incidents").is_none() && body.get("incidentId").is_none());
    }
    let request = b"GET /v2/attention HTTP/1.1\r\nHost: gateway\r\nConnection: close\r\n\r\n";
    let mut stream = tokio::net::TcpStream::connect(gateway.address)
        .await
        .unwrap();
    stream.write_all(request).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 401"), "{response}");
    assert!(!response.contains("incidents"));
}

#[tokio::test]
async fn wrong_methods_and_malformed_requests_are_refused() {
    let gateway = gateway(true).await;
    let id = gateway.open_incident();
    for (method, target) in [
        ("POST", "/v2/attention".to_owned()),
        ("DELETE", format!("/v2/attention/{id}")),
        ("GET", "/v2/attention/clear".to_owned()),
        ("GET", format!("/v2/attention/{id}/acknowledge")),
        ("PUT", "/v2/attention/events".to_owned()),
    ] {
        let (status, _) = call(&gateway, method, &target, Some("control"), "{}").await;
        assert!(
            status == 404 || status == 405,
            "{method} {target}: {status}"
        );
    }
    for (method, target, body) in [
        ("POST", "/v2/attention/clear", ""),
        ("POST", "/v2/attention/clear", "{}"),
        ("POST", "/v2/attention/clear", r#"{"scope":"everything"}"#),
        (
            "POST",
            "/v2/attention/clear",
            r#"{"scope":"all","extra":1}"#,
        ),
        ("PUT", "/v2/attention/preferences", "[]"),
        ("PUT", "/v2/attention/preferences", r#"{"unknown":1}"#),
        ("PUT", "/v2/attention/sessions/ses_a1/mute", "{}"),
        (
            "PUT",
            "/v2/attention/sessions/not-a-session/mute",
            r#"{"muted":true}"#,
        ),
        (
            "PUT",
            "/v2/attention/sessions/ses_a1/watch",
            r#"{"agent":"gemini"}"#,
        ),
        ("GET", "/v2/attention?status=bogus", ""),
        ("GET", "/v2/attention/events?limit=0", ""),
        ("GET", "/v2/attention/events?after=garbage", ""),
    ] {
        let (status, report) = call(&gateway, method, target, Some("control"), body).await;
        assert_eq!(status, 400, "{method} {target} {body}: {report}");
        assert!(report["error"].is_string() || report["code"].is_string() || report.is_object());
    }
    let (status, report) = call(
        &gateway,
        "GET",
        "/v2/attention/inc_missing",
        Some("observe"),
        "",
    )
    .await;
    assert_eq!(status, 404, "{report}");
    let (status, _) = call(
        &gateway,
        "POST",
        "/v2/attention/inc_missing/acknowledge",
        Some("interact"),
        "{}",
    )
    .await;
    assert_eq!(status, 404);
    let (status, _) = call(
        &gateway,
        "POST",
        &format!("/v2/attention/{id}/acknowledge"),
        Some("interact"),
        r#"{"note":"free text"}"#,
    )
    .await;
    assert_eq!(status, 400, "a note is a code, never free text");
}

#[tokio::test]
async fn acknowledging_or_muting_changes_no_status_and_hides_nothing() {
    let gateway = gateway(true).await;
    let id = gateway.open_incident();
    let (_, before) = call(
        &gateway,
        "GET",
        &format!("/v2/attention/{id}"),
        Some("observe"),
        "",
    )
    .await;
    assert_eq!(before["status"], "open");

    let (status, acked) = call(
        &gateway,
        "POST",
        &format!("/v2/attention/{id}/acknowledge"),
        Some("interact"),
        "{}",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(acked["status"], "open");
    assert_eq!(acked["incidentId"], id);

    let (status, _) = call(
        &gateway,
        "PUT",
        &format!("/v2/attention/sessions/{SESSION}/mute"),
        Some("control"),
        r#"{"muted":true}"#,
    )
    .await;
    assert_eq!(status, 200);
    let (_, list) = call(&gateway, "GET", "/v2/attention", Some("observe"), "").await;
    assert_eq!(list["incidents"].as_array().unwrap().len(), 1);
    assert_eq!(list["incidents"][0]["incidentId"], id);
    assert_eq!(list["incidents"][0]["status"], "open");
    let (_, prefs) = call(
        &gateway,
        "GET",
        "/v2/attention/preferences",
        Some("observe"),
        "",
    )
    .await;
    assert!(prefs.to_string().contains(SESSION), "{prefs}");
}

#[tokio::test]
async fn a_resolved_incident_is_history_and_cannot_be_acknowledged() {
    let gateway = gateway(true).await;
    let id = gateway.open_incident();
    clear(gateway.service(), SESSION, 2, &trust());
    let (_, list) = call(&gateway, "GET", "/v2/attention", Some("observe"), "").await;
    assert!(list["incidents"].as_array().unwrap().is_empty(), "{list}");
    let (_, history) = call(
        &gateway,
        "GET",
        "/v2/attention/history",
        Some("observe"),
        "",
    )
    .await;
    assert_eq!(history["incidents"][0]["incidentId"], id);
    let (status, one) = call(
        &gateway,
        "GET",
        &format!("/v2/attention/{id}"),
        Some("observe"),
        "",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(one["status"], "resolved");
    let (status, body) = call(
        &gateway,
        "POST",
        &format!("/v2/attention/{id}/acknowledge"),
        Some("interact"),
        "{}",
    )
    .await;
    assert_eq!(status, 409, "{body}");
}

#[tokio::test]
async fn cursor_replay_and_gaps_work_over_http() {
    let gateway = gateway(true).await;
    gateway.open_incident();
    let (_, page) = call(&gateway, "GET", "/v2/attention/events", Some("observe"), "").await;
    let events = page["events"].as_array().unwrap().clone();
    assert_eq!(events.len(), 1, "{page}");
    let cursor = page["cursor"].as_str().unwrap().to_owned();

    // Nothing after the newest cursor.
    let (_, empty) = call(
        &gateway,
        "GET",
        &format!("/v2/attention/events?after={cursor}"),
        Some("observe"),
        "",
    )
    .await;
    assert_eq!(empty["gap"], false);
    assert!(empty["events"].as_array().unwrap().is_empty());

    // A new event replays from the old cursor.
    observe(gateway.service(), "ses_b2", 2, permission("req-1"));
    let (_, replay) = call(
        &gateway,
        "GET",
        &format!("/v2/attention/events?after={cursor}"),
        Some("observe"),
        "",
    )
    .await;
    assert_valid("attention-snapshot", &replay);
    assert_eq!(replay["gap"], false);
    assert_eq!(replay["events"].as_array().unwrap().len(), 1, "{replay}");

    // Clearing everything starts a new epoch: the old cursor gets a gap with
    // a snapshot.
    let (status, report) = call(
        &gateway,
        "POST",
        "/v2/attention/clear",
        Some("control"),
        r#"{"scope":"all"}"#,
    )
    .await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["scope"], "all");
    assert_eq!(report["epochChanged"], true);
    let (status, gap) = call(
        &gateway,
        "GET",
        &format!("/v2/attention/events?after={cursor}"),
        Some("observe"),
        "",
    )
    .await;
    assert_eq!(status, 200);
    assert_valid("attention-snapshot", &gap);
    assert_eq!(gap["gap"], true);
    assert_eq!(gap["gapReason"], "epoch_changed");
    assert!(gap["snapshot"]["incidents"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_long_poll_answers_when_an_event_arrives_and_otherwise_at_its_deadline() {
    let gateway = gateway(true).await;
    gateway.open_incident();
    let (_, page) = call(&gateway, "GET", "/v2/attention/events", Some("observe"), "").await;
    let cursor = page["cursor"].as_str().unwrap().to_owned();

    let started = std::time::Instant::now();
    let (_, quiet) = call(
        &gateway,
        "GET",
        &format!("/v2/attention/events?after={cursor}&wait=1"),
        Some("observe"),
        "",
    )
    .await;
    assert!(started.elapsed() >= std::time::Duration::from_millis(900));
    assert!(quiet["events"].as_array().unwrap().is_empty());

    let service = gateway.service().clone();
    let producer = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        observe(&service, "ses_b2", 2, permission("req-9"));
    });
    let started = std::time::Instant::now();
    let (_, news) = call(
        &gateway,
        "GET",
        &format!("/v2/attention/events?after={cursor}&wait=10"),
        Some("observe"),
        "",
    )
    .await;
    producer.await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(news["events"].as_array().unwrap().len(), 1, "{news}");
}

#[tokio::test]
async fn without_an_engine_every_attention_route_is_unavailable() {
    let gateway = gateway(false).await;
    for (method, target, grant, body) in matrix("inc_x", &json!({})) {
        let (status, report) = call(&gateway, method, &target, Some(grant), &body).await;
        assert_eq!(status, 503, "{method} {target}: {report}");
        assert_eq!(report["error"], "attention_unavailable", "{report}");
    }
    let (_, capabilities) = call(&gateway, "GET", "/v2/capabilities", Some("observe"), "").await;
    assert!(
        capabilities["features"]
            .get("attention")
            .is_none_or(Value::is_null),
        "{capabilities}"
    );
}

#[tokio::test]
async fn the_capability_and_the_session_row_carry_attention() {
    let gateway = gateway(true).await;
    let (_, capabilities) = call(&gateway, "GET", "/v2/capabilities", Some("observe"), "").await;
    assert_eq!(capabilities["features"]["attention"], 1);
    let mut document = capabilities.clone();
    document["gatewayInstanceId"] = json!("gw-0123abcd-4567");
    assert_valid(
        &format!("{REMOTE}/gateway-capabilities.schema.json"),
        &document,
    );

    let id = crate::session::paths::SessionId::parse(SESSION).unwrap();
    let paths = gateway.home.session(&id);
    paths.ensure().unwrap();
    let meta = json!({
        "format_version":1, "id":SESSION, "name":"one", "cwd":"/tmp",
        "command_label":"test", "created_at":"2026-11-22T00:00:00Z",
        "initial_size":{"cols":80,"rows":24}
    });
    std::fs::write(paths.meta(), serde_json::to_vec(&meta).unwrap()).unwrap();
    gateway.open_incident();
    let (status, sessions) = call(&gateway, "GET", "/v2/sessions", Some("observe"), "").await;
    assert_eq!(status, 200, "{sessions}");
    let row = &sessions["sessions"][0];
    assert_eq!(row["attention"]["category"], "needs_input", "{row}");
    assert_eq!(
        row["attention"]["summaryCode"],
        "waiting_for_directory_trust"
    );
    assert_valid(&format!("{REMOTE}/session-list.schema.json"), &sessions);
}
