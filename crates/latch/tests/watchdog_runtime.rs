//! The watchdog runtime against the real `latchd`.
//!
//! Sessions run scripted fake agents that replay recorded or synthetic PTY
//! bytes from `fixtures/vt/` and then block. They are not live agents: what
//! these tests prove is that the runtime reads an unviewed session passively
//! and reports what the screen rules find, not that a given agent version
//! still draws its prompts that way (`docs/WATCHDOG_COVERAGE.md`).
//!
//! Needs a built daemon, like the kernel parity suite:
//!
//! ```text
//! cargo build -p latchd && cargo test -p latch --test watchdog_runtime -- --test-threads=1
//! ```

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use latch::attention::contract::{
    AttentionCategory, AttentionCoverage, AttentionCoverageReason, AttentionKind,
    AttentionObservation, AttentionSource,
};
use latch::session::paths::LatchHome;
use latch::watchdog::rules::Agent;
use latch::watchdog::{
    ClearReason, Runtime, RuntimeConfig, UnwatchReason, WatchChange, WatchEvent,
};
use serde_json::{json, Value};
use tokio::sync::broadcast::{self, error::TryRecvError};

const TRUST_RULE: &str = "claude.workspace_trust";
const TRUST_TEXT: &str = "Yes, I trust this folder";

/// The suite measures latency and holds real PTYs: one case at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

fn daemon_binary() -> PathBuf {
    let path = std::env::var_os("LATCH_E2E_LATCHD_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_BIN_EXE_latch"))
                .parent()
                .expect("latch test binary has a parent")
                .join("latchd")
        });
    fs::canonicalize(&path).unwrap_or_else(|error| {
        panic!(
            "latchd binary {} is unavailable: {error}; run `cargo build -p latchd` or set LATCH_E2E_LATCHD_BIN",
            path.display()
        )
    })
}

fn trust_fixture() -> PathBuf {
    repo_root().join("fixtures/vt/claude-code-trust-prompt/input.bin")
}

struct Harness {
    temp: tempfile::TempDir,
    home: PathBuf,
    daemon: PathBuf,
}

