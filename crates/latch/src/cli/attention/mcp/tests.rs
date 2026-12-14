//! The MCP server against a real engine in a temporary store: the protocol,
//! the grant matrix, session filters, and the HTTP endpoint's boundaries.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::{json, Value};

use super::*;
use crate::attention::contract::{AttentionActorKind, AttentionNoteCode, AttentionStatus};
use crate::attention::WatchdogMode;
use crate::cli::attention::testing::{observe, permission, service, trust};

struct Fixture {
    _dir: tempfile::TempDir,
    service: Service,
}

/// Two sessions, each with one open incident.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let service = service(dir.path(), WatchdogMode::Shadow);
    observe(&service, "ses_a1", 1, trust());
    observe(&service, "ses_b2", 2, permission("req-1"));
    Fixture { _dir: dir, service }
}

impl Fixture {
    fn destination(&self, observe: bool, manage: bool, sessions: &[&str]) -> (String, String) {
        let sessions: Vec<String> = sessions.iter().map(|s| (*s).to_owned()).collect();
        let created = self
            .service
            .add_mcp_destination(observe, manage, sessions.is_empty(), &sessions)
            .unwrap();
        (created.destination.destination_id, created.token.unwrap())
    }

    fn incident_of(&self, session: &str) -> String {
        self.service
            .list(&crate::attention::ListFilter::default())
            .incidents
            .into_iter()
            .find(|incident| incident.session_ref == session)
            .unwrap()
            .incident_id
    }

