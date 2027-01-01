//! `latch attention`, the gateway routes and the owner decisions of
//! 2026-12-14 against the real `latchd` and the real `latch` binary.
//!
//! A scripted fake agent paints the recorded workspace-trust prompt; the
//! headless owner (or `latch serve`) opens one incident from it. Every case
//! uses a throwaway `LATCH_HOME`.
//!
//! ```text
//! cargo build -p latchd && cargo test -p latch --test attention_cli -- --test-threads=1
//! ```

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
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
        thread::sleep(Duration::from_millis(25));
    }
}

fn validator(schema: &str) -> Validator {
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
    jsonschema::options()
        .with_registry(&registry)
        .build(&json!({ "$ref": format!("{ATTENTION}/{schema}.schema.json") }))
        .unwrap()
}

fn assert_valid(schema: &str, value: &Value) {
    let errors: Vec<_> = validator(schema)
        .iter_errors(value)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{schema}: {errors:?}\n{value}");
}

struct Harness {
    temp: tempfile::TempDir,
    home: PathBuf,
    daemon: PathBuf,
    children: Vec<Child>,
}

impl Harness {
    fn new(watchdog: bool) -> Self {
        let temp = tempfile::Builder::new()
            .prefix("latch-ac-")
            .tempdir_in("/tmp")
            .unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join("sessions")).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let harness = Self {
            temp,
            home,
            daemon: daemon_binary(),
            children: Vec::new(),
        };
        harness.set_watchdog(watchdog);
        harness
    }

    fn set_watchdog(&self, on: bool) {
        let text = if on {
            ""
        } else {
            "attention.watchdog = \"off\"\n"
        };
        fs::write(self.home.join("config.toml"), text).unwrap();
    }

    fn latch_home(&self) -> LatchHome {
        LatchHome::new(&self.home)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_latch"));
        command
            .env("LATCH_HOME", &self.home)
            .env("LATCH_LATCHD_BIN", &self.daemon)
            .env("LATCHD_SOCKET_DIR", self.temp.path().join("s"))
            .env("LATCH_WATCHDOG_OWNER_IDLE_MS", "1500")
            .env_remove("LATCH_SESSION_ID")
            .env_remove("TMUX");
        command
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    /// A plain shell that paints the trust prompt and then sleeps: nothing
    /// in its identity says it is an agent.
    fn create_shell(&self) -> String {
        let fixture = repo_root().join("fixtures/vt/claude-code-trust-prompt/input.bin");
        let manifest = json!({
            "format_version": 1,
            "launch": {
                "argv": ["/bin/sh", "-c", format!("cat '{}'; exec sleep 600", fixture.display())],
                "cwd": self.temp.path(),
                "env": {},
                "inherit_env": true,
                "size": {"cols": 100, "rows": 30},
            },
            "display": {"name": "plainshell", "source": {"kind": "test"}}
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

    /// Stops the headless owner, clears the incident store with no owner
    /// running (the command takes the lock itself), and lets that command
    /// start a fresh owner. A blocker the new owner still sees opens again.
    fn restart_owner_and_clear(&self) {
        let pid = self.marker_pid().expect("an owner is running");
        unsafe { libc::kill(pid, libc::SIGTERM) };
        wait_until(
            || !self.owner_running(),
            "the owner stops",
            Duration::from_secs(10),
        );
        let (code, cleared) = self.run(&["clear", "--all", "--yes", "--json"]);
        assert_eq!(code, 0, "{cleared}");
        assert!(self.list()["incidents"].as_array().unwrap().is_empty());
    }

    fn create(&self) -> String {
        let bin = self.path("bin");
        fs::create_dir_all(&bin).unwrap();
        let script = bin.join("claude");
        fs::write(
            &script,
            "#!/bin/sh\ncat \"$LATCH_TEST_FIXTURE\"\nstty raw -echo 2>/dev/null\nexec cat > \"$LATCH_TEST_INPUT_LOG\"\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let manifest = json!({
            "format_version": 1,
            "launch": {
                "argv": [script],
                "cwd": self.temp.path(),
                "env": {
                    "LATCH_TEST_FIXTURE": repo_root().join("fixtures/vt/claude-code-trust-prompt/input.bin"),
                    "LATCH_TEST_INPUT_LOG": self.path("input.log"),
                },
                "inherit_env": true,
                "size": {"cols": 100, "rows": 30},
            },
            "display": {"name": "attention", "source": {"kind": "test"}}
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

    /// Runs `latch attention ...` and parses its stdout as one JSON document.
    fn run(&self, args: &[&str]) -> (i32, Value) {
        let output = self.command().arg("attention").args(args).output().unwrap();
        let code = output.status.code().unwrap_or(-1);
        let value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "attention {args:?}: not JSON ({error}): {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        (code, value)
    }

    fn list(&self) -> Value {
        let (code, list) = self.run(&["list", "--json"]);
        assert_eq!(code, 0, "{list}");
        list
    }

    /// Waits for the one incident the fake agent causes and returns it.
    fn wait_incident(&self) -> Value {
        let mut found = None;
        wait_until(
            || {
                let list = self.list();
                found = list["incidents"].get(0).cloned();
                found.is_some()
            },
            "no incident was opened for the trust prompt",
            Duration::from_secs(20),
        );
        found.unwrap()
    }

    fn marker_pid(&self) -> Option<i32> {
        fs::read_to_string(self.home.join("watchdog/headless.pid"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    fn owner_running(&self) -> bool {
        latch::watchdog::owner::owner_running(&self.latch_home())
    }

    fn serve(&mut self, name: &str) -> (usize, PathBuf, PathBuf) {
        let token = self.path(&format!("{name}.token"));
        let ready = self.path(&format!("{name}.ready.json"));
        let child = self
            .command()
            .args(["serve", "--bind", "127.0.0.1:0", "--token-file"])
            .arg(&token)
            .arg("--ready-file")
            .arg(&ready)
            .stdout(Stdio::null())
            .stderr(fs::File::create(self.path(&format!("{name}.log"))).unwrap())
            .spawn()
            .unwrap();
        self.children.push(child);
        wait_until(
            || ready.is_file(),
            "serve did not become ready",
            Duration::from_secs(15),
        );
        (self.children.len() - 1, token, ready)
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
        if let Some(pid) = self.marker_pid() {
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    }
}

fn assert_ok(output: &Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// One authenticated GET against a running gateway.
fn http(ready: &Path, token: &Path, method: &str, target: &str, body: &str) -> (u16, Value) {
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
    let body = response.split("\r\n\r\n").nth(1).unwrap_or_default();
    (
        status,
        serde_json::from_str(body.trim()).unwrap_or(Value::Null),
    )
}

/// A running `latch attention watch --json` whose lines can be waited for.
struct Watch {
    child: Child,
    lines: mpsc::Receiver<Value>,
}

impl Watch {
    fn start(harness: &Harness, args: &[&str]) -> Self {
        let mut child = harness
            .command()
            .args(["attention", "watch", "--json"])
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let value: Value = serde_json::from_str(&line)
                    .unwrap_or_else(|error| panic!("watch line is not JSON ({error}): {line}"));
                if sender.send(value).is_err() {
                    break;
                }
            }
        });
        Self { child, lines }
    }

    fn next(&self, within: Duration) -> Option<Value> {
        self.lines.recv_timeout(within).ok()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn one_incident_reads_the_same_through_list_show_watch_and_the_gateway() {
    let _serial = serial();
    let mut harness = Harness::new(true);
    let session = harness.create();
    let incident = harness.wait_incident();
    let id = incident["incidentId"].as_str().unwrap().to_owned();

    let list = harness.list();
    assert_valid("attention-list", &list);
    assert_eq!(list["schema"], "latch.attention.list/1");
    assert_eq!(list["protocolVersion"], 1);
    assert_eq!(list["incidents"][0]["sessionRef"], session);

    let (code, shown) = harness.run(&["show", &id, "--json"]);
    assert_eq!(code, 0, "{shown}");
    assert_eq!(shown["schema"], "latch.attention.incident/1");
    assert_eq!(shown["protocolVersion"], 1);
    assert_valid("attention-incident", &shown["incident"]);
    for field in ["incidentId", "revision", "status", "summaryCode"] {
        assert_eq!(
            shown["incident"][field], list["incidents"][0][field],
            "{field}"
        );
    }

    let (code, history) = harness.run(&["history", "--json"]);
    assert_eq!(code, 0);
    assert_valid("attention-history", &history);
    assert!(history["incidents"].as_array().unwrap().is_empty());

    let (code, prefs) = harness.run(&["prefs", "get", "--json"]);
    assert_eq!(code, 0);
    assert_valid("attention-preferences", &prefs);

    // The same incident through the gateway, which takes the lock from the
    // headless owner.
    let (_, token, ready) = harness.serve("gw");
    let (status, via_gateway) = http(&ready, &token, "GET", "/v2/attention", "");
    assert_eq!(status, 200, "{via_gateway}");
    assert_valid("attention-list", &via_gateway);
    let (status, one) = http(&ready, &token, "GET", &format!("/v2/attention/{id}"), "");
    assert_eq!(status, 200, "{one}");
    for field in [
        "incidentId",
        "status",
        "summaryCode",
        "category",
        "sessionRef",
    ] {
        assert_eq!(one[field], shown["incident"][field], "{field}");
    }
    // The CLI now talks to the gateway's socket.
    let (_, after_takeover) = harness.run(&["show", &id, "--json"]);
    assert_eq!(after_takeover["incident"]["incidentId"], id);

    // watch: a snapshot-free resume from the list cursor sees an
    // acknowledgement as one event line.
    let cursor = list["asOf"].as_str().unwrap().to_owned();
    let (code, acked) = harness.run(&["ack", &id, "--json"]);
    assert_eq!(code, 0, "{acked}");
    assert_eq!(acked["incident"]["status"], "open", "ack does not resolve");
    let watch = Watch::start(&harness, &["--after", &cursor, "--timeout", "10"]);
    let event = watch.next(Duration::from_secs(10)).expect("an event line");
    assert_valid("attention-event", &event);
    assert_eq!(event["incidentId"], id);
    let mut resumed = event["cursor"].as_str().unwrap().to_owned();
    // Everything the acknowledgement caused, up to the newest cursor.
    while let Some(next) = watch.next(Duration::from_millis(1500)) {
        assert_valid("attention-event", &next);
        resumed = next["cursor"].as_str().unwrap().to_owned();
    }
    // The same cursor over HTTP replays the same event.
    let (status, page) = http(
        &ready,
        &token,
        "GET",
        &format!("/v2/attention/events?after={cursor}"),
        "",
    );
    assert_eq!(status, 200);
    assert_eq!(page["events"][0]["eventId"], event["eventId"]);
    drop(watch);

    // Resuming after the last cursor prints nothing for the length of the run.
    let output = harness
        .command()
        .args([
            "attention",
            "watch",
            "--json",
            "--after",
            &resumed,
            "--timeout",
            "2",
        ])
        .output()
        .unwrap();
    assert_ok(&output);
    assert!(
        output.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );

    // Muting hides nothing.
    let (code, _) = harness.run(&["mute", &session, "--json"]);
    assert_eq!(code, 0);
    let list = harness.list();
    assert_eq!(list["incidents"].as_array().unwrap().len(), 1);
    assert_eq!(list["incidents"][0]["status"], "open");
    let (_, prefs) = harness.run(&["prefs", "get", "--json"]);
    assert!(prefs.to_string().contains(&session));
    let (code, _) = harness.run(&["unmute", &session, "--json"]);
    assert_eq!(code, 0);

    // Human output names the reason, the time and the action.
    let output = harness
        .command()
        .args(["attention", "list"])
        .output()
        .unwrap();
    assert_ok(&output);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("Waiting for directory trust"), "{text}");
    assert!(text.contains("Open terminal"), "{text}");
}

#[test]
fn clear_history_keeps_open_incidents_and_clear_all_gaps_a_running_watch() {
    let _serial = serial();
    let harness = Harness::new(true);
    harness.create();
    let incident = harness.wait_incident();
    let id = incident["incidentId"].as_str().unwrap().to_owned();
    let list = harness.list();
    let cursor = list["asOf"].as_str().unwrap().to_owned();

    // No flag: usage, nothing changes.
    let (code, report) = harness.run(&["clear", "--json"]);
    assert_eq!(code, 2, "{report}");
    assert_eq!(report["schema"], "latch.attention.error/1");
    assert_eq!(harness.list()["incidents"][0]["incidentId"], id);
    // --json without --yes: refused.
    let (code, report) = harness.run(&["clear", "--history", "--json"]);
    assert_eq!(code, 2, "{report}");
    assert_eq!(report["error"]["code"], "confirmation_required");
    assert_eq!(harness.list()["incidents"][0]["incidentId"], id);

    // --history keeps the open incident and leaves history empty.
    let (code, report) = harness.run(&["clear", "--history", "--yes", "--json"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["schema"], "latch.attention.clear/1");
    assert_eq!(report["scope"], "history");
    assert_eq!(report["openRemaining"], 1);
    assert_eq!(harness.list()["incidents"][0]["incidentId"], id);
    let (_, history) = harness.run(&["history", "--json"]);
    assert!(history["incidents"].as_array().unwrap().is_empty());

    // --all with a running watch: gap, then the snapshot inside it.
    let watch = Watch::start(&harness, &["--after", &cursor]);
    thread::sleep(Duration::from_millis(500));
    let (code, report) = harness.run(&["clear", "--all", "--yes", "--json"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["scope"], "all");
    assert_eq!(report["epochChanged"], true);
    assert_eq!(report["removed"]["openIncidents"], 1);
    let gap = watch.next(Duration::from_secs(15)).expect("a gap record");
    assert_valid("attention-snapshot", &gap);
    assert_eq!(gap["gap"], true);
    assert!(gap["snapshot"]["incidents"].is_array());

    // The blocker is still on screen, so it comes back as a new incident.
    wait_until(
        || {
            harness.list()["incidents"]
                .get(0)
                .is_some_and(|new| new["incidentId"] != json!(id))
        },
        "a still-present blocker did not reappear as a new incident",
        Duration::from_secs(20),
    );
}

#[test]
fn with_no_owner_the_commands_take_the_lock_themselves() {
    let _serial = serial();
    let harness = Harness::new(true);
    let home = harness.latch_home();
    // Seed a store the way an owner would have left it: one open incident and
    // one resolved one. No session runs, so no owner starts.
    {
        let engine_dir = latch::attention::attention_dir(&home);
        let mut engine = Engine::open(
            &engine_dir,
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
        let trust = Evidence {
            source: AttentionSource::Screen,
            key: "claude.workspace_trust".into(),
            category: AttentionCategory::NeedsInput,
            kind: AttentionKind::WorkspaceTrust,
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
        send(
            "ses_one",
            WatchChange::Observed {
                evidence: trust.clone(),
            },
        );
        send(
            "ses_one",
            WatchChange::Cleared {
                source: trust.source,
                key: trust.key.clone(),
                reason: ClearReason::Gone,
            },
        );
        send("ses_two", WatchChange::Observed { evidence: trust });
    }
    assert!(!harness.owner_running());

    let list = harness.list();
    assert_valid("attention-list", &list);
    assert_eq!(list["incidents"].as_array().unwrap().len(), 1);
    let (_, history) = harness.run(&["history", "--json"]);
    assert_eq!(history["incidents"].as_array().unwrap().len(), 1);

    let (code, report) = harness.run(&["clear", "--history", "--yes", "--json"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["removed"]["resolvedIncidents"], 1);
    assert_eq!(report["openRemaining"], 1);
    assert_eq!(harness.list()["incidents"].as_array().unwrap().len(), 1);

    let (code, report) = harness.run(&["clear", "--all", "--yes", "--json"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["removed"]["openIncidents"], 1);
    assert!(harness.list()["incidents"].as_array().unwrap().is_empty());
    assert!(
        !harness.owner_running(),
        "a command never leaves the lock held"
    );
}

#[test]
fn in_mode_off_attention_commands_say_so_and_write_nothing() {
    let _serial = serial();
    let harness = Harness::new(false);
    for args in [
        vec!["list", "--json"],
        vec!["history", "--json"],
        vec!["clear", "--history", "--yes", "--json"],
    ] {
        let (code, report) = harness.run(&args);
        assert_eq!(code, 1, "{args:?}: {report}");
        assert_eq!(report["schema"], "latch.attention.error/1");
        assert_eq!(report["error"]["code"], "watchdog_off");
    }
    assert!(!harness.home.join("attention").exists());
    assert!(!harness.owner_running());
}

#[test]
fn a_gateway_that_stops_cleanly_with_sessions_running_hands_the_watch_to_an_owner() {
    let _serial = serial();
    let mut harness = Harness::new(true);
    let session = harness.create();
    harness.wait_incident();
    let (first, _, _) = harness.serve("first");
    let serve_pid = harness.children[first].id();
    // Serve took the lock over from the headless owner the create started.
    wait_until(
        || {
            fs::read_to_string(harness.home.join("conversation-gateway.lock"))
                .ok()
                .and_then(|pid| pid.trim().parse::<u32>().ok())
                == Some(serve_pid)
        },
        "serve did not take the lock",
        Duration::from_secs(10),
    );
    unsafe { libc::kill(serve_pid as i32, libc::SIGTERM) };
    assert!(harness.children[first].wait().unwrap().success());

    wait_until(
        || {
            harness.owner_running()
                && harness
                    .marker_pid()
                    .is_some_and(|pid| pid as u32 != serve_pid)
        },
        "no headless owner took over after serve exited",
        Duration::from_secs(15),
    );
    // The incident survived the hand-off and the new owner answers.
    let list = harness.list();
    assert_eq!(list["incidents"][0]["sessionRef"], session);

    // A serve restarting at once takes over from that owner.
    let (second, _, _) = harness.serve("second");
    let second_pid = harness.children[second].id();
    wait_until(
        || {
            fs::read_to_string(harness.home.join("conversation-gateway.lock"))
                .ok()
                .and_then(|pid| pid.trim().parse::<u32>().ok())
                == Some(second_pid)
        },
        "the restarted serve did not take the lock from the owner",
        Duration::from_secs(10),
    );
}

#[test]
fn a_gateway_stopping_hands_off_only_with_sessions_and_the_watchdog_on() {
    let _serial = serial();
    // No sessions.
    let mut harness = Harness::new(true);
    let (index, _, _) = harness.serve("idle");
    let pid = harness.children[index].id();
    unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    harness.children[index].wait().unwrap();
    thread::sleep(Duration::from_secs(2));
    assert!(!harness.owner_running(), "no session, no owner");
    drop(harness);

    // Sessions running, watchdog off.
    let mut harness = Harness::new(true);
    harness.create();
    wait_until(
        || harness.owner_running(),
        "create starts an owner",
        Duration::from_secs(10),
    );
    harness.set_watchdog(false);
    let (index, _, _) = harness.serve("off");
    let pid = harness.children[index].id();
    unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    harness.children[index].wait().unwrap();
    thread::sleep(Duration::from_secs(2));
    assert!(!harness.owner_running(), "mode off: no hand-off");
}

#[test]
fn any_command_starts_an_owner_when_sessions_run_and_none_holds_the_lock() {
    let _serial = serial();
    let harness = Harness::new(true);
    harness.create();
    // The owner holds its lock before it publishes the PID we need to stop it.
    wait_until(
        || harness.owner_running() && harness.marker_pid().is_some(),
        "create starts an owner and publishes its PID",
        Duration::from_secs(10),
    );
    let pid = harness.marker_pid().expect("marker");
    unsafe { libc::kill(pid, libc::SIGTERM) };
    wait_until(
        || !harness.owner_running(),
        "the owner stops",
        Duration::from_secs(10),
    );
    let _ = fs::remove_file(harness.home.join("watchdog/headless.spawned"));

    // The ordinary read command brings it back, without waiting for it.
    let started = Instant::now();
    let output = harness.command().args(["list", "--json"]).output().unwrap();
    assert_ok(&output);
    let elapsed = started.elapsed();
    wait_until(
        || harness.owner_running() && harness.marker_pid().is_some_and(|fresh| fresh != pid),
        "`latch list` did not start the owner",
        Duration::from_secs(10),
    );
    let fresh = harness.marker_pid().unwrap();
    assert_ne!(fresh, pid);

    // With an owner running the check is a flock probe: `latch list` stays
    // fast.
    let started = Instant::now();
    assert_ok(&harness.command().args(["list", "--json"]).output().unwrap());
    let with_owner = started.elapsed();
    assert!(
        with_owner < Duration::from_secs(3),
        "latch list took {with_owner:?} (first {elapsed:?})"
    );
    assert_eq!(harness.marker_pid(), Some(fresh), "no second owner");
}

#[test]
fn the_command_check_respects_mode_off_and_needs_a_running_session() {
    let _serial = serial();
    // Watchdog on, nothing running.
    let harness = Harness::new(true);
    assert_ok(&harness.command().args(["list", "--json"]).output().unwrap());
    thread::sleep(Duration::from_millis(800));
    assert!(!harness.owner_running(), "no session, no owner");

    // Watchdog off with a session running.
    let harness = Harness::new(false);
    harness.create();
    assert_ok(&harness.command().args(["list", "--json"]).output().unwrap());
    thread::sleep(Duration::from_millis(800));
    assert!(!harness.owner_running(), "mode off, no owner");
    assert!(!harness.home.join("watchdog/headless.pid").exists());

    // Turned back on: the next ordinary command starts one.
    harness.set_watchdog(true);
    assert_ok(&harness.command().args(["list", "--json"]).output().unwrap());
    wait_until(
        || harness.owner_running(),
        "the check did not start an owner",
        Duration::from_secs(10),
    );
}

#[test]
fn an_explicit_watch_survives_an_owner_restart() {
    let _serial = serial();
    let harness = Harness::new(true);
    let session = harness.create_shell();
    wait_until(
        || harness.owner_running(),
        "create starts an owner",
        Duration::from_secs(10),
    );
    thread::sleep(Duration::from_secs(4));
    assert!(
        harness.list()["incidents"].as_array().unwrap().is_empty(),
        "a plain shell is not read as an agent"
    );
    let (code, set) = harness.run(&["watch-session", &session, "--agent", "claude", "--json"]);
    assert_eq!(code, 0, "{set}");
    harness.wait_incident();

    harness.restart_owner_and_clear();
    let reopened = harness.wait_incident();
    assert_eq!(reopened["sessionRef"], session);
    let (_, prefs) = harness.run(&["prefs", "get", "--json"]);
    assert_eq!(prefs["explicitWatches"][0]["sessionRef"], session);
}

#[test]
fn a_muted_session_stays_muted_across_an_owner_restart() {
    let _serial = serial();
    let harness = Harness::new(true);
    let session = harness.create();
    let first = harness.wait_incident();
    assert_eq!(first["muted"], false);
    let (code, muted) = harness.run(&["mute", &session, "--json"]);
    assert_eq!(code, 0, "{muted}");
    assert_eq!(harness.list()["incidents"][0]["muted"], true);

    harness.restart_owner_and_clear();
    let reopened = harness.wait_incident();
    assert_eq!(reopened["sessionRef"], session);
    assert_eq!(reopened["muted"], true, "{reopened}");
    let (_, prefs) = harness.run(&["prefs", "get", "--json"]);
    assert_eq!(prefs["mutedSessions"][0], session);
}

#[test]
fn an_mcp_destination_keeps_the_filters_it_is_created_with_and_refuses_a_url() {
    let _serial = serial();
    let harness = Harness::new(true);
    let (code, created) = harness.run(&[
        "destinations",
        "add",
        "--kind",
        "mcp",
        "--observe",
        "--all-sessions",
        "--category",
        "needs_input",
        "--urgency",
        "action_required",
        "--event-type",
        "opened",
        "--json",
    ]);
    assert_eq!(code, 0, "{created}");
    let filters = &created["destination"]["filters"];
    assert_eq!(filters["categories"], json!(["needs_input"]));
    assert_eq!(filters["urgencies"], json!(["action_required"]));
    assert_eq!(filters["eventTypes"], json!(["opened"]));

    for extra in [
        &["--url", "https://example.invalid/hook"][..],
        &["--allow-local-testing"][..],
    ] {
        let mut args = vec![
            "destinations",
            "add",
            "--kind",
            "mcp",
            "--observe",
            "--all-sessions",
            "--json",
        ];
        args.extend_from_slice(extra);
        let (code, error) = harness.run(&args);
        assert_eq!(code, 1, "{error}");
        assert_eq!(error["error"]["code"], "invalid_request", "{error}");
    }
    let (_, list) = harness.run(&["destinations", "list", "--json"]);
    assert_eq!(list["destinations"].as_array().unwrap().len(), 1);
}