impl Harness {
    /// A fresh Latch root. `watchdog` decides whether `latch create` may
    /// start a headless owner (decision D1); cases that run their own
    /// runtime in-process turn it off so there is exactly one watcher.
    fn new(watchdog: bool) -> Self {
        let temp = tempfile::Builder::new()
            .prefix("latch-wd-")
            .tempdir_in("/tmp")
            .expect("temp dir");
        let home = temp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        if !watchdog {
            fs::write(home.join("config.toml"), "attention.watchdog = \"off\"\n").unwrap();
        }
        Self {
            temp,
            home,
            daemon: daemon_binary(),
        }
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
            // A headless owner started by these commands leaves soon after
            // its last session (debug builds only).
            .env("LATCH_WATCHDOG_OWNER_IDLE_MS", "1500")
            .env_remove("LATCH_SESSION_ID")
            .env_remove("TMUX");
        command
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    /// A fake Claude Code: an executable named `claude` that paints the
    /// recorded trust prompt and then blocks reading its terminal, copying
    /// anything it receives to `input.log`.
    fn fake_claude(&self) -> PathBuf {
        let bin = self.path("bin");
        fs::create_dir_all(&bin).unwrap();
        let script = bin.join("claude");
        if script.is_file() {
            return script;
        }
        fs::write(
            &script,
            "#!/bin/sh\ncat \"$LATCH_TEST_FIXTURE\"\nstty raw -echo 2>/dev/null\nexec cat > \"$LATCH_TEST_INPUT_LOG\"\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    /// A fake agent named `name` running `body` (sh). `$LATCH_TEST_FIXTURE`
    /// and `$LATCH_TEST_INPUT_LOG` are set as for [`Self::fake_claude`]. A
    /// fake `codex` refuses `codex app-server`, so the hosted observer falls
    /// back at once instead of waiting out its deadline (W14 D5).
    fn fake_agent(&self, dir: &str, name: &str, body: &str) -> PathBuf {
        let bin = self.path(dir);
        fs::create_dir_all(&bin).unwrap();
        let script = bin.join(name);
        fs::write(
            &script,
            format!("#!/bin/sh\n[ \"$1\" = app-server ] && exit 1\n{body}"),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn create(&self, argv: &[&str], cols: u16, rows: u16) -> String {
        self.create_with(argv, cols, rows, &trust_fixture())
    }

    fn create_with(&self, argv: &[&str], cols: u16, rows: u16, fixture: &Path) -> String {
        let manifest = json!({
            "format_version": 1,
            "launch": {
                "argv": argv,
                "cwd": self.temp.path(),
                "env": {
                    "LATCH_TEST_FIXTURE": fixture,
                    "LATCH_TEST_INPUT_LOG": self.path("input.log"),
                },
                "inherit_env": true,
                "size": {"cols": cols, "rows": rows},
            },
            "display": {"name": "watchdog", "source": {"kind": "test"}}
        });
        let mut child = self
            .command()
            .args(["create", "--manifest-file", "-", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn latch create");
        serde_json::to_writer(child.stdin.take().unwrap(), &manifest).unwrap();
        let output = child.wait_with_output().expect("wait for create");
        assert_success(&output);
        let created: Value = serde_json::from_slice(&output.stdout).expect("create JSON");
        created["session"]["id"].as_str().unwrap().to_owned()
    }

    fn create_fake_claude(&self) -> String {
        let claude = self.fake_claude();
        self.create(&[claude.to_str().unwrap()], 100, 30)
    }

    fn record(&self, id: &str) -> latchd::paths::KernelRecord {
        latchd::paths::KernelRecord::read(&self.home.join("sessions").join(id))
            .expect("kernel record")
            .expect("kernel record present")
    }

    fn stat(&self, id: &str) -> latchd::protocol::Stat {
        latchd::client::stat(&self.record(id).socket).expect("stat")
    }

    fn visible(&self, id: &str) -> String {
        latchd::client::call(
            &self.record(id).socket,
            &latchd::protocol::Request::Snapshot {
                format: latchd::protocol::SnapshotFormat::Text,
                scrollback_lines: 0,
            },
        )
        .ok()
        .and_then(|reply| reply.text)
        .unwrap_or_default()
    }

    /// When the prompt was first on screen, polled every 5 ms.
    fn wait_painted(&self, id: &str) -> Instant {
        wait_until(
            || self.visible(id).contains(TRUST_TEXT),
            "the fake agent never painted the trust prompt",
            Duration::from_secs(5),
        );
        Instant::now()
    }

    fn stop(&self, id: &str) {
        let _ = self
            .command()
            .args(["stop", id, "--force"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    fn remove_all(&self) {
        for entry in fs::read_dir(self.home.join("sessions"))
            .into_iter()
            .flatten()
        {
            let Ok(entry) = entry else { continue };
            let _ = self
                .command()
                .args(["remove", entry.file_name().to_str().unwrap(), "--force"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    fn runtime(&self) -> Runtime {
        Runtime::start(RuntimeConfig::new(self.latch_home()), None).expect("runtime starts")
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.remove_all();
    }
}

/// Everything a receiver has seen, with waiting helpers.
struct Stream {
    receiver: broadcast::Receiver<WatchEvent>,
    seen: Vec<WatchEvent>,
}

impl Stream {
    fn of(runtime: &Runtime) -> Self {
        Self {
            receiver: runtime.handle().subscribe().0,
            seen: Vec::new(),
        }
    }

    fn drain(&mut self) {
        loop {
            match self.receiver.try_recv() {
                Ok(event) => self.seen.push(event),
                Err(TryRecvError::Lagged(skipped)) => panic!("stream lagged by {skipped}"),
                Err(TryRecvError::Empty | TryRecvError::Closed) => return,
            }
        }
    }

    /// Waits for the first new event matching `want`; returns it and when it
    /// arrived.
    fn wait(
        &mut self,
        within: Duration,
        mut want: impl FnMut(&WatchEvent) -> bool,
    ) -> Option<(WatchEvent, Instant)> {
        let deadline = Instant::now() + within;
        let mut checked = self.seen.len();
        loop {
            self.drain();
            if let Some(found) = self.seen[checked..].iter().find(|event| want(event)) {
                return Some((found.clone(), Instant::now()));
            }
            checked = self.seen.len();
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn for_session<'a>(&'a self, session: &'a str) -> impl Iterator<Item = &'a WatchChange> {
        self.seen
            .iter()
            .filter(move |event| event.session == session)
            .map(|event| &event.change)
    }
}

fn observed<'a>(session: &'a str, rule: &'static str) -> impl Fn(&WatchEvent) -> bool + 'a {
    move |event| {
        event.session == session
            && matches!(&event.change, WatchChange::Observed { evidence }
                if evidence.source == AttentionSource::Screen && evidence.key == rule)
    }
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "command failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn wait_until(mut predicate: impl FnMut() -> bool, message: &str, within: Duration) {
    let deadline = Instant::now() + within;
    while !predicate() {
        assert!(Instant::now() < deadline, "{message}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The central claim: a session started with no viewer, showing a blocking
/// prompt, produces one confirmed observation within five seconds, with no
/// surface ever attached, no input sent and the PTY size untouched.
#[test]
fn an_unviewed_blocking_prompt_is_observed_passively_within_five_seconds() {
    let _serial = serial();
    let harness = Harness::new(false);
    let runtime = harness.runtime();
    let mut stream = Stream::of(&runtime);
    let id = harness.create_fake_claude();
    let painted = harness.wait_painted(&id);

    let (event, at) = stream
        .wait(Duration::from_secs(5), observed(&id, TRUST_RULE))
        .expect("no confirmed observation within 5 s of the prompt being painted");
    let latency = at.saturating_duration_since(painted);
    eprintln!(
        "watchdog latency, prompt on screen -> confirmed observation: {} ms",
        latency.as_millis()
    );
    let WatchChange::Observed { evidence } = event.change else {
        unreachable!()
    };
    assert_eq!(evidence.category, AttentionCategory::NeedsInput);
    assert_eq!(evidence.kind, AttentionKind::WorkspaceTrust);
    assert_eq!(evidence.agent, Some(Agent::ClaudeCode));
    assert_eq!(evidence.rule.map(|rule| rule.version), Some(3));
    assert!(evidence.screen_hash.is_some());

    // Watched from creation: the creation notice, not the 10 s scan.
    let watching = stream
        .for_session(&id)
        .find_map(|change| match change {
            WatchChange::Watching { coverage } => Some(*coverage),
            _ => None,
        })
        .expect("a watching event");
    assert_eq!(watching.coverage, AttentionCoverage::Limited);
    assert_eq!(watching.reason, Some(AttentionCoverageReason::ScreenOnly));

    // Two more evaluation periods: still one observation, nothing cleared.
    thread::sleep(Duration::from_secs(3));
    stream.drain();
    let observations = stream
        .for_session(&id)
        .filter(|change| matches!(change, WatchChange::Observed { .. }))
        .count();
    assert_eq!(observations, 1, "{:#?}", stream.seen);
    assert!(!stream
        .for_session(&id)
        .any(|change| matches!(change, WatchChange::Cleared { .. })));

    let stat = harness.stat(&id);
    assert_eq!(stat.surface_attaches, 0, "the watchdog took the surface");
    assert_eq!(stat.bytes_to_surfaces, 0);
    assert!(!stat.attached);
    assert_eq!((stat.cols, stat.rows), (100, 30), "the PTY was resized");
    assert_eq!(
        fs::read(harness.path("input.log")).unwrap_or_default(),
        b"",
        "input reached the agent"
    );
    let view = runtime
        .handle()
        .sessions()
        .into_iter()
        .find(|view| view.session == id)
        .expect("session view");
    assert_eq!(view.evidence.len(), 1);
    assert_eq!(view.observation, AttentionObservation::Live);

    // Session end clears the evidence and ends the watch.
    harness.stop(&id);
    stream
        .wait(Duration::from_secs(5), |event| {
            event.session == id
                && matches!(
                    event.change,
                    WatchChange::Unwatched {
                        reason: UnwatchReason::Exited
                    }
                )
        })
        .expect("the exit was reported");
    let changes: Vec<_> = stream.for_session(&id).cloned().collect();
    assert!(changes
        .iter()
        .any(|change| matches!(change, WatchChange::Exited { .. })));
    assert!(changes.iter().any(|change| matches!(
        change,
        WatchChange::Cleared { key, reason: ClearReason::SessionExited, .. } if key == TRUST_RULE
    )));
    runtime.stop();
}

#[test]
fn a_session_running_before_the_runtime_starts_is_found_and_observed() {
    let _serial = serial();
    let harness = Harness::new(false);
    let id = harness.create_fake_claude();
    harness.wait_painted(&id);
    let started = Instant::now();
    let runtime = harness.runtime();
    let mut stream = Stream::of(&runtime);
    stream
        .wait(Duration::from_secs(5), observed(&id, TRUST_RULE))
        .expect("an already running session was not observed");
    eprintln!(
        "watchdog latency, runtime start -> confirmed observation of a running session: {} ms",
        started.elapsed().as_millis()
    );
    assert_eq!(harness.stat(&id).surface_attaches, 0);
    runtime.stop();
}

/// A person viewing the session, and a phone viewer that connects and drops
/// away, take and release the surface while the prompt stays up. The
/// observation stands, nothing is cleared, and every attach the kernel
/// counts is the viewers' own.
#[test]
fn viewers_attaching_and_detaching_do_not_disturb_the_observation() {
    let _serial = serial();
    let harness = Harness::new(false);
    let runtime = harness.runtime();
    let mut stream = Stream::of(&runtime);
    let id = harness.create_fake_claude();
    stream
        .wait(Duration::from_secs(6), observed(&id, TRUST_RULE))
        .expect("observed before viewers arrive");
    let socket = harness.record(&id).socket;

    // A desktop viewer at the session's own size, then a phone at its size,
    // which steals the surface and then disconnects without a goodbye.
    let desktop = latchd::client::attach(&socket, 100, 30).expect("desktop attach");
    thread::sleep(Duration::from_millis(2500));
    let phone = latchd::client::attach(&socket, 60, 30).expect("phone attach");
    thread::sleep(Duration::from_millis(2500));
    drop(phone);
    drop(desktop);
    thread::sleep(Duration::from_secs(3));
    stream.drain();

    assert!(
        !stream.for_session(&id).any(|change| matches!(
            change,
            WatchChange::Cleared { .. } | WatchChange::Observation { .. }
        )),
        "{:#?}",
        stream.seen
    );
    let view = runtime
        .handle()
        .sessions()
        .into_iter()
        .find(|view| view.session == id)
        .unwrap();
    assert_eq!(view.evidence.len(), 1);
    assert_eq!(view.evidence[0].key, TRUST_RULE);
    assert_eq!(
        harness.stat(&id).surface_attaches,
        2,
        "only the two viewers attached"
    );
    runtime.stop();
}

/// The owner restarts: the new runtime rechecks the session from scratch and
/// reports the same prompt under the same key, confirmed again.
#[test]
fn an_owner_restart_rechecks_and_reports_the_same_prompt_again() {
    let _serial = serial();
    let harness = Harness::new(false);
    let first = harness.runtime();
    let mut before = Stream::of(&first);
    let id = harness.create_fake_claude();
    let (first_seen, _) = before
        .wait(Duration::from_secs(6), observed(&id, TRUST_RULE))
        .expect("first owner observed it");
    first.stop();
    before.drain();
    assert!(before.for_session(&id).any(|change| matches!(
        change,
        WatchChange::Unwatched {
            reason: UnwatchReason::Stopped
        }
    )));

    let restarted = Instant::now();
    let second = harness.runtime();
    let mut after = Stream::of(&second);
    let (second_seen, _) = after
        .wait(Duration::from_secs(5), observed(&id, TRUST_RULE))
        .expect("the restarted owner observed it again");
    eprintln!(
        "watchdog latency, owner restart -> confirmed observation: {} ms",
        restarted.elapsed().as_millis()
    );
    let (WatchChange::Observed { evidence: a }, WatchChange::Observed { evidence: b }) =
        (first_seen.change, second_seen.change)
    else {
        unreachable!()
    };
    assert_eq!((a.source, &a.key), (b.source, &b.key));
    assert_eq!(a.screen_hash, b.screen_hash);
    assert_eq!(harness.stat(&id).surface_attaches, 0);
    second.stop();
}

/// `latch stop` tells the owner before it signals the session, so the
/// incident engine can tell a stop requested through Latch from a crash.
#[test]
fn a_stop_through_latch_is_announced_before_the_exit() {
    let _serial = serial();
    let harness = Harness::new(false);
    let runtime = harness.runtime();
    let mut stream = Stream::of(&runtime);
    let id = harness.create_fake_claude();
    stream
        .wait(Duration::from_secs(6), observed(&id, TRUST_RULE))
        .expect("observed");
    // Created with the watchdog off so no headless owner competes for the
    // owner socket; `latch stop` sends its notice only when it is on.
    fs::write(
        harness.home.join("config.toml"),
        "attention.watchdog = \"shadow\"\n",
    )
    .unwrap();
    assert_success(&harness.command().args(["stop", &id]).output().unwrap());
    stream
        .wait(Duration::from_secs(10), |event| {
            event.session == id && matches!(event.change, WatchChange::Exited { .. })
        })
        .expect("the exit is observed");
    let changes: Vec<&WatchChange> = stream.for_session(&id).collect();
    let stop = changes
        .iter()
        .position(|change| matches!(change, WatchChange::StopRequested))
        .expect("a stop notice");
    let exit = changes
        .iter()
        .position(|change| matches!(change, WatchChange::Exited { .. }))
        .unwrap();
    assert!(stop < exit, "{changes:#?}");
    runtime.stop();
}

/// A daemon that stops answering (here: stopped with SIGSTOP) makes the
/// session `unknown` after a request deadline. Nothing is cleared or newly
/// observed while it is unknown, and observation resumes when it answers.
#[test]
fn a_kernel_that_stops_answering_is_unknown_and_resolves_nothing() {
    let _serial = serial();
    let harness = Harness::new(false);
    let runtime = harness.runtime();
    let mut stream = Stream::of(&runtime);
    let id = harness.create_fake_claude();
    stream
        .wait(Duration::from_secs(6), observed(&id, TRUST_RULE))
        .expect("observed before the daemon stops");
    let daemon = harness.record(&id).pid;
    assert_eq!(unsafe { libc::kill(daemon, libc::SIGSTOP) }, 0);
    let unknown = stream.wait(Duration::from_secs(5), |event| {
        event.session == id
            && matches!(
                event.change,
                WatchChange::Observation {
                    observation: AttentionObservation::Unknown
                }
            )
    });
    thread::sleep(Duration::from_secs(3));
    stream.drain();
    let frozen = runtime
        .handle()
        .sessions()
        .into_iter()
        .find(|view| view.session == id)
        .unwrap();
    let coverage = runtime
        .handle()
        .coverage()
        .into_iter()
        .find(|coverage| coverage.session_ref == id)
        .unwrap();
    assert_eq!(unsafe { libc::kill(daemon, libc::SIGCONT) }, 0);
    unknown.expect("a stopped daemon was not reported unknown");
    assert_eq!(frozen.observation, AttentionObservation::Unknown);
    assert_eq!(
        frozen.evidence.len(),
        1,
        "evidence must stand while unknown"
    );
    assert_eq!(coverage.coverage, AttentionCoverage::Unavailable);
    assert_eq!(
        coverage.reason,
        Some(AttentionCoverageReason::ObservationLost)
    );

    stream
        .wait(Duration::from_secs(5), |event| {
            event.session == id
                && matches!(
                    event.change,
                    WatchChange::Observation {
                        observation: AttentionObservation::Live
                    }
                )
        })
        .expect("observation came back");
    thread::sleep(Duration::from_secs(1));
    stream.drain();
    let observed_count = stream
        .for_session(&id)
        .filter(|change| matches!(change, WatchChange::Observed { .. }))
        .count();
    assert_eq!(observed_count, 1, "{:#?}", stream.seen);
    assert!(!stream
        .for_session(&id)
        .any(|change| matches!(change, WatchChange::Cleared { .. })));
    runtime.stop();
}

/// A stand-in for the Conversation Hub: what a test sets is what it says.
#[derive(Default)]
struct FakeHub {
    view: Mutex<Option<latch::watchdog::StructuredView>>,
    observed: Mutex<Vec<String>>,
    released: Mutex<Vec<String>>,
}

impl latch::watchdog::StructuredSource for FakeHub {
    fn observe(&self, session: &str) -> bool {
        let mut observed = self.observed.lock().unwrap();
        if !observed.iter().any(|known| known == session) {
            observed.push(session.to_owned());
        }
        true
    }
    fn view(&self, _session: &str) -> Option<latch::watchdog::StructuredView> {
        self.view.lock().unwrap().clone()
    }
    fn release(&self, session: &str) {
        self.released.lock().unwrap().push(session.to_owned());
    }
}

/// Structured evidence: a pending Hub request is reported at once (no
/// second read: the Hub is authoritative), cleared when it resolves, and
/// together with screen rules gives full coverage.
#[test]
fn hub_requests_are_structured_evidence_and_clear_when_resolved() {
    use latch::watchdog::{AgentPhase, PendingRequest, StructuredView};
    let _serial = serial();
    let harness = Harness::new(false);
    let hub = std::sync::Arc::new(FakeHub::default());
    *hub.view.lock().unwrap() = Some(StructuredView::new(AgentPhase::Working));
    let runtime = Runtime::start(
        RuntimeConfig::new(harness.latch_home()),
        Some(hub.clone() as std::sync::Arc<dyn latch::watchdog::StructuredSource>),
    )
    .unwrap();
    let mut stream = Stream::of(&runtime);
    let id = harness.create_fake_claude();
    stream
        .wait(Duration::from_secs(5), |event| {
            event.session == id
                && matches!(
                    event.change,
                    WatchChange::Phase {
                        phase: AgentPhase::Working
                    }
                )
        })
        .expect("the Hub phase was reported");
    *hub.view.lock().unwrap() = Some(StructuredView {
        pending: Some(PendingRequest {
            request_id: "req_1".into(),
            request_kind: Some("command".into()),
        }),
        ..StructuredView::new(AgentPhase::AwaitingInput)
    });
    let (event, _) = stream
        .wait(Duration::from_secs(3), |event| {
            event.session == id
                && matches!(&event.change, WatchChange::Observed { evidence }
                    if evidence.source == AttentionSource::Structured)
        })
        .expect("the pending request was reported");
    let WatchChange::Observed { evidence } = event.change else {
        unreachable!()
    };
    assert_eq!(evidence.key, "req_1");
    assert_eq!(evidence.kind, AttentionKind::Permission);
    assert_eq!(evidence.request_kind.as_deref(), Some("command"));
    let coverage = runtime
        .handle()
        .coverage()
        .into_iter()
        .find(|coverage| coverage.session_ref == id)
        .unwrap();
    assert_eq!(coverage.coverage, AttentionCoverage::Full);

    *hub.view.lock().unwrap() = Some(StructuredView::new(AgentPhase::Working));
    stream
        .wait(Duration::from_secs(3), |event| {
            event.session == id
                && matches!(&event.change, WatchChange::Cleared { source: AttentionSource::Structured, key, reason: ClearReason::Gone } if key == "req_1")
        })
        .expect("the resolved request was cleared");
    harness.stop(&id);
    stream
        .wait(Duration::from_secs(5), |event| {
            event.session == id && matches!(event.change, WatchChange::Unwatched { .. })
        })
        .expect("unwatched after exit");
    assert_eq!(*hub.observed.lock().unwrap(), vec![id.clone()]);
    assert_eq!(*hub.released.lock().unwrap(), vec![id]);
    runtime.stop();
}

/// More running sessions than the limit: the most recently active are
/// watched and the rest are reported, not silently dropped.
#[test]
fn capacity_overflow_reports_the_sessions_left_unwatched() {
    let _serial = serial();
    let harness = Harness::new(false);
    let ids: Vec<String> = (0..3)
        .map(|_| harness.create(&["/bin/sh", "-c", "exec sleep 600"], 80, 24))
        .collect();
    let mut config = RuntimeConfig::new(harness.latch_home());
    config.capacity = 2;
    let runtime = Runtime::start(config, None).unwrap();
    let handle = runtime.handle();
    wait_until(
        || {
            let capacity = handle.capacity();
            capacity.watched == 2 && capacity.dropped == 1
        },
        "capacity was not reported",
        Duration::from_secs(5),
    );
    let capacity = handle.capacity();
    assert_eq!(capacity.limit, 2);
    let coverage = handle.coverage();
    assert_eq!(coverage.len(), 3);
    let excess: Vec<_> = coverage
        .iter()
        .filter(|coverage| coverage.reason == Some(AttentionCoverageReason::Capacity))
        .collect();
    assert_eq!(excess.len(), 1);
    assert_eq!(excess[0].coverage, AttentionCoverage::Unavailable);
    assert!(ids.contains(&excess[0].session_ref));
    runtime.stop();
}

/// A shell that prints an agent's prompt is still a shell: the identical
/// screen is evaluated only when a known agent executable leads the
/// foreground job and the screen carries that agent's signature.
#[test]
fn shell_output_alone_never_marks_a_session_as_an_agent() {
    let _serial = serial();
    let harness = Harness::new(false);
    let runtime = harness.runtime();
    let mut stream = Stream::of(&runtime);
    // A job-control shell runs `cat`, which prints the prompt and blocks.
    let fixture = trust_fixture();
    let printed = harness.create(
        &[
            "/bin/bash",
            "-c",
            &format!("set -m; cat '{}' -; sleep 600", fixture.display()),
        ],
        100,
        30,
    );
    harness.wait_painted(&printed);
    // The same, but the foreground executable is named `claude`.
    let bin = harness.path("agent-bin");
    fs::create_dir_all(&bin).unwrap();
    let cat = ["/bin/cat", "/usr/bin/cat"]
        .into_iter()
        .find(|path| Path::new(path).exists())
        .expect("cat");
    fs::copy(cat, bin.join("claude")).unwrap();
    // macOS kills a copied system binary on launch (SIGKILL, launch
    // constraints); an ad-hoc signature makes the copy an ordinary program.
    #[cfg(target_os = "macos")]
    assert_success(
        &Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(bin.join("claude"))
            .output()
            .expect("codesign"),
    );
    // Where `cat` is one name of a multi-call binary (Ubuntu 26.04 ships
    // such coreutils), a copy named `claude` is no longer `cat` and prints
    // nothing. There the stand-in is a copy of bash that prints the file
    // with builtins and then blocks on a read, so the foreground executable
    // is still the one named `claude`.
    let claude = bin.join("claude");
    let prints = Command::new(&claude)
        .arg(&fixture)
        .stdin(std::process::Stdio::null())
        .output()
        .map(|output| output.status.success() && !output.stdout.is_empty())
        .unwrap_or(false);
    let foreground = if prints {
        format!("'{}' '{}' -", claude.display(), fixture.display())
    } else {
        fs::remove_file(&claude).unwrap();
        fs::copy("/bin/bash", &claude).unwrap();
        format!(
            "'{}' -c 'printf %s \"$(<\"$1\")\"; read -r _' claude '{}'",
            claude.display(),
            fixture.display()
        )
    };
    let agent = harness.create(
        &[
            "/bin/bash",
            "-c",
            &format!("set -m; {foreground}; sleep 600"),
        ],
        100,
        30,
    );
    harness.wait_painted(&agent);

    stream
        .wait(Duration::from_secs(6), observed(&agent, TRUST_RULE))
        .expect("an agent in a shell's foreground was not observed");
    thread::sleep(Duration::from_secs(3));
    stream.drain();
    assert!(
        !stream
            .for_session(&printed)
            .any(|change| matches!(change, WatchChange::Observed { .. })),
        "{:#?}",
        stream.seen
    );
    let views = runtime.handle().sessions();
    let shell = views.iter().find(|view| view.session == printed).unwrap();
    assert_eq!(shell.agent, None);
    assert_eq!(shell.coverage.coverage, AttentionCoverage::Unavailable);
    assert_eq!(
        shell.coverage.reason,
        Some(AttentionCoverageReason::UnsupportedAgent)
    );
    let identified = views.iter().find(|view| view.session == agent).unwrap();
    assert_eq!(identified.agent, Some(Agent::ClaudeCode));
    assert!(identified.agent_from_foreground);
    assert!(stream.for_session(&agent).any(|change| matches!(
        change,
        WatchChange::Foreground {
            agent: Some(Agent::ClaudeCode)
        }
    )));
    runtime.stop();
}

/// An explicit watch setting reads a shell session's screen as an agent's,
/// and turning it off stops reading it.
#[test]
fn an_explicit_watch_setting_overrides_identity() {
    let _serial = serial();
    let harness = Harness::new(false);
    let runtime = harness.runtime();
    let handle = runtime.handle();
    let mut stream = Stream::of(&runtime);
    let fixture = trust_fixture();
    let id = harness.create(
        &[
            "/bin/sh",
            "-c",
            &format!("cat '{}'; exec sleep 600", fixture.display()),
        ],
        100,
        30,
    );
    harness.wait_painted(&id);
    thread::sleep(Duration::from_secs(2));
    handle.set_watch(&id, latch::watchdog::WatchSetting::Agent(Agent::ClaudeCode));
    stream
        .wait(Duration::from_secs(5), observed(&id, TRUST_RULE))
        .expect("the explicit watch read the screen");
    handle.set_watch(&id, latch::watchdog::WatchSetting::Off);
    stream
        .wait(Duration::from_secs(5), |event| {
            event.session == id
                && matches!(&event.change, WatchChange::Cleared { key, .. } if key == TRUST_RULE)
        })
        .expect("turning the watch off cleared the screen evidence");
    runtime.stop();
}

/// Decision D1 end to end: `latch create` with no owner running starts a
/// headless owner that watches the session; `latch serve` takes the Hub
/// over from it; with the gateway gone and every session ended, a new
/// headless owner leaves on its own.
#[test]
fn latch_create_starts_a_headless_owner_that_yields_to_serve_and_exits_with_the_last_session() {
    let _serial = serial();
    let harness = Harness::new(true);
    let home = harness.latch_home();
    assert!(!latch::watchdog::owner::owner_running(&home));
    let claude = harness.fake_claude();
    let mut create = harness.command();
    let manifest = json!({
        "format_version": 1,
        "launch": {
            "argv": [claude],
            "cwd": harness.temp.path(),
            "env": {
                "LATCH_TEST_FIXTURE": trust_fixture(),
                "LATCH_TEST_INPUT_LOG": harness.path("input.log"),
            },
            "inherit_env": true,
            "size": {"cols": 100, "rows": 30},
        },
        "display": {"name": "watchdog", "source": {"kind": "test"}}
    });
    let mut child = create
        .args(["create", "--manifest-file", "-", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), &manifest).unwrap();
    // `create --json` must return promptly: the owner holds none of its pipes.
    let returned = Instant::now();
    let output = child.wait_with_output().unwrap();
    assert!(returned.elapsed() < Duration::from_secs(5));
    assert_success(&output);
    let created: Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = created["session"]["id"].as_str().unwrap().to_owned();

    let log = harness.home.join("watchdog/headless.log");
    wait_until(
        || {
            fs::read_to_string(&log)
                .unwrap_or_default()
                .contains(&format!("{id} #"))
                && fs::read_to_string(&log)
                    .unwrap_or_default()
                    .contains("observed Screen claude.workspace_trust NeedsInput/WorkspaceTrust")
        },
        "the headless owner did not observe the prompt",
        Duration::from_secs(10),
    );
    assert!(latch::watchdog::owner::owner_running(&home));
    let headless: i32 = fs::read_to_string(harness.home.join("watchdog/headless.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let text = fs::read_to_string(&log).unwrap();
    assert!(!text.contains(TRUST_TEXT), "screen text reached the log");

    // The gateway starts and takes the Hub over.
    let token = harness.path("serve.token");
    let ready = harness.path("serve.ready.json");
    let mut serve = harness
        .command()
        .args(["serve", "--bind", "127.0.0.1:0", "--token-file"])
        .arg(&token)
        .arg("--ready-file")
        .arg(&ready)
        .stdout(Stdio::null())
        .stderr(fs::File::create(harness.path("serve.log")).unwrap())
        .spawn()
        .unwrap();
    wait_until(
        || ready.is_file(),
        "latch serve did not take over from the headless owner",
        Duration::from_secs(10),
    );
    let holder: u32 = fs::read_to_string(harness.home.join("conversation-gateway.lock"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(holder, serve.id(), "serve holds the Hub lock");
    assert!(fs::read_to_string(&log)
        .unwrap()
        .contains(&format!("headless owner {headless} exiting (signalled)")));
    // The gateway hosts the runtime too, with the Hub as structured source.
    wait_until(
        || {
            let log = fs::read_to_string(harness.path("serve.log")).unwrap_or_default();
            log.contains(&format!("{id} #"))
                && log.contains("observed Screen claude.workspace_trust")
                && log.contains("coverage Full")
        },
        "the gateway's watchdog did not observe the prompt with Hub coverage",
        Duration::from_secs(10),
    );
    assert_eq!(harness.stat(&id).surface_attaches, 0);
    let _ = serve.kill();
    let _ = serve.wait();

    // No owner now. The next `latch create` starts a new headless owner,
    // which leaves once every session has ended.
    let shell = harness.create(&["/bin/sh", "-c", "exec sleep 600"], 80, 24);
    wait_until(
        || latch::watchdog::owner::owner_running(&home),
        "no headless owner after the gateway left",
        Duration::from_secs(5),
    );
    harness.stop(&id);
    harness.stop(&shell);
    wait_until(
        || !latch::watchdog::owner::owner_running(&home),
        "the headless owner outlived the last session",
        Duration::from_secs(15),
    );
    assert!(fs::read_to_string(&log)
        .unwrap()
        .contains("exiting (no sessions)"));
}

/// A fake control plane on loopback: records each `POST /v1/attention` and
/// answers 202. One request per connection.
struct FakeControlPlane {
    address: std::net::SocketAddr,
    requests: std::sync::Arc<Mutex<Vec<(String, Value)>>>,
}

impl FakeControlPlane {
    fn start() -> Self {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = std::sync::Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                    head.push_str(&line);
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                recorded.lock().unwrap().push((head, json));
                let reply = r#"{"delivered":true}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        Self { address, requests }
    }

    fn requests(&self) -> Vec<(String, Value)> {
        self.requests.lock().unwrap().clone()
    }
}

/// W8b end to end: Desktop closed, only the headless owner `latch create`
/// starts. A session blocked at a trust prompt opens an incident, the owner
/// spools one alert for the paired phone and its own forwarder sends exactly
/// one sealed request to a fake control plane, with the alert-only
/// forwarding credential Desktop writes to
/// `remote-access/attention-forwarder.credential` (W8c, option B; the same
/// backend on macOS and Linux).
#[test]
fn a_blocked_session_with_only_the_headless_owner_sends_exactly_one_sealed_push() {
    use latch::cli::remote_access;
    use std::os::unix::fs::OpenOptionsExt;
    const TOKEN: &str = "afc_0123456789abcdef0123456789abcdef.0011223344556677889900aabbccddeeff0011223344556677889900aabbccdd";
    let _serial = serial();
    let harness = Harness::new(true);
    fs::write(
        harness.home.join("config.toml"),
        "attention.watchdog = \"on\"\n",
    )
    .unwrap();
    let home = harness.latch_home();
    remote_access::set_enabled(&home, true).unwrap();
    remote_access::authorize_enrollment(
        &home,
        &format!("enr_{}", "5".repeat(32)),
        &"ef".repeat(32),
        "Phone",
        remote_access::DevicePermission::Interact,
        &format!("dev_{}", "6".repeat(32)),
    )
    .unwrap();
    let device = remote_access::list_devices(&home).unwrap()[0]
        .device_id
        .clone();
    remote_access::set_notification_key(&home, &device, &"22".repeat(32)).unwrap();
    let plane = FakeControlPlane::start();
    let credentials = harness
        .home
        .join("remote-access/attention-forwarder.credential");
    fs::set_permissions(
        credentials.parent().unwrap(),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&credentials)
        .unwrap();
    std::io::Write::write_all(
        &mut file,
        json!({
            "version": 1,
            "address": format!("http://{}", plane.address),
            "token": TOKEN,
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    drop(file);

    let id = harness.create_fake_claude();
    wait_until(
        || !plane.requests().is_empty(),
        "the headless owner never forwarded the blocker",
        Duration::from_secs(30),
    );
    // Several more forwarder passes: still exactly one request.
    thread::sleep(Duration::from_secs(6));
    let requests = plane.requests();
    assert_eq!(requests.len(), 1, "exactly one push for one incident");
    let (head, body) = &requests[0];
    assert!(head.starts_with("POST /v1/attention "));
    assert!(head.to_ascii_lowercase().contains(&format!(
        "authorization: bearer {}",
        TOKEN.to_ascii_lowercase()
    )));
    assert_eq!(body["clientDeviceId"], format!("dev_{}", "6".repeat(32)));
    assert!(body["incidentId"].as_str().unwrap().starts_with("inc_"));
    assert!(body["sealed"]
        .as_str()
        .is_some_and(|sealed| !sealed.is_empty()));
    let text = body.to_string();
    for forbidden in [
        id.as_str(),
        "watchdog",
        "workspace_trust",
        "needs_input",
        TOKEN,
    ] {
        assert!(!text.contains(forbidden), "request carries {forbidden}");
    }
    let log = fs::read_to_string(harness.home.join("watchdog/headless.log")).unwrap();
    assert!(log.contains("forwarder forwarding"), "{log}");
    assert!(!log.contains(TOKEN) && !log.contains(TRUST_TEXT));
    assert!(!log.contains("afc_"), "{log}");
    harness.stop(&id);
}

fn own_cpu() -> Duration {
    // SAFETY: getrusage fills a struct we own.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let time = |value: libc::timeval| {
        Duration::from_secs(value.tv_sec as u64) + Duration::from_micros(value.tv_usec as u64)
    };
    time(usage.ru_utime) + time(usage.ru_stime)
}

/// CPU the session daemons used, from `/proc` (Linux only).
fn daemons_cpu(pids: &[i32]) -> Option<Duration> {
    // SAFETY: sysconf only reads a constant.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks <= 0 {
        return None;
    }
    let mut total = 0u64;
    for pid in pids {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
        total += fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?;
    }
    Some(Duration::from_secs_f64(total as f64 / ticks as f64))
}

/// Idle cost with 32 sessions: 16 fake agents holding a confirmed prompt
/// (the 2 s cadence) and 16 idle shells (the 10 s cadence). Prints the
/// runtime's own CPU and the extra CPU its requests cost the daemons.
///
/// `cargo test -p latch --test watchdog_runtime -- --ignored --nocapture idle_cost`
#[test]
#[ignore = "a measurement, not a check; takes about two minutes"]
fn idle_cost_with_32_sessions() {
    let _serial = serial();
    let harness = Harness::new(false);
    let mut ids = Vec::new();
    for _ in 0..16 {
        ids.push(harness.create_fake_claude());
    }
    for _ in 0..16 {
        ids.push(harness.create(&["/bin/sh", "-c", "exec sleep 600"], 80, 24));
    }
    let pids: Vec<i32> = ids.iter().map(|id| harness.record(id).pid).collect();
    thread::sleep(Duration::from_secs(5));
    let window = Duration::from_secs(45);

    let before = daemons_cpu(&pids);
    thread::sleep(window);
    let baseline = daemons_cpu(&pids)
        .zip(before)
        .map(|(after, before)| after - before);

    let runtime = harness.runtime();
    wait_until(
        || runtime.handle().capacity().watched == 32,
        "not every session is watched",
        Duration::from_secs(15),
    );
    // Let every prompt be confirmed and every shell settle on its idle timer.
    thread::sleep(Duration::from_secs(15));
    let confirmed = runtime
        .handle()
        .sessions()
        .iter()
        .filter(|view| !view.evidence.is_empty())
        .count();
    assert_eq!(confirmed, 16);
    let own_before = own_cpu();
    let before = daemons_cpu(&pids);
    thread::sleep(window);
    let own = own_cpu() - own_before;
    let watched = daemons_cpu(&pids)
        .zip(before)
        .map(|(after, before)| after - before);
    runtime.stop();

    let percent = |cpu: Duration| 100.0 * cpu.as_secs_f64() / window.as_secs_f64();
    eprintln!(
        "watchdog idle cost, 32 sessions over {} s: runtime {:.3}% of one core ({} ms)",
        window.as_secs(),
        percent(own),
        own.as_millis()
    );
    if let (Some(baseline), Some(watched)) = (baseline, watched) {
        eprintln!(
            "  daemons: {:.3}% of one core unwatched, {:.3}% watched ({} ms vs {} ms)",
            percent(baseline),
            percent(watched),
            baseline.as_millis(),
            watched.as_millis()
        );
    }
    assert!(
        percent(own) < 1.0,
        "runtime idle cost is 1% of a core or more"
    );
}

/// A fake agent that paints a captured or synthetic screen and then waits.
const PAINT_AND_WAIT: &str =
    "cat \"$LATCH_TEST_FIXTURE\"\nstty raw -echo 2>/dev/null\nexec cat > \"$LATCH_TEST_INPUT_LOG\"\n";

/// W15 D6: the captured Codex 0.177.3 update prompt, replayed by a fake
/// `codex` with no viewer, opens exactly one `needs_input` incident through
/// the real daemon, runtime and incident engine; its quoted, shell-cat and
/// stale negatives, replayed the same way, open none.
#[test]
fn the_captured_codex_update_prompt_opens_one_incident_end_to_end_and_its_negatives_none() {
    use latch::attention::{EngineConfig, ListFilter, SystemClock, WatchdogMode};
    let _serial = serial();
    let harness = Harness::new(false);
    let runtime = harness.runtime();
    let attention_dir = harness.path("attention");
    let running = latch::attention::start_in(
        &attention_dir,
        EngineConfig {
            mode: WatchdogMode::Shadow,
            ..EngineConfig::default()
        },
        std::sync::Arc::new(SystemClock),
        std::sync::Arc::new(runtime.handle()),
    )
    .expect("engine starts");
    let mut stream = Stream::of(&runtime);
    let codex = harness.fake_agent("codex-bin", "codex", PAINT_AND_WAIT);
    let fixture = |name: &str| repo_root().join("fixtures/vt").join(name).join("input.bin");
    let prompt = harness.create_with(
        &[codex.to_str().unwrap()],
        100,
        30,
        &fixture("codex-update-prompt"),
    );
    let negatives: Vec<String> = [
        "wd-codex-update-quoted",
        "wd-codex-update-shell-cat",
        "wd-codex-update-stale",
    ]
    .iter()
    .map(|name| harness.create_with(&[codex.to_str().unwrap()], 100, 30, &fixture(name)))
    .collect();

    stream
        .wait(
            Duration::from_secs(10),
            observed(&prompt, "codex.update_prompt"),
        )
        .expect("the update prompt was observed");
    let attention = running.attention();
    wait_until(
        || !attention.list(&ListFilter::default()).incidents.is_empty(),
        "no incident opened for the update prompt",
        Duration::from_secs(5),
    );
    // Several more evaluation periods for every session.
    thread::sleep(Duration::from_secs(6));
    let incidents = attention.list(&ListFilter::default()).incidents;
    assert_eq!(incidents.len(), 1, "{incidents:#?}");
    let incident = &incidents[0];
    assert_eq!(incident.session_ref, prompt);
    assert_eq!(incident.category, AttentionCategory::NeedsInput);
    assert_eq!(incident.kind, AttentionKind::Choice);
    for negative in &negatives {
        assert!(
            !stream
                .for_session(negative)
                .any(|change| matches!(change, WatchChange::Observed { .. })),
            "a negative was observed: {:#?}",
            stream.for_session(negative).collect::<Vec<_>>()
        );
    }
    assert_eq!(
        fs::read(harness.path("input.log")).unwrap_or_default(),
        b"",
        "input reached the agent"
    );
    running.stop();
    runtime.stop();
}

/// Progress evidence: output that changes the screen outside the agent's
/// status row is progress; a spinner redrawing its own row is not. No event
/// carries screen text.
#[test]
fn new_output_is_progress_and_a_spinner_alone_is_not() {
    use latch::watchdog::ProgressSignal;
    let _serial = serial();
    let harness = Harness::new(false);
    let writer = harness.fake_agent(
        "writer-bin",
        "claude",
        "i=0\nwhile [ $i -lt 40 ]; do printf 'zebracorn line %s\\r\\n' $i; sleep 0.25; i=$((i+1)); done\nexec cat > \"$LATCH_TEST_INPUT_LOG\"\n",
    );
    let spinner = harness.fake_agent(
        "spinner-bin",
        "claude",
        "printf '\\342\\227\\217 zebracorn plan\\r\\n\\r\\n'\ni=0\nwhile [ $i -lt 40 ]; do printf '\\r\\033[2K\\342\\234\\273 Thinking %ss (esc to interrupt)' $i; sleep 0.25; i=$((i+1)); done\nexec cat > \"$LATCH_TEST_INPUT_LOG\"\n",
    );
    let spinning = harness.create(&[spinner.to_str().unwrap()], 100, 30);
    // Watch only once the spinner is drawn: its first paint is a real change.
    wait_until(
        || harness.visible(&spinning).contains("Thinking"),
        "the spinner was never painted",
        Duration::from_secs(5),
    );
    let runtime = harness.runtime();
    let mut stream = Stream::of(&runtime);
    let writing = harness.create(&[writer.to_str().unwrap()], 100, 30);
    stream
        .wait(Duration::from_secs(8), |event| {
            event.session == writing
                && matches!(
                    event.change,
                    WatchChange::Progress {
                        signal: ProgressSignal::Screen
                    }
                )
        })
        .expect("changing output was reported as progress");
    thread::sleep(Duration::from_secs(4));
    stream.drain();
    assert!(
        !stream
            .for_session(&spinning)
            .any(|change| matches!(change, WatchChange::Progress { .. })),
        "a spinner alone was reported as progress: {:#?}",
        stream.for_session(&spinning).collect::<Vec<_>>()
    );
    // At most one progress report per interval.
    let reports = stream
        .for_session(&writing)
        .filter(|change| matches!(change, WatchChange::Progress { .. }))
        .count();
    assert_eq!(reports, 1);
    for event in &stream.seen {
        let json = serde_json::to_string(event).unwrap();
        for text in ["zebracorn", "Thinking", "line"] {
            assert!(!json.contains(text), "screen text in an event: {json}");
        }
    }
    runtime.stop();
}

/// W15: a turn the Hub saw end in an error is one structured observation,
/// carrying the error's class and nothing else; transcript growth is
/// progress; the next turn clears the error.
#[test]
fn a_hub_turn_that_ends_in_an_error_is_one_structured_observation() {
    use latch::watchdog::{AgentPhase, ProgressSignal, StructuredView, TurnErrorClass};
    let _serial = serial();
    let harness = Harness::new(false);
    let hub = std::sync::Arc::new(FakeHub::default());
    *hub.view.lock().unwrap() = Some(StructuredView::new(AgentPhase::Working));
    let runtime = Runtime::start(
        RuntimeConfig::new(harness.latch_home()),
        Some(hub.clone() as std::sync::Arc<dyn latch::watchdog::StructuredSource>),
    )
    .unwrap();
    let mut stream = Stream::of(&runtime);
    let id = harness.create_fake_claude();
    stream
        .wait(Duration::from_secs(5), |event| {
            event.session == id && matches!(event.change, WatchChange::Phase { .. })
        })
        .expect("the Hub phase was reported");
    *hub.view.lock().unwrap() = Some(StructuredView {
        transcript_changes: 3,
        ..StructuredView::new(AgentPhase::Working)
    });
    stream
        .wait(Duration::from_secs(3), |event| {
            event.session == id
                && matches!(
                    event.change,
                    WatchChange::Progress {
                        signal: ProgressSignal::Transcript
                    }
                )
        })
        .expect("transcript growth was reported as progress");
    *hub.view.lock().unwrap() = Some(StructuredView {
        turn_error: Some(TurnErrorClass::Api),
        transcript_changes: 5,
        ..StructuredView::new(AgentPhase::Idle)
    });
    let (event, _) = stream
        .wait(Duration::from_secs(3), |event| {
            event.session == id
                && matches!(&event.change, WatchChange::Observed { evidence }
                    if evidence.source == AttentionSource::Structured)
        })
        .expect("the turn error was reported");
    let WatchChange::Observed { evidence } = &event.change else {
        unreachable!()
    };
    assert_eq!(evidence.key, "turn_error");
    assert_eq!(evidence.category, AttentionCategory::ConnectionProblem);
    assert_eq!(evidence.kind, AttentionKind::RetriesExhausted);
    assert_eq!(evidence.request_kind.as_deref(), Some("api_error"));
    assert_eq!(evidence.rule, None);
    assert_eq!(evidence.screen_hash, None);
    thread::sleep(Duration::from_secs(3));
    stream.drain();
    let structured = stream
        .for_session(&id)
        .filter(|change| matches!(change, WatchChange::Observed { evidence } if evidence.source == AttentionSource::Structured))
        .count();
    assert_eq!(structured, 1, "{:#?}", stream.seen);

    *hub.view.lock().unwrap() = Some(StructuredView::new(AgentPhase::Working));
    stream
        .wait(Duration::from_secs(3), |event| {
            event.session == id
                && matches!(&event.change, WatchChange::Cleared { source: AttentionSource::Structured, key, reason: ClearReason::Gone } if key == "turn_error")
        })
        .expect("the next turn cleared the error");
    harness.stop(&id);
    runtime.stop();
}

impl Harness {
    /// A stand-in `codex` the foreground check recognises: a copy of bash
    /// named `codex`, so the executable leading the foreground job is one
    /// named `codex` while it runs a script.
    fn codex_binary(&self) -> PathBuf {
        let bin = self.path("codex-exit-bin");
        fs::create_dir_all(&bin).unwrap();
        let codex = bin.join("codex");
        if !codex.is_file() {
            fs::copy("/bin/bash", &codex).unwrap();
            // macOS kills a copied system binary on launch; an ad-hoc
            // signature makes the copy an ordinary program.
            #[cfg(target_os = "macos")]
            assert_success(
                &Command::new("/usr/bin/codesign")
                    .args(["--force", "--sign", "-"])
                    .arg(&codex)
                    .output()
                    .expect("codesign"),
            );
        }
        codex
    }
}

fn vt_input(name: &str) -> PathBuf {
    repo_root().join("fixtures/vt").join(name).join("input.bin")
}

fn exit_error_observed(session: &str) -> impl Fn(&WatchEvent) -> bool + '_ {
    observed(session, "codex.exit_error")
}

/// W20: Codex ending on an error in a shell session's foreground, with the
/// shell back, is one observation of the error's class: no screen text, and
/// one incident together with the error the live screen already showed. An
/// agent started again in that session clears it.
#[test]
fn codex_ending_on_an_error_in_a_shell_is_one_observation_of_its_class() {
    use latch::attention::{EngineConfig, ListFilter, SystemClock, WatchdogMode};
    let _serial = serial();
    let harness = Harness::new(false);
    let runtime = harness.runtime();
    let attention_dir = harness.path("attention");
    let running = latch::attention::start_in(
        &attention_dir,
        EngineConfig {
            mode: WatchdogMode::Shadow,
            ..EngineConfig::default()
        },
        std::sync::Arc::new(SystemClock),
        std::sync::Arc::new(runtime.handle()),
    )
    .expect("engine starts");
    let mut stream = Stream::of(&runtime);
    let codex = harness.codex_binary();
    let (ended, restart) = (harness.path("ended"), harness.path("restart"));
    // A job-control shell runs Codex, which shows its give-up error, then
    // ends; the shell waits (builtins only, so it keeps the foreground) and
    // starts Codex again. The trailing command keeps bash from replacing
    // itself with the last Codex, which would make Codex the session leader.
    let script = format!(
        "set -m\n\
         '{codex}' -c 'cat \"$1\"; until [ -e \"$2\" ]; do sleep 0.1; done; cat \"$3\"' codex '{live}' '{ended}' '{exit}'\n\
         until [ -e '{restart}' ]; do read -t 1 -r _; done\n\
         '{codex}' -c 'cat \"$1\"; while :; do sleep 1; done' codex '{idle}'\n\
         exit 0\n",
        codex = codex.display(),
        live = vt_input("wd-codex-stream-retry-gave-up-80x24").display(),
        exit = vt_input("wd-codex-exit-error-80x24").display(),
        idle = vt_input("wd-codex-idle").display(),
        ended = ended.display(),
        restart = restart.display(),
    );
    let id = harness.create(&["/bin/bash", "-c", &script], 80, 24);
    stream
        .wait(Duration::from_secs(10), observed(&id, "codex.stream_retry"))
        .expect("the live give-up error was observed");
    let attention = running.attention();
    wait_until(
        || attention.list(&ListFilter::default()).incidents.len() == 1,
        "no incident opened for the live give-up error",
        Duration::from_secs(5),
    );

    fs::write(&ended, b"").unwrap();
    let (event, _) = stream
        .wait(Duration::from_secs(10), exit_error_observed(&id))
        .expect("the error Codex ended on was observed");
    let WatchChange::Observed { evidence } = &event.change else {
        unreachable!()
    };
    assert_eq!(
        serde_json::to_string(evidence).unwrap(),
        r#"{"source":"screen","key":"codex.exit_error","category":"connection_problem","kind":"retries_exhausted","rule":{"id":"codex.exit_error","version":1},"request_kind":"retry_limit","agent":"codex"}"#
    );
    thread::sleep(Duration::from_secs(3));
    stream.drain();
    let changes: Vec<&WatchChange> = stream.for_session(&id).collect();
    let exit_observed = changes
        .iter()
        .position(|change| matches!(change, WatchChange::Observed { evidence } if evidence.key == "codex.exit_error"))
        .unwrap();
    let live_cleared = changes
        .iter()
        .position(|change| matches!(change, WatchChange::Cleared { key, .. } if key == "codex.stream_retry"))
        .expect("the live screen evidence was cleared");
    assert!(
        exit_observed < live_cleared,
        "the exit error must be reported before the live error clears: {changes:#?}"
    );
    assert_eq!(
        changes
            .iter()
            .filter(|change| matches!(change, WatchChange::Observed { evidence } if evidence.key == "codex.exit_error"))
            .count(),
        1,
        "{changes:#?}"
    );
    assert!(changes
        .iter()
        .any(|change| matches!(change, WatchChange::Foreground { agent: None })));
    // One failure, one incident, still open.
    let incidents = attention.list(&ListFilter::default()).incidents;
    assert_eq!(incidents.len(), 1, "{incidents:#?}");
    assert_eq!(incidents[0].category, AttentionCategory::ConnectionProblem);
    assert_eq!(incidents[0].kind, AttentionKind::RetriesExhausted);
    assert_eq!(incidents[0].resolution, None);

    fs::write(&restart, b"").unwrap();
    stream
        .wait(Duration::from_secs(10), |event| {
            event.session == id
                && matches!(&event.change, WatchChange::Cleared { source: AttentionSource::Screen, key, reason: ClearReason::Gone } if key == "codex.exit_error")
        })
        .unwrap_or_else(|| {
            panic!(
                "starting Codex again did not clear the exit error: {:#?}",
                stream.for_session(&id).collect::<Vec<_>>()
            )
        });
    for event in &stream.seen {
        // Scan only the change: the envelope's timestamp and session id are
        // numbers and hex that can contain "503" by chance.
        let json = serde_json::to_string(&event.change).unwrap();
        for text in [
            "503",
            "Unavailable",
            "disconnected",
            "project",
            "resume",
            "Token",
        ] {
            assert!(!json.contains(text), "screen text in an event: {json}");
        }
    }
    harness.stop(&id);
    running.stop();
    runtime.stop();
}

/// W20 negatives: the same error printed by `cat` in a plain shell, and
/// Codex ending normally with an older error scrolled above a later
/// successful turn, report nothing.
#[test]
fn a_printed_or_stale_codex_error_is_not_an_exit_error() {
    let _serial = serial();
    let harness = Harness::new(false);
    let runtime = harness.runtime();
    let mut stream = Stream::of(&runtime);
    let codex = harness.codex_binary();
    let printed = harness.create(
        &[
            "/bin/bash",
            "-c",
            &format!(
                "set -m; cat '{}'; while :; do read -t 1 -r _; done",
                vt_input("wd-codex-exit-error-80x24").display()
            ),
        ],
        80,
        24,
    );
    let stale = harness.create(
        &[
            "/bin/bash",
            "-c",
            &format!(
                "set -m\n'{codex}' -c 'cat \"$1\"; sleep 3; cat \"$2\"' codex '{idle}' '{stale}'\nwhile :; do read -t 1 -r _; done\n",
                codex = codex.display(),
                idle = vt_input("wd-codex-idle").display(),
                stale = vt_input("wd-codex-exit-error-stale").display(),
            ),
        ],
        100,
        30,
    );
    stream
        .wait(Duration::from_secs(10), |event| {
            event.session == stale
                && matches!(
                    event.change,
                    WatchChange::Foreground {
                        agent: Some(Agent::Codex)
                    }
                )
        })
        .expect("Codex was identified in the shell's foreground");
    stream
        .wait(Duration::from_secs(10), |event| {
            event.session == stale
                && matches!(event.change, WatchChange::Foreground { agent: None })
        })
        .expect("Codex left the foreground");
    // The exit read and several evaluation periods after it.
    thread::sleep(Duration::from_secs(4));
    stream.drain();
    for session in [&printed, &stale] {
        assert!(
            !stream
                .for_session(session)
                .any(|change| matches!(change, WatchChange::Observed { .. })),
            "{:#?}",
            stream.for_session(session).collect::<Vec<_>>()
        );
    }
    let views = runtime.handle().sessions();
    let shell = views.iter().find(|view| view.session == printed).unwrap();
    assert_eq!(shell.agent, None);
    runtime.stop();
}

/// W20: the exit error clears when the session itself ends.
#[test]
fn an_exit_error_clears_when_the_session_exits() {
    let _serial = serial();
    let harness = Harness::new(false);
    let runtime = harness.runtime();
    let mut stream = Stream::of(&runtime);
    let codex = harness.codex_binary();
    let quit = harness.path("quit");
    let script = format!(
        "set -m\n\
         '{codex}' -c 'cat \"$1\"; sleep 2; cat \"$2\"' codex '{live}' '{exit}'\n\
         until [ -e '{quit}' ]; do read -t 1 -r _; done\n\
         exit 0\n",
        codex = codex.display(),
        live = vt_input("wd-codex-idle").display(),
        exit = vt_input("wd-codex-exit-error-100x30").display(),
        quit = quit.display(),
    );
    let id = harness.create(&["/bin/bash", "-c", &script], 100, 30);
    let (event, _) = stream
        .wait(Duration::from_secs(15), exit_error_observed(&id))
        .expect("the error Codex ended on was observed");
    let WatchChange::Observed { evidence } = &event.change else {
        unreachable!()
    };
    assert_eq!(evidence.category, AttentionCategory::RateLimited);
    assert_eq!(evidence.kind, AttentionKind::RateLimit);
    assert_eq!(evidence.request_kind.as_deref(), Some("rate_limit"));
    assert_eq!(evidence.retry_at, None);
    fs::write(&quit, b"").unwrap();
    stream
        .wait(Duration::from_secs(10), |event| {
            event.session == id
                && matches!(&event.change, WatchChange::Cleared { source: AttentionSource::Screen, key, reason: ClearReason::SessionExited } if key == "codex.exit_error")
        })
        .expect("the session's exit cleared the exit error");
    runtime.stop();
}