    fn client(&self, destination: &str) -> Client {
        let server = Server::new(ServiceBackend::new(self.service.clone()));
        let mut client = Client {
            server,
            destination: destination.to_owned(),
            session: Session::handshake(),
            next: 0,
        };
        let init = client.rpc(
            "initialize",
            json!({ "protocolVersion": PROTOCOL_VERSION, "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }),
        );
        assert_eq!(init["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert!(client
            .notify("notifications/initialized", json!({}))
            .is_none());
        client
    }
}

struct Client {
    server: Server<ServiceBackend>,
    destination: String,
    session: Session,
    next: i64,
}

impl Client {
    fn send(&mut self, message: Value) -> Option<Value> {
        self.server
            .handle(&self.destination, &mut self.session, message)
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        let reply = self
            .send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .expect("a request is answered");
        assert_eq!(reply["id"], id);
        assert_eq!(reply["jsonrpc"], "2.0");
        reply
    }

    fn notify(&mut self, method: &str, params: Value) -> Option<Value> {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.rpc(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
    }

    fn tool_names(&mut self) -> Vec<String> {
        let reply = self.rpc("tools/list", json!({}));
        reply["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("{reply}"))
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn structured(reply: &Value) -> &Value {
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let structured = &reply["result"]["structuredContent"];
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(&serde_json::from_str::<Value>(text).unwrap(), structured);
    structured
}

fn access_code(reply: &Value) -> &str {
    assert_eq!(reply["error"]["code"], ACCESS_DENIED, "{reply}");
    reply["error"]["data"]["code"].as_str().unwrap()
}

fn tool_error(reply: &Value) -> String {
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Keys that would carry captured content if they ever appeared.
const FORBIDDEN_KEYS: &[&str] = &[
    "text",
    "screen",
    "rows",
    "cwd",
    "directory",
    "dir",
    "path",
    "command",
    "commandLabel",
    "argv",
    "name",
    "title",
    "transcript",
    "message",
    "url",
    "env",
    "output",
];

fn assert_metadata_only(value: &Value) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                assert!(
                    !FORBIDDEN_KEYS.contains(&key.as_str()),
                    "forbidden key {key} in {value}"
                );
                assert_metadata_only(inner);
            }
        }
        Value::Array(items) => items.iter().for_each(assert_metadata_only),
        Value::String(text) if text.starts_with("latch.") => {}
        Value::String(text) => {
            assert!(!text.contains('/'), "a path-like string {text:?}");
            assert!(text.len() <= 200, "free text {text:?}");
        }
        _ => {}
    }
}

#[test]
fn the_handshake_negotiates_the_revision_and_gates_everything_but_ping() {
    let fixture = fixture();
    let (destination, _) = fixture.destination(true, false, &[]);
    let server = Server::new(ServiceBackend::new(fixture.service.clone()));
    let mut session = Session::handshake();
    let mut send = |message: Value| server.handle(&destination, &mut session, message);

    let early = send(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).unwrap();
    assert_eq!(early["error"]["code"], INVALID_REQUEST);
    let ping = send(json!({"jsonrpc":"2.0","id":2,"method":"ping"})).unwrap();
    assert_eq!(ping["result"], json!({}));
    let modern = send(json!({"jsonrpc":"2.0","id":3,"method":"server/discover"})).unwrap();
    assert_eq!(modern["error"]["code"], METHOD_NOT_FOUND);
    let missing = send(json!({"jsonrpc":"2.0","id":4,"method":"initialize","params":{}})).unwrap();
    assert_eq!(missing["error"]["code"], INVALID_PARAMS);

    let older = send(json!({"jsonrpc":"2.0","id":5,"method":"initialize","params":{"protocolVersion":"2025-06-18"}})).unwrap();
    assert_eq!(older["result"]["protocolVersion"], "2025-06-18");
    let unknown = send(json!({"jsonrpc":"2.0","id":"six","method":"initialize","params":{"protocolVersion":"1900-01-01"}})).unwrap();
    assert_eq!(unknown["id"], "six");
    let result = &unknown["result"];
    assert_eq!(result["protocolVersion"], PROTOCOL_VERSION);
    assert_eq!(
        result["capabilities"],
        json!({"tools": {"listChanged": false}, "events": {}})
    );
    assert_eq!(result["serverInfo"]["name"], SERVER_NAME);
    assert!(result["instructions"]
        .as_str()
        .unwrap()
        .contains("approves nothing"));

    let listed = send(json!({"jsonrpc":"2.0","id":7,"method":"tools/list"})).unwrap();
    assert!(listed["result"]["tools"].is_array(), "{listed}");
}

#[test]
fn malformed_messages_get_json_rpc_errors_and_notifications_get_nothing() {
    let fixture = fixture();
    let (destination, _) = fixture.destination(true, false, &[]);
    let mut client = fixture.client(&destination);
    for (message, code) in [
        (
            json!([{"jsonrpc":"2.0","id":1,"method":"ping"}]),
            INVALID_REQUEST,
        ),
        (json!("ping"), INVALID_REQUEST),
        (json!({"id":1,"method":"ping"}), INVALID_REQUEST),
        (
            json!({"jsonrpc":"1.0","id":1,"method":"ping"}),
            INVALID_REQUEST,
        ),
        (
            json!({"jsonrpc":"2.0","id":{"x":1},"method":"ping"}),
            INVALID_REQUEST,
        ),
        (
            json!({"jsonrpc":"2.0","id":1.5,"method":"ping"}),
            INVALID_REQUEST,
        ),
        (json!({"jsonrpc":"2.0","id":1}), INVALID_REQUEST),
        (json!({"jsonrpc":"2.0","id":1,"method":7}), INVALID_REQUEST),
        (
            json!({"jsonrpc":"2.0","id":1,"method":"ping","params":[1]}),
            INVALID_PARAMS,
        ),
        (
            json!({"jsonrpc":"2.0","id":1,"method":"resources/list"}),
            METHOD_NOT_FOUND,
        ),
        (
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{}}),
            INVALID_PARAMS,
        ),
        (
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_attention","arguments":[1]}}),
            INVALID_PARAMS,
        ),
    ] {
        let reply = client.send(message.clone()).expect("answered");
        assert_eq!(reply["error"]["code"], code, "{message} -> {reply}");
    }
    assert!(client
        .notify("notifications/cancelled", json!({"requestId": 1}))
        .is_none());
    assert!(client.notify("notifications/whatever", json!({})).is_none());
    assert!(client
        .send(json!({"jsonrpc":"2.0","id":9,"result":{}}))
        .is_none());
}

#[test]
fn grant_matrix_no_grant_observe_only_and_observe_with_manage() {
    let fixture = fixture();
    let incident = fixture.incident_of("ses_a1");

    // No grant: nothing is listed, and nothing may be called.
    let (none, _) = fixture.destination(false, false, &[]);
    let mut client = fixture.client(&none);
    assert!(client.tool_names().is_empty());
    for tool in ["list_attention", "list_sessions", "get_attention_history"] {
        let reply = client.call(tool, json!({}));
        assert_eq!(access_code(&reply), "grant_required");
        assert_eq!(reply["error"]["data"]["grant"], "observeIncidents");
    }
    let reply = client.call("acknowledge_attention", json!({"incidentId": incident}));
    assert_eq!(reply["error"]["data"]["grant"], "manageIncidents");

    // Observe only: the read tools, annotated read-only; no acknowledgement.
    let (observer, _) = fixture.destination(true, false, &[]);
    let mut client = fixture.client(&observer);
    let tools = client.rpc("tools/list", json!({}))["result"]["tools"].clone();
    let names: Vec<_> = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "list_attention",
            "get_attention",
            "get_attention_history",
            "get_attention_events",
            "list_sessions"
        ]
    );
    for tool in tools.as_array().unwrap() {
        assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }
    let reply = client.call("acknowledge_attention", json!({"incidentId": incident}));
    assert_eq!(access_code(&reply), "grant_required");
    assert!(fixture
        .service
        .incident(&incident)
        .unwrap()
        .acknowledgements
        .is_empty());

