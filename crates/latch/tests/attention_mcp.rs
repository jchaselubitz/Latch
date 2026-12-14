//! `latch mcp` and the owner's loopback MCP endpoint, driven as an MCP
//! client drives them: over the real transports, from `initialize` through
//! `tools/list` and every tool, against the real `latch` binary and a
//! throwaway `LATCH_HOME`.
//!
//! ```text
//! cargo build -p latchd && cargo test -p latch --test attention_mcp -- --test-threads=1
//! ```
//!
//! The stdio cases need no `latchd`: they seed the store the way an owner
//! leaves it and run with no owner, so each request takes the gateway lock
//! for itself. The HTTP case runs `latch serve` and a scripted fake agent
//! that paints the recorded workspace-trust prompt.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use jsonschema::{Registry, Validator};
use latch::attention::contract::{AttentionCategory, AttentionKind, AttentionSource};
use latch::attention::{Engine, EngineConfig, SystemClock, WatchdogMode};
use latch::session::paths::LatchHome;
use latch::watchdog::{ClearReason, Evidence, WatchChange, WatchEvent};
use serde_json::{json, Value};

const ATTENTION: &str = "https://latch.cooperativ.dev/schemas/attention/v1";
const PROTOCOL: &str = "2025-11-25";
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn wait_until(mut predicate: impl FnMut() -> bool, message: &str, within: Duration) {
    let deadline = Instant::now() + within;
    while !predicate() {
        assert!(Instant::now() < deadline, "{message}");
        thread::sleep(Duration::from_millis(25));
    }
}

/// Validates `value` against `schema` (`attention-list`, or a `$defs`
/// pointer such as `attention-incident.schema.json#/$defs/AttentionCoverage`).
fn assert_valid(schema: &str, value: &Value) {
    let mut registry = Registry::new();
    for directory in ["schemas/attention/v1", "schemas/remote-access/v2"] {
        for entry in fs::read_dir(repo_root().join(directory)).unwrap() {
            let schema: Value =
                serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap();
            let id = schema["$id"].as_str().unwrap().to_owned();
            registry = registry.add(id, schema).unwrap();
        }
    }
    let registry = registry.prepare().unwrap();
    let target = if schema.contains('#') {
        format!("{ATTENTION}/{schema}")
    } else {
        format!("{ATTENTION}/{schema}.schema.json")
    };
    let validator: Validator = jsonschema::options()
        .with_registry(&registry)
        .build(&json!({ "$ref": target }))
        .unwrap();
    let errors: Vec<_> = validator
        .iter_errors(value)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{schema}: {errors:?}\n{value}");
}

/// A row of `list_sessions` holds contract values and nothing else.
fn assert_session_row(row: &Value) {
    let keys: Vec<_> = row.as_object().unwrap().keys().cloned().collect();
    for key in &keys {
        assert!(
            [
                "sessionRef",
                "coverage",
                "reason",
                "openIncidents",
                "attention"
            ]
            .contains(&key.as_str()),
            "unexpected key {key} in {row}"
        );
    }
    assert_valid(
        "attention-incident.schema.json#/$defs/AttentionSessionRef",
        &row["sessionRef"],
    );
    assert_valid(
        "attention-incident.schema.json#/$defs/AttentionCoverage",
        &row["coverage"],
    );
    if let Some(reason) = row.get("reason") {
        assert_valid(
            "attention-list.schema.json#/$defs/AttentionCoverageReason",
            reason,
        );
    }
    assert!(row["openIncidents"].is_u64());
    if let Some(summary) = row.get("attention") {
        assert_valid(
            "attention-incident.schema.json#/$defs/AttentionSessionSummary",
            summary,
        );
    }
}

struct Harness {
    temp: tempfile::TempDir,
    home: PathBuf,
    children: Vec<Child>,
}

