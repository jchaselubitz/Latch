//! One incident, every surface (release verification W14, acceptance
//! scenario 8): the gateway routes, `latch attention --json`, the MCP tools
//! over the owner's loopback endpoint, a `local_stream` destination and a
//! webhook destination must agree on the incident's identity, revision,
//! state and resolution, from the moment it opens through a metadata-only
//! agent's acknowledgement to its resolution when the prompt is answered.
//! Every record the run produces is then searched for the session's name,
//! its directory, the screen text and the test's paths.
//!
//! The agent is a script that paints the recorded Claude Code trust prompt
//! and clears the screen when the test "answers" it (it creates a file the
//! script waits for), so the screen rule sees the prompt appear and go. The
//! real `latchd` and `latch serve` (watchdog `on`) run in a throwaway
//! `LATCH_HOME`; the webhook is a loopback receiver reached with the
//! local-testing flag.
//!
//! ```text
//! cargo build -p latchd && cargo test -p latch --test attention_cross_surface
//! ```

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use jsonschema::{Registry, Validator};
use serde_json::{json, Value};

const ATTENTION: &str = "https://latch.cooperativ.dev/schemas/attention/v1";
const PROTOCOL: &str = "2025-11-25";
const SESSION_NAME: &str = "secret-session-name";
const PROJECT_DIR: &str = "secret-project-dir";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn daemon_binary() -> PathBuf {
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

fn wait_until(mut predicate: impl FnMut() -> bool, message: &str, within: Duration) {
    let deadline = Instant::now() + within;
    while !predicate() {
        assert!(Instant::now() < deadline, "{message}");
        thread::sleep(Duration::from_millis(50));
    }
}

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
    let validator: Validator = jsonschema::options()
        .with_registry(&registry)
        .build(&json!({ "$ref": format!("{ATTENTION}/{schema}.schema.json") }))
        .unwrap();
    let errors: Vec<_> = validator
        .iter_errors(value)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{schema}: {errors:?}\n{value}");
}

fn assert_ok(output: &Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

// ----- a loopback webhook receiver -------------------------------------------

#[derive(Debug, Clone)]
struct Delivery {
    head: String,
    body: Value,
}

#[derive(Clone, Default)]
struct Receiver {
    deliveries: Arc<Mutex<Vec<Delivery>>>,
}

impl Receiver {
    fn start() -> (Self, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let receiver = Self::default();
        let serving = receiver.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let serving = serving.clone();
                thread::spawn(move || serving.answer(stream));
            }
        });
        (receiver, url)
    }

    fn answer(&self, mut stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            let Ok(read) = stream.read(&mut chunk) else {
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
        let length: usize = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().ok())?
            })
            .unwrap_or(0);
        while buffer.len() < head_end + length {
            let Ok(read) = stream.read(&mut chunk) else {
                return;
            };
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        let body = serde_json::from_slice(&buffer[head_end..]).unwrap_or(Value::Null);
        self.deliveries
            .lock()
            .unwrap()
            .push(Delivery { head, body });
        let _ =
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }

    fn events(&self) -> Vec<Value> {
        self.deliveries
            .lock()
            .unwrap()
            .iter()
            .map(|delivery| delivery.body.clone())
            .collect()
    }

    fn transcript(&self) -> String {
        self.deliveries
            .lock()
            .unwrap()
            .iter()
            .map(|delivery| format!("{}{}\n", delivery.head, delivery.body))
            .collect()
    }
}

// ----- the harness --------------------------------------------------------------

struct Harness {
    temp: tempfile::TempDir,
    home: PathBuf,
    daemon: PathBuf,
    children: Vec<Child>,
}