    // Observe and manage: acknowledging records the agent as investigating
    // and changes nothing else.
    let (manager, _) = fixture.destination(true, true, &[]);
    let mut client = fixture.client(&manager);
    let names = client.tool_names();
    assert_eq!(
        names.last().map(String::as_str),
        Some("acknowledge_attention")
    );
    let tools = client.rpc("tools/list", json!({}))["result"]["tools"].clone();
    let ack = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "acknowledge_attention")
        .unwrap();
    assert_eq!(ack["annotations"]["readOnlyHint"], false);
    assert_eq!(ack["annotations"]["destructiveHint"], false);
    let before = fixture.service.incident(&incident).unwrap();
    let reply = client.call("acknowledge_attention", json!({"incidentId": incident}));
    let after = structured(&reply).clone();
    assert_eq!(after["status"], "open");
    assert_eq!(after["muted"], before.muted);
    assert_eq!(
        after["urgency"],
        serde_json::to_value(before.urgency).unwrap()
    );
    assert_eq!(after["humanAction"], before.human_action);
    let stored = fixture.service.incident(&incident).unwrap();
    assert_eq!(stored.status, AttentionStatus::Open);
    let ack = &stored.acknowledgements[0];
    assert_eq!(ack.actor_kind, AttentionActorKind::Agent);
    assert_eq!(ack.actor_ref, manager);
    assert_eq!(ack.note, Some(AttentionNoteCode::Investigating));

    // No tool can inspect or drive a terminal, whatever it is called.
    for tool in [
        "read_terminal",
        "send_input",
        "get_screen",
        "attach_session",
        "control_session",
    ] {
        let reply = client.call(tool, json!({}));
        assert_eq!(reply["error"]["code"], INVALID_PARAMS, "{tool}");
    }
}

#[test]
fn manage_without_observe_acknowledges_without_reading() {
    let fixture = fixture();
    let incident = fixture.incident_of("ses_a1");
    let (manager, _) = fixture.destination(false, true, &[]);
    let mut client = fixture.client(&manager);
    assert_eq!(client.tool_names(), ["acknowledge_attention"]);
    let reply = client.call("acknowledge_attention", json!({"incidentId": incident}));
    assert_eq!(
        structured(&reply),
        &json!({"schema": "latch.mcp.acknowledged/1", "protocolVersion": 1, "incidentId": incident, "acknowledged": true})
    );
}