impl Harness {
    fn new(config: &str) -> Self {
        let temp = tempfile::Builder::new()
            .prefix("latch-mcp-")
            .tempdir_in("/tmp")
            .unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join("sessions")).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(home.join("config.toml"), config).unwrap();
        Self {
            temp,
            home,
            children: Vec::new(),
        }
    }

    fn daemon() -> PathBuf {
        let path = std::env::var_os("LATCH_E2E_LATCHD_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_BIN_EXE_latch"))
                    .parent()
                    .unwrap()
                    .join("latchd")
            });
        fs::canonicalize(&path).unwrap_or_else(|error| {
            panic!(
                "latchd {} unavailable: {error}; run `cargo build -p latchd`",
                path.display()
            )
        })
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_latch"));
        command
            .env("LATCH_HOME", &self.home)
            .env("LATCHD_SOCKET_DIR", self.temp.path().join("s"))
            .env("LATCH_WATCHDOG_OWNER_IDLE_MS", "1500")
            .env_remove("LATCH_SESSION_ID")
            .env_remove("TMUX");
        if let Some(daemon) = std::env::var_os("LATCH_LATCHD_BIN") {
            command.env("LATCH_LATCHD_BIN", daemon);
        }
        command
    }

    /// Seeds the store as an owner would leave it: one open incident in
    /// `ses_alpha`, one in `ses_beta`, and one resolved in `ses_alpha`.
    fn seed(&self) {
        let mut engine = Engine::open(
            &latch::attention::attention_dir(&LatchHome::new(&self.home)),
            EngineConfig {
                mode: WatchdogMode::Shadow,
                ..EngineConfig::default()
            },
            std::sync::Arc::new(SystemClock),
            None,
        )
        .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let evidence = |key: &str, kind| Evidence {
            source: AttentionSource::Screen,
            key: key.into(),
            category: AttentionCategory::NeedsInput,
            kind,
            retry_at: None,
            rule: None,
            request_kind: None,
            agent: None,
            screen_hash: Some("0011223344556677".into()),
        };
        let mut seq = 0;
        let mut send = |session: &str, change: WatchChange| {
            seq += 1;
            engine.apply(&WatchEvent {
                seq,
                session: session.into(),
                at_unix_ms: now,
                change,
            });
        };
        let old = evidence("claude.permission", AttentionKind::Permission);
        send(
            "ses_alpha",
            WatchChange::Observed {
                evidence: old.clone(),
            },
        );
        send(
            "ses_alpha",
            WatchChange::Cleared {
                source: old.source,
                key: old.key,
                reason: ClearReason::Gone,
            },
        );
        send(
            "ses_alpha",
            WatchChange::Observed {
                evidence: evidence("claude.workspace_trust", AttentionKind::WorkspaceTrust),
            },
        );
        send(
            "ses_beta",
            WatchChange::Observed {
                evidence: evidence("codex.trust", AttentionKind::WorkspaceTrust),
            },
        );
    }

    /// `latch attention <args> --json`, parsed.
    fn attention(&self, args: &[&str]) -> (i32, Value) {
        let output = self
            .command()
            .arg("attention")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        (output.status.code().unwrap_or(-1), parse(&output))
    }

    /// Creates an MCP destination and returns (id, token).
    fn destination(&self, grants: &[&str], sessions: &[&str]) -> (String, String) {
        let mut args = vec!["destinations", "add", "--kind", "mcp"];
        args.extend_from_slice(grants);
        if sessions.is_empty() {
            args.push("--all-sessions");
        }
        for session in sessions {
            args.extend_from_slice(&["--session", session]);
        }
        let (code, created) = self.attention(&args);
        assert_eq!(code, 0, "{created}");
        assert_eq!(created["schema"], "latch.attention.destination-created/1");
        assert_valid("attention-destination", &created["destination"]);
        (
            created["destination"]["destinationId"]
                .as_str()
                .unwrap()
                .to_owned(),
            created["token"].as_str().unwrap().to_owned(),
        )
    }

    fn mcp(&self, destination: &str) -> Stdio_ {
        let mut child = self
            .command()
            .args(["mcp", "--destination", destination])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Stdio_ {
            child,
            stdin: Some(stdin),
            lines,
            next: 0,
            transcript: String::new(),
        }
    }

    fn create_session(&self, name: &str) -> String {
        let bin = self.temp.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let script = bin.join("claude");
        fs::write(
            &script,
            "#!/bin/sh\ncat \"$LATCH_TEST_FIXTURE\"\nstty raw -echo 2>/dev/null\nexec cat > /dev/null\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let workdir = self.temp.path().join("secret-project-dir");
        fs::create_dir_all(&workdir).unwrap();
        let manifest = json!({
            "format_version": 1,
            "launch": {
                "argv": [script],
                "cwd": workdir,
                "env": {
                    "LATCH_TEST_FIXTURE": repo_root().join("fixtures/vt/claude-code-trust-prompt/input.bin"),
                },
                "inherit_env": true,
                "size": {"cols": 100, "rows": 30},
            },
            "display": {"name": name, "source": {"kind": "test"}}
        });
        let mut child = self
            .command()
            .env("LATCH_LATCHD_BIN", Self::daemon())
            .args(["create", "--manifest-file", "-", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(child.stdin.take().unwrap(), &manifest).unwrap();
        let output = child.wait_with_output().unwrap();
        assert_ok(&output);
        let created: Value = serde_json::from_slice(&output.stdout).unwrap();
        created["session"]["id"].as_str().unwrap().to_owned()
    }

    fn stop_all_sessions(&self) {
        for entry in fs::read_dir(self.home.join("sessions"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let id = entry.file_name().into_string().unwrap();
            let _ = self
                .command()
                .env("LATCH_LATCHD_BIN", Self::daemon())
                .args(["stop", &id, "--force"])
                .output();
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        if self
            .home
            .join("sessions")
            .read_dir()
            .is_ok_and(|mut d| d.next().is_some())
        {
            self.stop_all_sessions();
        }
        if let Ok(pid) = fs::read_to_string(self.home.join("watchdog/headless.pid")) {
            if let Ok(pid) = pid.trim().parse::<i32>() {
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
        }
    }
}

fn parse(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "not JSON ({error}): {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn assert_ok(output: &Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A `latch mcp` child spoken to as an MCP host speaks to it.
#[allow(non_camel_case_types)]
struct Stdio_ {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    next: i64,
    transcript: String,
}

impl Stdio_ {
    fn write_raw(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(bytes).unwrap();
        stdin.flush().unwrap();
    }

    fn read(&mut self) -> Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(20))
            .expect("latch mcp answers");
        self.transcript.push_str(&line);
        self.transcript.push('\n');
        serde_json::from_str(&line).unwrap_or_else(|error| panic!("not JSON ({error}): {line}"))
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.write_raw(format!("{message}\n").as_bytes());
        let reply = self.read();
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    fn notify(&mut self, method: &str) {
        let message = json!({"jsonrpc": "2.0", "method": method});
        self.write_raw(format!("{message}\n").as_bytes());
    }

    fn initialize(&mut self) {
        let reply = self.rpc(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL,
                "capabilities": {},
                "clientInfo": {"name": "attention-mcp-test", "version": "1"},
            }),
        );
        assert_eq!(reply["result"]["protocolVersion"], PROTOCOL, "{reply}");
        assert_eq!(
            reply["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
        self.notify("notifications/initialized");
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.rpc("tools/call", json!({"name": tool, "arguments": arguments}))
    }

    fn close(mut self) -> (i32, String) {
        drop(self.stdin.take());
        let status = self.child.wait().unwrap();
        let mut stderr = String::new();
        if let Some(mut pipe) = self.child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        (status.code().unwrap_or(-1), stderr)
    }
}

fn structured(reply: &Value) -> Value {
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let structured = reply["result"]["structuredContent"].clone();
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), structured);
    structured
}

fn denied(reply: &Value) -> String {
    assert_eq!(reply["error"]["code"], -32001, "{reply}");
    reply["error"]["data"]["code"].as_str().unwrap().to_owned()
}

#[test]
fn stdio_serves_every_tool_with_no_owner_and_results_follow_the_contract() {
    let _serial = serial();
    let harness = Harness::new("");
    harness.seed();
    let (destination, _token) = harness.destination(&["--observe", "--manage"], &[]);
    let mut mcp = harness.mcp(&destination);

    // tools/list before initialize is refused on stdio; ping is not.
    let early = mcp.rpc("tools/list", json!({}));
    assert_eq!(early["error"]["code"], -32600);
    assert_eq!(mcp.rpc("ping", json!({}))["result"], json!({}));
    mcp.initialize();

    let tools = mcp.rpc("tools/list", json!({}));
    let names: Vec<_> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "list_attention",
            "get_attention",
            "get_attention_history",
            "get_attention_events",
            "list_sessions",
            "acknowledge_attention"
        ]
    );

    let list = structured(&mcp.call("list_attention", json!({})));
    assert_valid("attention-list", &list);
    let incidents = list["incidents"].as_array().unwrap().clone();
    assert_eq!(incidents.len(), 2);
    let as_of = list["asOf"].as_str().unwrap().to_owned();
    let alpha = incidents
        .iter()
        .find(|incident| incident["sessionRef"] == "ses_alpha")
        .unwrap()["incidentId"]
        .as_str()
        .unwrap()
        .to_owned();

    let resolved = structured(&mcp.call("list_attention", json!({"status": "resolved"})));
    assert_valid("attention-list", &resolved);
    assert_eq!(resolved["incidents"].as_array().unwrap().len(), 1);

    let incident = structured(&mcp.call("get_attention", json!({"incidentId": alpha})));
    assert_valid("attention-incident", &incident);

    let history = structured(&mcp.call("get_attention_history", json!({"limit": 10})));
    assert_valid("attention-history", &history);
    assert_eq!(history["incidents"].as_array().unwrap().len(), 1);

    let all_events = structured(&mcp.call("get_attention_events", json!({})));
    assert_valid("attention-snapshot", &all_events);
    assert!(all_events["events"].as_array().unwrap().len() >= 4);
    for event in all_events["events"].as_array().unwrap() {
        assert_valid("attention-event", event);
    }

    let sessions = structured(&mcp.call("list_sessions", json!({})));
    assert_eq!(sessions["schema"], "latch.mcp.sessions/1");
    assert_valid(
        "attention-incident.schema.json#/$defs/AttentionCursor",
        &sessions["asOf"],
    );
    let rows = sessions["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    rows.iter().for_each(assert_session_row);

    // Acknowledge, then replay from the earlier cursor: exactly the new event.
    let acknowledged = structured(&mcp.call("acknowledge_attention", json!({"incidentId": alpha})));
    assert_valid("attention-incident", &acknowledged);
    assert_eq!(acknowledged["status"], "open");
    let replay = structured(&mcp.call("get_attention_events", json!({"after": as_of})));
    assert_valid("attention-snapshot", &replay);
    let events = replay["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "acknowledged");
    let quiet = structured(&mcp.call("get_attention_events", json!({"after": replay["cursor"]})));
    assert!(quiet["events"].as_array().unwrap().is_empty());

    // A cursor from another epoch gets a gap with a snapshot.
    let gap = structured(&mcp.call(
        "get_attention_events",
        json!({"after": "0000000000000000:1"}),
    ));
    assert_valid("attention-snapshot", &gap);
    assert_eq!(gap["gap"], true);
    assert_eq!(gap["snapshot"]["incidents"].as_array().unwrap().len(), 2);

    // Malformed and oversized input is answered, and the server carries on.
    mcp.write_raw(b"{not json\n");
    assert_eq!(mcp.read()["error"]["code"], -32700);
    let mut big = vec![b'x'; 70 * 1024];
    big.push(b'\n');
    mcp.write_raw(&big);
    assert_eq!(mcp.read()["error"]["code"], -32600);
    mcp.write_raw(b"[{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\"}]\n");
    assert_eq!(mcp.read()["error"]["code"], -32600);
    assert_eq!(mcp.rpc("ping", json!({}))["result"], json!({}));

    let transcript = mcp.transcript.clone();
    let (code, stderr) = mcp.close();
    assert_eq!(code, 0, "{stderr}");
    assert!(!transcript.contains(harness.temp.path().to_str().unwrap()));

    // The acknowledgement shows in `latch attention show`, as an agent's.
    let (code, shown) = harness.attention(&["show", &alpha]);
    assert_eq!(code, 0, "{shown}");
    let acks = shown["incident"]["acknowledgements"].as_array().unwrap();
    assert_eq!(acks.len(), 1);
    assert_eq!(acks[0]["actorKind"], "agent");
    assert_eq!(acks[0]["actorRef"], destination.as_str());
    assert_eq!(acks[0]["note"], "investigating");
    assert_eq!(shown["incident"]["status"], "open");
    assert!(!latch::watchdog::owner::owner_running(&LatchHome::new(
        &harness.home
    )));
}

#[test]
fn stdio_grants_filters_pause_and_revoke_hold_for_a_real_client() {
    let _serial = serial();
    let harness = Harness::new("");
    harness.seed();

    // No grant at all.
    let (nothing, _) = harness.destination(&[], &[]);
    let mut mcp = harness.mcp(&nothing);
    mcp.initialize();
    assert!(mcp.rpc("tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        denied(&mcp.call("list_attention", json!({}))),
        "grant_required"
    );
    mcp.close();

    // Observe only, one session: no acknowledgement, the other session hidden.
    let (observer, _) = harness.destination(&["--observe"], &["ses_alpha"]);
    let mut mcp = harness.mcp(&observer);
    mcp.initialize();
    let list = structured(&mcp.call("list_attention", json!({})));
    assert_valid("attention-list", &list);
    let incidents = list["incidents"].as_array().unwrap();
    assert_eq!(incidents.len(), 1);
    assert_eq!(incidents[0]["sessionRef"], "ses_alpha");
    let alpha = incidents[0]["incidentId"].as_str().unwrap().to_owned();
    assert_eq!(
        denied(&mcp.call("acknowledge_attention", json!({"incidentId": alpha}))),
        "grant_required"
    );
    let sessions = structured(&mcp.call("list_sessions", json!({})));
    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 1);

    // Pausing is an explicit error on the next request; resuming restores.
    let (code, paused) = harness.attention(&["destinations", "pause", &observer]);
    assert_eq!(code, 0, "{paused}");
    assert_eq!(paused["destination"]["state"], "paused");
    assert_eq!(
        denied(&mcp.call("list_attention", json!({}))),
        "destination_paused"
    );
    let (code, _) = harness.attention(&["destinations", "resume", &observer]);
    assert_eq!(code, 0);
    structured(&mcp.call("list_attention", json!({})));

    // Revoking takes effect on the next request, for good.
    let (code, revoked) = harness.attention(&["destinations", "revoke", &observer]);
    assert_eq!(code, 0, "{revoked}");
    assert_valid("attention-destination", &revoked["destination"]);
    assert_eq!(
        denied(&mcp.call("list_attention", json!({}))),
        "destination_revoked"
    );
    let (code, again) = harness.attention(&["destinations", "resume", &observer]);
    assert_eq!(code, 1);
    assert_eq!(again["error"]["code"], "destination_revoked");
    mcp.close();

    // Nothing in any record grants terminal access.
    let (code, listed) = harness.attention(&["destinations", "list"]);
    assert_eq!(code, 0);
    for destination in listed["destinations"].as_array().unwrap() {
        assert_valid("attention-destination", destination);
        assert_eq!(destination["grants"]["inspectTerminal"], false);
        assert_eq!(destination["grants"]["controlSession"], false);
    }

    // Usage errors.
    let (code, usage) = harness.attention(&["destinations", "add", "--kind", "mcp", "--observe"]);
    assert_eq!(code, 2, "{usage}");
    assert_eq!(usage["error"]["code"], "usage");
    let output = harness
        .command()
        .args(["mcp", "--destination", "/etc/passwd"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn in_mode_off_mcp_refuses_every_call_and_writes_nothing() {
    let _serial = serial();
    let harness = Harness::new("attention.watchdog = \"off\"\n");
    let (code, refused) = harness.attention(&[
        "destinations",
        "add",
        "--kind",
        "mcp",
        "--observe",
        "--all-sessions",
    ]);
    assert_eq!(code, 1);
    assert_eq!(refused["error"]["code"], "watchdog_off");

    let mut mcp = harness.mcp("dst_anything");
    mcp.initialize();
    assert_eq!(denied(&mcp.rpc("tools/list", json!({}))), "watchdog_off");
    assert_eq!(
        denied(&mcp.call("list_attention", json!({}))),
        "watchdog_off"
    );
    let (code, _) = mcp.close();
    assert_eq!(code, 0);
    assert!(
        !harness.home.join("attention").exists(),
        "nothing was written"
    );
}

/// One HTTP request to the endpoint; returns status, headers and body.
fn http(address: &str, token: Option<&str>, body: &str) -> (u16, String, Value) {
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let auth = token
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: {PROTOCOL}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let status = response.split_whitespace().nth(1).unwrap().parse().unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
    (
        status,
        head.to_owned(),
        serde_json::from_str(body.trim()).unwrap_or(Value::Null),
    )
}

fn rpc_body(id: u64, method: &str, params: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string()
}

#[test]
fn the_owner_serves_mcp_on_loopback_http_with_a_token_and_a_metadata_only_client_acknowledges() {
    let _serial = serial();
    let mut harness = Harness::new("attention.mcp_http_port = \"0\"\n");
    let ready = harness.temp.path().join("serve.ready.json");
    let child = harness
        .command()
        .env("LATCH_LATCHD_BIN", Harness::daemon())
        .args(["serve", "--bind", "127.0.0.1:0", "--token-file"])
        .arg(harness.temp.path().join("serve.token"))
        .arg("--ready-file")
        .arg(&ready)
        .stdout(Stdio::null())
        .stderr(fs::File::create(harness.temp.path().join("serve.log")).unwrap())
        .spawn()
        .unwrap();
    harness.children.push(child);
    let endpoint_file = harness.home.join("watchdog/mcp-http.json");
    wait_until(
        || ready.is_file() && endpoint_file.is_file(),
        "the owner did not open its MCP endpoint",
        Duration::from_secs(15),
    );
    assert_eq!(
        fs::metadata(&endpoint_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let endpoint: Value = serde_json::from_slice(&fs::read(&endpoint_file).unwrap()).unwrap();
    let url = endpoint["url"].as_str().unwrap();
    let address = url
        .strip_prefix("http://")
        .and_then(|rest| rest.strip_suffix("/mcp"))
        .unwrap()
        .to_owned();
    assert!(address.starts_with("127.0.0.1:"), "{url}");

    let session = harness.create_session("secret-session-name");
    let mut incident = None;
    wait_until(
        || {
            let (_, list) = harness.attention(&["list"]);
            incident = list["incidents"]
                .as_array()
                .and_then(|incidents| incidents.first())
                .map(|incident| incident["incidentId"].as_str().unwrap().to_owned());
            incident.is_some()
        },
        "no incident was opened for the trust prompt",
        Duration::from_secs(20),
    );
    let incident = incident.unwrap();

    // Created through the running owner's socket.
    let (destination, token) = harness.destination(&["--observe", "--manage"], &[&session]);

    let init = rpc_body(
        1,
        "initialize",
        json!({"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}),
    );
    let (status, head, _) = http(&address, None, &init);
    assert_eq!(status, 401);
    assert!(head.to_ascii_lowercase().contains("www-authenticate"));
    let (status, _, _) = http(&address, Some("lmcp_00"), &init);
    assert_eq!(status, 401);

    let (status, _, reply) = http(&address, Some(&token), &init);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["result"]["protocolVersion"], PROTOCOL);
    let (status, _, _) = http(
        &address,
        Some(&token),
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
    );
    assert_eq!(status, 202);
    let (_, _, tools) = http(
        &address,
        Some(&token),
        &rpc_body(2, "tools/list", json!({})),
    );
    let names: Vec<_> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"acknowledge_attention"));
    assert!(names.iter().all(|name| !name.contains("terminal")
        && !name.contains("input")
        && !name.contains("screen")));

    let mut transcript = String::new();
    let mut call = |id: u64, tool: &str, arguments: Value| {
        let (status, _, reply) = http(
            &address,
            Some(&token),
            &rpc_body(
                id,
                "tools/call",
                json!({"name": tool, "arguments": arguments}),
            ),
        );
        assert_eq!(status, 200, "{reply}");
        transcript.push_str(&reply.to_string());
        reply
    };
    let list = structured(&call(3, "list_attention", json!({})));
    assert_valid("attention-list", &list);
    assert_eq!(list["incidents"][0]["incidentId"], incident.as_str());
    let as_of = list["asOf"].clone();
    let sessions = structured(&call(4, "list_sessions", json!({})));
    sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .for_each(assert_session_row);
    let shown = structured(&call(5, "get_attention", json!({"incidentId": incident})));
    assert_valid("attention-incident", &shown);
    let acknowledged = structured(&call(
        6,
        "acknowledge_attention",
        json!({"incidentId": incident}),
    ));
    assert_valid("attention-incident", &acknowledged);
    assert_eq!(acknowledged["status"], "open");
    let replay = structured(&call(7, "get_attention_events", json!({"after": as_of})));
    assert_valid("attention-snapshot", &replay);
    assert!(replay["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["type"] == "acknowledged"));
    // Nothing captured, named or located leaves the machine.
    for secret in [
        "secret-session-name",
        "secret-project-dir",
        harness.temp.path().to_str().unwrap(),
    ] {
        assert!(
            !transcript.contains(secret),
            "{secret} leaked: {transcript}"
        );
    }

    let (code, show) = harness.attention(&["show", &incident]);
    assert_eq!(code, 0);
    let acks = show["incident"]["acknowledgements"].as_array().unwrap();
    assert!(acks
        .iter()
        .any(|ack| ack["actorKind"] == "agent" && ack["actorRef"] == destination.as_str()));
    assert_eq!(show["incident"]["status"], "open");

    // Revoking through the owner: the very next request is refused.
    let (code, _) = harness.attention(&["destinations", "revoke", &destination]);
    assert_eq!(code, 0);
    let (status, _, _) = http(
        &address,
        Some(&token),
        &rpc_body(8, "tools/list", json!({})),
    );
    assert_eq!(status, 401);
}