impl Harness {
    fn new(config: &str) -> Self {
        let temp = tempfile::Builder::new()
            .prefix("latch-xs-")
            .tempdir_in("/tmp")
            .unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join("sessions")).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(home.join("config.toml"), config).unwrap();
        Self {
            temp,
            home,
            daemon: daemon_binary(),
            children: Vec::new(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_latch"));
        command
            .env("LATCH_HOME", &self.home)
            .env("LATCH_LATCHD_BIN", &self.daemon)
            .env("LATCHD_SOCKET_DIR", self.path("s"))
            .env("LATCH_WATCHDOG_OWNER_IDLE_MS", "1500")
            .env_remove("LATCH_SESSION_ID")
            .env_remove("TMUX");
        command
    }

    /// `latch attention ARGS --json`: the exit code and every JSON line.
    fn attention(&self, args: &[&str]) -> (i32, Vec<Value>) {
        let output = self
            .command()
            .arg("attention")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        let lines = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                serde_json::from_str(line).unwrap_or_else(|error| {
                    panic!(
                        "attention {args:?}: not JSON ({error}): {line}\n{}",
                        String::from_utf8_lossy(&output.stderr)
                    )
                })
            })
            .collect();
        (output.status.code().unwrap_or(-1), lines)
    }

    fn attention_one(&self, args: &[&str]) -> Value {
        let (code, mut lines) = self.attention(args);
        assert_eq!(code, 0, "attention {args:?}: {lines:?}");
        assert_eq!(lines.len(), 1, "attention {args:?}: {lines:?}");
        lines.remove(0)
    }

    fn serve(&mut self) -> (PathBuf, PathBuf) {
        let token = self.path("serve.token");
        let ready = self.path("serve.ready.json");
        let child = self
            .command()
            .args(["serve", "--bind", "127.0.0.1:0", "--token-file"])
            .arg(&token)
            .arg("--ready-file")
            .arg(&ready)
            .stdout(Stdio::null())
            .stderr(fs::File::create(self.path("serve.log")).unwrap())
            .spawn()
            .unwrap();
        self.children.push(child);
        wait_until(
            || ready.is_file() && self.home.join("watchdog/mcp-http.json").is_file(),
            "serve did not become ready with its MCP endpoint",
            Duration::from_secs(20),
        );
        (token, ready)
    }

    /// A fake Claude Code that paints the recorded trust prompt and clears
    /// the screen once `answer` exists.
    fn create(&self, answer: &Path) -> String {
        let bin = self.path("bin");
        fs::create_dir_all(&bin).unwrap();
        let script = bin.join("claude");
        fs::write(
            &script,
            "#!/bin/sh\ncat \"$LATCH_TEST_FIXTURE\"\nwhile [ ! -f \"$LATCH_TEST_ANSWER\" ]; do sleep 0.1; done\nprintf '\\033[2J\\033[H'\nexec sleep 600\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let workdir = self.path(PROJECT_DIR);
        fs::create_dir_all(&workdir).unwrap();
        let manifest = json!({
            "format_version": 1,
            "launch": {
                "argv": [script],
                "cwd": workdir,
                "env": {
                    "LATCH_TEST_FIXTURE": repo_root().join("fixtures/vt/claude-code-trust-prompt/input.bin"),
                    "LATCH_TEST_ANSWER": answer,
                },
                "inherit_env": true,
                "size": {"cols": 100, "rows": 30},
            },
            "display": {"name": SESSION_NAME, "source": {"kind": "test"}}
        });
        let mut child = self
            .command()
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
        {
            let Ok(entry) = entry else { continue };
            let id = entry.file_name().into_string().unwrap();
            let _ = self.command().args(["stop", &id, "--force"]).output();
            let _ = self.command().args(["remove", &id, "--force"]).output();
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.stop_all_sessions();
        if let Ok(pid) = fs::read_to_string(self.home.join("watchdog/headless.pid")) {
            if let Ok(pid) = pid.trim().parse::<i32>() {
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
        }
    }
}

/// One request to the gateway with the local bearer token.
fn gateway(ready: &Path, token: &Path, method: &str, target: &str, body: &str) -> (u16, String) {
    let ready: Value = serde_json::from_slice(&fs::read(ready).unwrap()).unwrap();
    let token = fs::read_to_string(token).unwrap();
    let mut stream = TcpStream::connect(ready["address"].as_str().unwrap()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "{method} {target} HTTP/1.1\r\nHost: gateway\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        token.trim(),
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let status = response.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.trim().to_owned())
        .unwrap_or_default();
    (status, body)
}

/// A metadata-only MCP client of the owner's loopback endpoint.
struct Mcp {
    address: String,
    token: String,
    next: u64,
    transcript: String,
}

impl Mcp {
    fn post(&mut self, body: &str) -> (u16, Value) {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: {PROTOCOL}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            self.address,
            self.token,
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        self.transcript.push_str(&response);
        self.transcript.push('\n');
        let status = response.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = response
            .split_once("\r\n\r\n")
            .map(|(_, body)| body.trim())
            .unwrap_or_default();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let body = json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params});
        let (status, reply) = self.post(&body.to_string());
        assert_eq!(status, 200, "{method}: {reply}");
        reply
    }

    fn initialize(&mut self) {
        let reply = self.rpc(
            "initialize",
            json!({"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": {"name": "w14", "version": "1"}}),
        );
        assert_eq!(reply["result"]["protocolVersion"], PROTOCOL, "{reply}");
        let (status, _) = self
            .post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string());
        assert_eq!(status, 202);
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let reply = self.rpc("tools/call", json!({"name": name, "arguments": arguments}));
        assert_eq!(reply["result"]["isError"], false, "{name}: {reply}");
        reply["result"]["structuredContent"].clone()
    }

    fn tool_names(&mut self) -> Vec<String> {
        let reply = self.rpc("tools/list", json!({}));
        reply["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }
}

/// The fields every surface must agree on for one incident.
fn identity(incident: &Value) -> Value {
    json!({
        "incidentId": incident["incidentId"],
        "sessionRef": incident["sessionRef"],
        "category": incident["category"],
        "urgency": incident["urgency"],
        "status": incident["status"],
        "revision": incident["revision"],
        "summaryCode": incident["summaryCode"],
        "resolution": incident["resolution"],
        "acknowledgements": incident["acknowledgements"],
    })
}

/// Event type → (event id, revision) for one incident's events.
fn by_type(events: &[Value], incident: &str) -> BTreeMap<String, Vec<(String, u64)>> {
    let mut map: BTreeMap<String, Vec<(String, u64)>> = BTreeMap::new();
    for event in events
        .iter()
        .filter(|event| event["incidentId"] == incident && event["synthetic"] != true)
    {
        map.entry(event["type"].as_str().unwrap().to_owned())
            .or_default()
            .push((
                event["eventId"].as_str().unwrap().to_owned(),
                event["revision"].as_u64().unwrap(),
            ));
    }
    map
}

fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, files);
        } else if path.is_file() {
            // Regular files only: the owner's sockets live here too.
            files.push(path);
        }
    }
}