#[test]
fn pause_is_an_explicit_error_and_revocation_applies_to_the_next_request() {
    let fixture = fixture();
    let (destination, _) = fixture.destination(true, true, &[]);
    let mut client = fixture.client(&destination);
    structured(&client.call("list_attention", json!({})));

    fixture
        .service
        .set_destination_state(&destination, AttentionDestinationState::Paused)
        .unwrap();
    assert_eq!(
        access_code(&client.call("list_attention", json!({}))),
        "destination_paused"
    );
    assert_eq!(
        access_code(&client.rpc("tools/list", json!({}))),
        "destination_paused"
    );

    fixture
        .service
        .set_destination_state(&destination, AttentionDestinationState::Active)
        .unwrap();
    structured(&client.call("list_attention", json!({})));

    fixture
        .service
        .set_destination_state(&destination, AttentionDestinationState::Revoked)
        .unwrap();
    assert_eq!(
        access_code(&client.call("list_attention", json!({}))),
        "destination_revoked"
    );

    let mut stranger = fixture.client("dst_unknown");
    assert_eq!(
        access_code(&stranger.call("list_attention", json!({}))),
        "destination_not_found"
    );
}

#[test]
fn the_session_filter_limits_every_tool() {
    let fixture = fixture();
    let mine = fixture.incident_of("ses_a1");
    let other = fixture.incident_of("ses_b2");
    let (destination, _) = fixture.destination(true, true, &["ses_a1"]);
    let mut client = fixture.client(&destination);

    let list = client.call("list_attention", json!({}));
    let incidents = structured(&list)["incidents"].as_array().unwrap().clone();
    assert_eq!(incidents.len(), 1);
    assert_eq!(incidents[0]["sessionRef"], "ses_a1");
    let asked = client.call("list_attention", json!({"sessions": ["ses_b2"]}));
    assert!(structured(&asked)["incidents"]
        .as_array()
        .unwrap()
        .is_empty());

    structured(&client.call("get_attention", json!({"incidentId": mine})));
    let hidden = tool_error(&client.call("get_attention", json!({"incidentId": other})));
    let absent = tool_error(&client.call("get_attention", json!({"incidentId": "inc_absent"})));
    assert!(hidden.starts_with("not_found"), "{hidden}");
    assert_eq!(
        hidden.replace(&other, "X"),
        absent.replace("inc_absent", "X"),
        "out of scope reads exactly like absent"
    );

    let refused = tool_error(&client.call("acknowledge_attention", json!({"incidentId": other})));
    assert!(refused.starts_with("not_found"));
    assert!(fixture
        .service
        .incident(&other)
        .unwrap()
        .acknowledgements
        .is_empty());

    let events = client.call("get_attention_events", json!({}));
    let events = structured(&events)["events"].as_array().unwrap().clone();
    assert!(!events.is_empty());
    assert!(events.iter().all(|event| event["sessionRef"] == "ses_a1"));

    let gap = client.call("get_attention_events", json!({"after": "otherepoch:1"}));
    let gap = structured(&gap);
    assert_eq!(gap["gap"], true);
    let snapshot = gap["snapshot"]["incidents"].as_array().unwrap();
    assert!(snapshot
        .iter()
        .all(|incident| incident["sessionRef"] == "ses_a1"));

    let sessions = client.call("list_sessions", json!({}));
    let rows = structured(&sessions)["sessions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["sessionRef"], "ses_a1");
    assert_eq!(rows[0]["openIncidents"], 1);
    assert_eq!(rows[0]["attention"]["incidentId"], mine.as_str());
}

#[test]
fn events_resume_after_a_cursor_and_an_unservable_cursor_gets_a_snapshot() {
    let fixture = fixture();
    let (destination, _) = fixture.destination(true, true, &[]);
    let mut client = fixture.client(&destination);
    let list = client.call("list_attention", json!({}));
    let as_of = structured(&list)["asOf"].as_str().unwrap().to_owned();

    let quiet = client.call("get_attention_events", json!({"after": as_of}));
    assert!(structured(&quiet)["events"].as_array().unwrap().is_empty());

    let incident = fixture.incident_of("ses_b2");
    structured(&client.call("acknowledge_attention", json!({"incidentId": incident})));
    let page = client.call("get_attention_events", json!({"after": as_of, "limit": 10}));
    let page = structured(&page).clone();
    let events = page["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "acknowledged");
    assert_eq!(events[0]["incidentId"], incident.as_str());
    let again = client.call("get_attention_events", json!({"after": page["cursor"]}));
    assert!(structured(&again)["events"].as_array().unwrap().is_empty());

    let gap = client.call("get_attention_events", json!({"after": "ffffffff:1"}));
    let gap = structured(&gap);
    assert_eq!(gap["gap"], true);
    assert_eq!(gap["snapshot"]["incidents"].as_array().unwrap().len(), 2);
    let invalid = tool_error(&client.call("get_attention_events", json!({"after": "nonsense"})));
    assert!(invalid.starts_with("invalid_cursor"), "{invalid}");
}

#[test]
fn arguments_are_validated_and_results_carry_metadata_only() {
    let fixture = fixture();
    let (destination, _) = fixture.destination(true, true, &[]);
    let mut client = fixture.client(&destination);
    for (tool, arguments) in [
        ("list_attention", json!({"directory": "/tmp"})),
        ("list_attention", json!({"status": "closed"})),
        ("list_attention", json!({"categories": ["bogus"]})),
        ("list_attention", json!({"sessions": ["../etc"]})),
        ("list_attention", json!({"sessions": vec!["ses_a1"; 65]})),
        ("get_attention", json!({})),
        ("get_attention", json!({"incidentId": "inc_a/b"})),
        ("get_attention_history", json!({"limit": 0})),
        ("get_attention_history", json!({"limit": 101})),
        ("get_attention_events", json!({"after": "x".repeat(129)})),
        ("list_sessions", json!({"verbose": true})),
    ] {
        let message = tool_error(&client.call(tool, arguments.clone()));
        assert!(
            message.starts_with("invalid_arguments"),
            "{tool} {arguments}: {message}"
        );
    }
    let incident = fixture.incident_of("ses_a1");
    for (tool, arguments) in [
        ("list_attention", json!({})),
        ("list_attention", json!({"status": "resolved"})),
        ("get_attention", json!({"incidentId": incident})),
        ("get_attention_history", json!({})),
        ("get_attention_events", json!({})),
        ("list_sessions", json!({})),
        ("acknowledge_attention", json!({"incidentId": incident})),
    ] {
        let reply = client.call(tool, arguments);
        assert_metadata_only(structured(&reply));
    }
}

#[test]
fn tool_calls_are_rate_limited_per_destination() {
    let fixture = fixture();
    let (destination, _) = fixture.destination(true, false, &[]);
    let mut client = fixture.client(&destination);
    for _ in 0..CALLS_PER_MINUTE {
        structured(&client.call("list_sessions", json!({})));
    }
    assert_eq!(
        access_code(&client.call("list_sessions", json!({}))),
        "rate_limited"
    );
}

// ----- the HTTP endpoint -------------------------------------------------

struct Http {
    address: std::net::SocketAddr,
}

impl Http {
    fn send(&self, request: &str) -> (u16, String, Value) {
        let mut stream = TcpStream::connect(self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response);
        let response = String::from_utf8_lossy(&response).into_owned();
        let status = response.split_whitespace().nth(1).unwrap().parse().unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
        (
            status,
            head.to_owned(),
            serde_json::from_str(body.trim()).unwrap_or(Value::Null),
        )
    }

    fn post(&self, token: Option<&str>, extra: &str, body: &str) -> (u16, String, Value) {
        let auth = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        self.send(&format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n{extra}Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ))
    }
}

fn rpc(id: u64, method: &str, params: Value) -> String {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string()
}

#[test]
fn the_http_endpoint_is_loopback_only_and_refuses_without_a_valid_token() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let fixture = fixture();
    let (destination, token) = fixture.destination(true, true, &[]);
    let (_, revoked_token) = {
        let (id, token) = fixture.destination(true, false, &[]);
        fixture
            .service
            .set_destination_state(&id, AttentionDestinationState::Revoked)
            .unwrap();
        (id, token)
    };
    let listener = runtime.block_on(async { http::serve(fixture.service.clone(), 0).unwrap() });
    assert!(listener.address().ip().is_loopback());
    let endpoint = Http {
        address: listener.address(),
    };
    let init = rpc(
        1,
        "initialize",
        json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {}, "clientInfo": {"name":"t","version":"1"}}),
    );

    // Authentication first.
    for bad in [
        None,
        Some("lmcp_0000"),
        Some(revoked_token.as_str()),
        Some("not-a-token"),
    ] {
        let (status, head, body) = endpoint.post(bad, "", &init);
        assert_eq!(status, 401, "{bad:?}");
        assert!(head
            .to_ascii_lowercase()
            .contains("www-authenticate: bearer"));
        assert_eq!(body["error"]["code"], ACCESS_DENIED);
    }
    let (status, _, _) = endpoint.post(Some(&token), "Origin: https://evil.example\r\n", &init);
    assert_eq!(status, 403);
    let (status, _, _) = endpoint.post(Some(&token), "Origin: http://localhost:3000\r\n", &init);
    assert_eq!(status, 200);

    // A conforming exchange.
    let (status, head, body) = endpoint.post(Some(&token), "", &init);
    assert_eq!(status, 200);
    assert!(head
        .to_ascii_lowercase()
        .contains("content-type: application/json"));
    assert!(!head.to_ascii_lowercase().contains("mcp-session-id"));
    assert_eq!(body["result"]["protocolVersion"], PROTOCOL_VERSION);
    let version = format!("MCP-Protocol-Version: {PROTOCOL_VERSION}\r\n");
    let (status, _, body) = endpoint.post(
        Some(&token),
        &version,
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
    );
    assert_eq!((status, body), (202, Value::Null));
    let (status, _, body) = endpoint.post(Some(&token), &version, &rpc(2, "tools/list", json!({})));
    assert_eq!(status, 200);
    assert_eq!(body["result"]["tools"].as_array().unwrap().len(), 6);
    let (_, _, body) = endpoint.post(
        Some(&token),
        &version,
        &rpc(
            3,
            "tools/call",
            json!({"name": "list_attention", "arguments": {}}),
        ),
    );
    assert_eq!(
        body["result"]["structuredContent"]["incidents"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Malformed and oversized requests.
    let (status, _, body) = endpoint.post(Some(&token), "", "{not json");
    assert_eq!(
        (status, body["error"]["code"].as_i64()),
        (400, Some(PARSE_ERROR))
    );
    let (status, _, body) = endpoint.post(Some(&token), "", &format!("[{init}]"));
    assert_eq!(
        (status, body["error"]["code"].as_i64()),
        (400, Some(INVALID_REQUEST))
    );
    let big = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"pad\":\"{}\"}}",
        "x".repeat(MAX_MESSAGE_BYTES)
    );
    let (status, _, _) = endpoint.post(Some(&token), "", &big);
    assert_eq!(status, 413);
    let (status, _, _) = endpoint.post(Some(&token), "MCP-Protocol-Version: 1900-01-01\r\n", &init);
    assert_eq!(status, 400);
    let (status, _, _) = endpoint.send(&format!(
        "POST /mcp HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nContent-Type: text/plain\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{init}",
        init.len()
    ));
    assert_eq!(status, 415);
    let (status, _, _) = endpoint.send(&format!(
        "POST /mcp HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: text/html\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{init}",
        init.len()
    ));
    assert_eq!(status, 406);
    for method in ["GET", "DELETE"] {
        let (status, head, _) = endpoint.send(&format!(
            "{method} /mcp HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n"
        ));
        assert_eq!(status, 405, "{method}");
        assert!(head.to_ascii_lowercase().contains("allow: post"));
    }
    let (status, _, _) = endpoint.send(
        "GET /mcp HTTP/1.1\r\nHost: x\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(status, 401, "even a GET is authenticated first");
    let (status, _, _) = endpoint
        .send("POST /other HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(status, 404);

    // Pause: an explicit error. Revoke: the next request is refused.
    fixture
        .service
        .set_destination_state(&destination, AttentionDestinationState::Paused)
        .unwrap();
    let call = rpc(4, "tools/call", json!({"name": "list_sessions"}));
    let (status, _, body) = endpoint.post(Some(&token), "", &call);
    assert_eq!(status, 200);
    assert_eq!(body["error"]["data"]["code"], "destination_paused");
    fixture
        .service
        .set_destination_state(&destination, AttentionDestinationState::Revoked)
        .unwrap();
    let (status, _, _) = endpoint.post(Some(&token), "", &call);
    assert_eq!(status, 401);
    drop(listener);
    drop(runtime);
}