#[test]
fn one_incident_agrees_across_gateway_cli_mcp_stream_and_webhook_from_open_to_resolution() {
    let (receiver, hook_url) = Receiver::start();
    let mut harness =
        Harness::new("attention.watchdog = \"on\"\nattention.mcp_http_port = \"0\"\n");
    let (token, ready) = harness.serve();
    let endpoint: Value =
        serde_json::from_slice(&fs::read(harness.home.join("watchdog/mcp-http.json")).unwrap())
            .unwrap();
    let address = endpoint["url"]
        .as_str()
        .unwrap()
        .strip_prefix("http://")
        .and_then(|rest| rest.strip_suffix("/mcp"))
        .unwrap()
        .to_owned();

    // Destinations first, so each one's cursor starts before the incident.
    let created = harness.attention_one(&[
        "destinations",
        "add",
        "--kind",
        "webhook",
        "--url",
        &hook_url,
        "--allow-local-testing",
        "--observe",
        "--all-sessions",
    ]);
    let webhook_secret = created["secret"].as_str().unwrap().to_owned();
    let created = harness.attention_one(&[
        "destinations",
        "add",
        "--kind",
        "local_stream",
        "--observe",
        "--all-sessions",
    ]);
    let stream = created["destination"]["destinationId"]
        .as_str()
        .unwrap()
        .to_owned();
    let created = harness.attention_one(&[
        "destinations",
        "add",
        "--kind",
        "mcp",
        "--observe",
        "--manage",
        "--all-sessions",
    ]);
    let agent = created["destination"]["destinationId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(created["destination"]["grants"]["inspectTerminal"], false);
    assert_eq!(created["destination"]["grants"]["controlSession"], false);
    let mut mcp = Mcp {
        address,
        token: created["token"].as_str().unwrap().to_owned(),
        next: 0,
        transcript: String::new(),
    };
    mcp.initialize();
    // Metadata only: nothing that reads or drives a terminal is offered.
    let tools = mcp.tool_names();
    assert!(
        tools.contains(&"acknowledge_attention".to_owned()),
        "{tools:?}"
    );
    for name in &tools {
        for forbidden in ["terminal", "input", "screen", "send", "control", "approve"] {
            assert!(
                !name.contains(forbidden),
                "{name} offered to a metadata-only agent"
            );
        }
    }

    let answer = harness.path("answer");
    let started = Instant::now();
    let session = harness.create(&answer);

    // ----- opened ------------------------------------------------------------
    let mut opened = Value::Null;
    wait_until(
        || {
            let list = harness.attention_one(&["list"]);
            opened = list["incidents"].get(0).cloned().unwrap_or(Value::Null);
            !opened.is_null()
        },
        "no incident was opened for the trust prompt",
        Duration::from_secs(20),
    );
    let detected = started.elapsed();
    let id = opened["incidentId"].as_str().unwrap().to_owned();
    eprintln!("W14 cross-surface: create to incident open {detected:?}");

    let check_all = |mcp: &mut Mcp, expect_status: &str| -> Value {
        let cli = harness.attention_one(&["show", &id])["incident"].clone();
        assert_valid("attention-incident", &cli);
        assert_eq!(cli["status"], expect_status, "{cli}");
        let (status, body) = gateway(&ready, &token, "GET", &format!("/v2/attention/{id}"), "");
        assert_eq!(status, 200, "{body}");
        let via_gateway: Value = serde_json::from_str(&body).unwrap();
        let via_mcp = mcp.tool("get_attention", json!({"incidentId": id}));
        assert_valid("attention-incident", &via_mcp);
        assert_eq!(identity(&cli), identity(&via_gateway), "CLI vs gateway");
        assert_eq!(identity(&cli), identity(&via_mcp), "CLI vs MCP");
        cli
    };

    let at_open = check_all(&mut mcp, "open");
    assert_eq!(at_open["sessionRef"], session.as_str());
    assert_eq!(at_open["category"], "needs_input");
    assert_eq!(at_open["urgency"], "action_required");
    assert_eq!(at_open["summaryCode"], "waiting_for_directory_trust");
    // The lists agree too, health included.
    let cli_list = harness.attention_one(&["list"]);
    assert_valid("attention-list", &cli_list);
    let (status, body) = gateway(&ready, &token, "GET", "/v2/attention", "");
    assert_eq!(status, 200, "{body}");
    let gateway_list: Value = serde_json::from_str(&body).unwrap();
    assert_valid("attention-list", &gateway_list);
    let mcp_list = mcp.tool("list_attention", json!({}));
    for list in [&cli_list, &gateway_list, &mcp_list] {
        assert_eq!(list["incidents"].as_array().unwrap().len(), 1, "{list}");
        assert_eq!(identity(&list["incidents"][0]), identity(&at_open));
        assert_eq!(list["health"]["ownerRunning"], true, "{list}");
        assert_eq!(list["health"]["refusedOpen"], 0, "{list}");
    }
    // The session row carries the same incident.
    let (status, body) = gateway(&ready, &token, "GET", "/v2/sessions", "");
    assert_eq!(status, 200, "{body}");
    let rows: Value = serde_json::from_str(&body).unwrap();
    let row = rows["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == session.as_str())
        .cloned()
        .expect("the session is listed");
    assert_eq!(row["attention"]["incidentId"], id.as_str(), "{row}");
    assert_eq!(
        row["attention"]["summaryCode"],
        "waiting_for_directory_trust"
    );

    // ----- acknowledged by the metadata-only agent ---------------------------
    let acked = mcp.tool("acknowledge_attention", json!({"incidentId": id}));
    assert_eq!(acked["status"], "open", "an acknowledgement never resolves");
    let at_ack = check_all(&mut mcp, "open");
    assert!(
        at_ack["revision"].as_u64() > at_open["revision"].as_u64(),
        "{at_ack}"
    );
    let acks = at_ack["acknowledgements"].as_array().unwrap();
    assert!(
        acks.iter()
            .any(|ack| ack["actorKind"] == "agent" && ack["actorRef"] == agent.as_str()),
        "{acks:?}"
    );

    // ----- resolved by answering the prompt ----------------------------------
    fs::write(&answer, b"").unwrap();
    let answered = Instant::now();
    wait_until(
        || harness.attention_one(&["show", &id])["incident"]["status"] == "resolved",
        "answering the prompt did not resolve the incident",
        Duration::from_secs(20),
    );
    eprintln!(
        "W14 cross-surface: answer to resolution {:?}",
        answered.elapsed()
    );
    let at_resolution = check_all(&mut mcp, "resolved");
    assert_eq!(at_resolution["resolution"], "answered", "{at_resolution}");
    let history = harness.attention_one(&["history"]);
    assert_eq!(identity(&history["incidents"][0]), identity(&at_resolution));
    for list in [
        harness.attention_one(&["list"]),
        mcp.tool("list_attention", json!({})),
        serde_json::from_str(&gateway(&ready, &token, "GET", "/v2/attention", "").1).unwrap(),
    ] {
        assert!(list["incidents"].as_array().unwrap().is_empty(), "{list}");
    }

    // ----- the event streams agree -------------------------------------------
    let (status, body) = gateway(&ready, &token, "GET", "/v2/attention/events", "");
    assert_eq!(status, 200, "{body}");
    let journal: Value = serde_json::from_str(&body).unwrap();
    let journal_events = journal["events"].as_array().cloned().unwrap_or_default();
    let expected = by_type(&journal_events, &id);
    assert!(
        ["opened", "acknowledged", "resolved"]
            .iter()
            .all(|kind| expected.contains_key(*kind)),
        "{expected:?}"
    );
    let replay = mcp.tool("get_attention_events", json!({}));
    assert_eq!(by_type(replay["events"].as_array().unwrap(), &id), expected);

    let mut streamed = Vec::new();
    wait_until(
        || {
            let (code, lines) =
                harness.attention(&["watch", "--destination", &stream, "--timeout", "1"]);
            assert_eq!(code, 0, "{lines:?}");
            streamed.extend(lines);
            by_type(&streamed, &id) == expected
        },
        "the local stream did not carry every event",
        Duration::from_secs(20),
    );
    for event in &streamed {
        assert_valid("attention-event", event);
    }
    wait_until(
        || by_type(&receiver.events(), &id) == expected,
        "the webhook did not receive every event once",
        Duration::from_secs(30),
    );
    for event in receiver.events() {
        assert_valid("attention-event", &event);
    }
    let last = |events: &[Value], kind: &str| -> Value {
        events
            .iter()
            .rev()
            .find(|event| event["incidentId"] == id.as_str() && event["type"] == kind)
            .cloned()
            .unwrap()
    };
    for kind in ["opened", "acknowledged", "resolved"] {
        let reference = last(&journal_events, kind);
        for (surface, events) in [("stream", &streamed), ("webhook", &receiver.events())] {
            let event = last(events, kind);
            for field in [
                "eventId",
                "incidentId",
                "sessionRef",
                "revision",
                "category",
                "urgency",
                "humanAction",
                "summary",
            ] {
                assert_eq!(event[field], reference[field], "{surface} {kind} {field}");
            }
        }
    }
    assert_eq!(
        last(&journal_events, "resolved")["revision"],
        at_resolution["revision"]
    );

    // ----- nothing captured, named or located leaves in any record ----------
    // The session's directory and the paths in its environment; the
    // gateway may name the token file its operator chose, so the temporary
    // root alone is not a secret.
    let workdir = harness.path(PROJECT_DIR).to_string_lossy().to_string();
    let answer_path = answer.to_string_lossy().to_string();
    let forbidden = [
        SESSION_NAME,
        PROJECT_DIR,
        workdir.as_str(),
        answer_path.as_str(),
        "Accessing workspace",
        "Quick safety check",
        "trust this folder",
        "claude-code-trust-prompt",
        webhook_secret.as_str(),
        mcp.token.as_str(),
    ];
    let mut records = vec![
        ("webhook requests".to_owned(), receiver.transcript()),
        ("MCP exchanges".to_owned(), mcp.transcript.clone()),
        (
            "local stream".to_owned(),
            streamed
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        ("gateway events".to_owned(), body),
        (
            "serve log".to_owned(),
            fs::read_to_string(harness.path("serve.log")).unwrap_or_default(),
        ),
    ];
    let mut files = Vec::new();
    walk(&harness.home.join("attention"), &mut files);
    walk(&harness.home.join("watchdog"), &mut files);
    for file in files {
        let text = String::from_utf8_lossy(&fs::read(&file).unwrap()).to_string();
        records.push((file.display().to_string(), text));
    }
    for (what, text) in &records {
        for secret in forbidden {
            // The webhook secret lives in its own owner-only file by design.
            if secret == webhook_secret && what.ends_with(".webhook.json") {
                continue;
            }
            let lines: Vec<&str> = text.lines().filter(|line| line.contains(secret)).collect();
            assert!(lines.is_empty(), "{secret:?} found in {what}: {lines:#?}");
        }
    }
}
