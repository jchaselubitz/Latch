use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const TOKEN: &str = "fake_test_device_token_never_print";
const HOST: &str = "dev_test_host";
const PHONE: &str = "dev_test_phone";

struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    sockets: PathBuf,
    original: PathBuf,
    bin: PathBuf,
    sessions: Vec<(PathBuf, String)>,
    owners: Vec<Child>,
}

impl Fixture {
    fn new() -> Self {
        // SUN_PATH has a 104-byte ceiling on Darwin.
        let temp = tempfile::Builder::new()
            .prefix("latch-un-")
            .tempdir_in("/tmp")
            .unwrap();
        let base = temp.path().canonicalize().unwrap();
        let home = base.join("user");
        let state = home.join(".latch");
        let sockets = base.join("sock");
        let bin = home.join(".local/bin");
        let original = PathBuf::from(env!("CARGO_BIN_EXE_latch"));
        private_dir(&state.join("sessions"));
        private_dir(&bin);
        private_dir(&home.join("repo/.latch-attachments"));
        private_dir(&home.join(".codex"));
        private_file(&home.join("repo/.latch-attachments/file.txt"), b"workspace");
        private_file(&home.join(".codex/history.jsonl"), b"agent data");
        private_file(
            &state.join("config.toml"),
            b"attention.watchdog = \"off\"\n",
        );
        Self {
            _temp: temp,
            home,
            state,
            sockets,
            original,
            bin,
            sessions: Vec::new(),
            owners: Vec::new(),
        }
    }

    fn install(&self) {
        let receipt = ["latch", "latch-remote", "latchd"].map(|name| {
            let from = self.original.with_file_name(name);
            let path = self.bin.join(name);
            fs::copy(&from, &path)
                .unwrap_or_else(|error| panic!("Build {} first: {error}", from.display()));
            (
                name,
                latch::cli::update::sha256::hex_of_file(&path).unwrap(),
            )
        });
        private_file(
            &self.bin.join(".latch-install-receipt.json"),
            &serde_json::to_vec(&json!({
                "formatVersion": 1, "directory": self.bin, "entry": "latch",
                "sha256": BTreeMap::from(receipt)
            }))
            .unwrap(),
        );
    }

    fn state_file(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = self.state.join(relative);
        private_dir(path.parent().unwrap());
        private_file(&path, bytes);
        path
    }

    fn host(&self, origin: &str) -> PathBuf {
        self.state_file("remote-access/host-credentials.json", &serde_json::to_vec(&json!({
            "address": origin, "deviceID": HOST, "deviceToken": TOKEN, "accountToken": "fake_account_secret"
        })).unwrap())
    }

    fn command(&self, executable: &Path) -> Command {
        let mut command = Command::new(executable);
        command
            .env("HOME", &self.home)
            .env("LATCH_HOME", &self.state)
            .env("LATCHD_SOCKET_DIR", &self.sockets)
            .env("SHELL", "/bin/sh")
            .env_remove("LATCH_LATCHD_BIN")
            .env_remove("LATCH_SESSION_ID")
            .env_remove("TMUX");
        command
    }

    fn create(&mut self, root: &Path, shell: &str) -> String {
        let launch = json!({
            "format_version": 1,
            "launch": {"argv": ["/bin/sh", "-c", shell], "cwd": self.home.join("repo"),
                "env": {}, "inherit_env": true, "size": {"cols": 80, "rows": 24}},
            "display": {"name": "uninstall test", "source": {"kind": "test"}}
        });
        let mut child = self
            .command(&self.bin.join("latch"))
            .env("LATCH_HOME", root)
            .args(["create", "--manifest-file", "-", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(child.stdin.take().unwrap(), &launch).unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let id = serde_json::from_slice::<Value>(&result.stdout).unwrap()["session"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        self.sessions.push((root.to_owned(), id.clone()));
        id
    }

    fn uninstall(&self, flags: &[&str], code: i32) -> Value {
        self.uninstall_from(&self.bin.join("latch"), flags, code)
    }

    fn uninstall_from(&self, executable: &Path, flags: &[&str], code: i32) -> Value {
        let output = self
            .command(executable)
            .args(["uninstall", "--json"])
            .args(flags)
            .output()
            .unwrap();
        result(output, code)
    }

    fn start_gateway(&mut self) {
        self.state_file("remote-access/settings.json", br#"{"enabled":true}"#);
        let path = self
            .state
            .join("remote-access/runtime/remote-link-gateway-ready.json");
        private_dir(path.parent().unwrap());
        let mut child = self
            .command(&self.bin.join("latch-remote"))
            .args(["--gateway-serve", "--latch-bin"])
            .arg(self.bin.join("latch"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !path.exists() && Instant::now() < deadline {
            if child.try_wait().unwrap().is_some() {
                let output = child.wait_with_output().unwrap();
                panic!(
                    "gateway stopped before readiness: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.owners.push(child);
        assert!(path.exists(), "gateway never became ready");
    }

    fn protected(&self) {
        assert_eq!(
            fs::read(self.home.join("repo/.latch-attachments/file.txt")).unwrap(),
            b"workspace"
        );
        assert_eq!(
            fs::read(self.home.join(".codex/history.jsonl")).unwrap(),
            b"agent data"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for owner in &mut self.owners {
            if owner.try_wait().ok().flatten().is_none() {
                let _ = owner.kill();
                let _ = owner.wait();
            }
        }
        for (root, id) in &self.sessions {
            let socket = latchd::paths::socket_path_at(&self.sockets, root, id).unwrap();
            let _ = latchd::client::call_with_timeout(
                &socket,
                &latchd::protocol::Request::Kill,
                Duration::from_secs(1),
            );
        }
    }
}

fn private_dir(path: &Path) {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
}

fn private_file(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn result(output: Output, code: i32) -> Value {
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{stdout}\n{stderr}");
    assert!(
        !stdout.contains(TOKEN)
            && !stderr.contains(TOKEN)
            && !stdout.contains("fake_account_secret")
    );
    let report: Value = serde_json::from_str(&stdout).expect("one structured result");
    assert_eq!(report["version"], 1);
    assert_eq!(report["operation"], "uninstall");
    report
}

fn has_step(report: &Value, id: &str, status: &str) -> bool {
    report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|step| step["id"] == id && step["status"] == status)
}

fn snapshot(path: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
    let mut result = BTreeMap::new();
    for entry in fs::read_dir(path).unwrap() {
        let entry = entry.unwrap();
        let meta = fs::symlink_metadata(entry.path()).unwrap();
        let contents = if meta.is_file() {
            fs::read(entry.path()).unwrap()
        } else {
            Vec::new()
        };
        result.insert(entry.path(), (meta.permissions().mode(), contents));
        if meta.is_dir() {
            result.extend(snapshot(&entry.path()));
        }
    }
    result
}

fn listen() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").unwrap()
}

fn serve(fixture: &Fixture, responses: Vec<(String, Value)>) -> std::thread::JoinHandle<()> {
    let listener = listen();
    fixture.host(&format!("http://{}", listener.local_addr().unwrap()));
    listener.set_nonblocking(true).unwrap();
    let credential = fixture.state.join("remote-access/host-credentials.json");
    std::thread::spawn(move || {
        for (expected, body) in responses {
            // Installer and payload hashing tests run concurrently. Give the
            // client time to finish its local inventory before the first call.
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("missing {expected}: {error}"),
                }
            };
            // Darwin can carry nonblocking mode from the listener to the
            // accepted socket. Request bytes need not arrive with accept().
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = BufReader::new(&socket);
            let mut line = String::new();
            request.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), format!("{expected} HTTP/1.1"));
            let mut authenticated = false;
            loop {
                line.clear();
                assert_ne!(request.read_line(&mut line).unwrap(), 0);
                if line.trim().is_empty() {
                    break;
                }
                authenticated |= line.trim() == format!("authorization: Bearer {TOKEN}");
            }
            assert!(authenticated);
            assert!(
                credential.exists(),
                "credentials were removed before revocation"
            );
            let body = body.to_string();
            write!(socket, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    })
}

#[test]
fn full_uninstall_stops_exact_owners_and_revokes_host_only() {
    let mut fixture = Fixture::new();
    fixture.install();
    fixture.start_gateway();
    let id = fixture.create(&fixture.state.clone(), "exec /bin/sleep 120");
    fixture.state_file("attention/events.jsonl", b"attention history");
    fixture.state_file(
        "remote-access/attention-forwarder.credential",
        b"fake alert credential",
    );
    fixture.state_file(
        "attention/delivery/dst_case.webhook.json",
        b"fake webhook secret",
    );
    private_file(&fixture.bin.join("unrelated-tool"), b"untouched sibling");

    let server = serve(
        &fixture,
        vec![
            (
                "GET /v1/devices".into(),
                json!({"devices":[{"deviceId": HOST, "role":"host","self":true,"revoked":false}]}),
            ),
            (
                "GET /v1/pairings".into(),
                json!({"pairings":[
            {"hostDeviceId":HOST,"clientDeviceId":PHONE,"revokedAt":null},
            {"hostDeviceId":"dev_other_host","clientDeviceId":PHONE,"revokedAt":null}]}),
            ),
            (
                format!("DELETE /v1/pairings/{PHONE}"),
                json!({"hostDeviceId":HOST,"clientDeviceId":PHONE,"revoked":true}),
            ),
            (
                format!("POST /v1/devices/{HOST}/revoke"),
                json!({"deviceId":HOST,"role":"host","revoked":true}),
            ),
        ],
    );
    let report = fixture.uninstall(&["--stop-sessions"], 0);
    server.join().unwrap();
    assert_eq!(report["localStatus"], "complete");
    assert_eq!(report["remoteStatus"], "complete");
    assert!(has_step(&report, &format!("pairing.{PHONE}"), "removed"));
    assert!(has_step(&report, &format!("session.{id}"), "removed"));
    assert!(!fixture.state.exists());
    assert!(fixture.sockets.is_dir() && fs::read_dir(&fixture.sockets).unwrap().next().is_none());
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(status) = fixture.owners[0].try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "gateway helper did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
    for name in [
        "latch",
        "latchd",
        "latch-remote",
        ".latch-install-receipt.json",
    ] {
        assert!(!fixture.bin.join(name).exists());
    }
    assert!(fixture.bin.join("unrelated-tool").exists());
    assert_eq!(
        fixture.uninstall_from(&fixture.original, &[], 0)["remoteStatus"],
        "complete"
    );
    fixture.protected();
}

#[test]
fn dry_run_and_running_session_refusal_leave_state_and_process_intact() {
    let mut fixture = Fixture::new();
    fixture.install();
    let id = fixture.create(&fixture.state.clone(), "exec /bin/sleep 120");
    let listener = listen();
    listener.set_nonblocking(true).unwrap();
    fixture.host(&format!("http://{}", listener.local_addr().unwrap()));
    let before = snapshot(&fixture.state);
    let dry = fixture.uninstall(&["--dry-run", "--stop-sessions", "--keep-data"], 0);
    assert_eq!(dry["dryRun"], true);
    assert_eq!(dry["keepData"], true);
    assert_eq!(dry["remoteStatus"], "unverified");
    let refused = fixture.uninstall(&[], 2);
    assert_eq!(refused["status"], "refused");
    assert!(has_step(&refused, "sessions.running", "failed"));
    assert_eq!(snapshot(&fixture.state), before);
    assert!(!fixture.home.join(".latch-uninstall").exists());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let socket = latchd::paths::socket_path_at(&fixture.sockets, &fixture.state, &id).unwrap();
    assert_eq!(
        latchd::client::stat(&socket).unwrap().state,
        latchd::protocol::State::Running
    );
}

#[test]
fn offline_uninstall_keeps_nonsecret_data_and_a_durable_operator_retry() {
    let fixture = Fixture::new();
    fixture.install();
    let connection = listen();
    let origin = format!("http://{}", connection.local_addr().unwrap());
    drop(connection);
    let host = fixture.host(&origin);
    let history = fixture.state_file("attention/events.jsonl", b"history");
    let webhook = fixture.state_file("attention/delivery/dst_test.webhook.json", b"fake_secret");
    let mcp = fixture.state_file("attention/mcp/dst_test.sha256", b"fake_prefix");
    let serve = fixture.state_file("serve.token", b"fake_secret");
    let report = fixture.uninstall(&["--keep-data"], 1);
    assert_eq!(report["localStatus"], "complete");
    assert_eq!(report["remoteStatus"], "partial");
    assert_eq!(report["host"]["deviceId"], HOST);
    assert_eq!(report["host"]["controlPlaneOrigin"], origin);
    assert!(history.exists() && fixture.state.join("config.toml").exists());
    for path in [host, webhook, mcp, serve, fixture.bin.join("latch")] {
        assert!(!path.exists());
    }
    let saved = report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["id"] == "recovery.result")
        .unwrap();
    let saved = fs::read_to_string(saved["path"].as_str().unwrap()).unwrap();
    assert!(!saved.contains(TOKEN) && saved.contains("recover-host.mjs"));
    assert_eq!(
        fixture.uninstall_from(&fixture.original, &[], 1)["remoteStatus"],
        "partial"
    );
    assert!(!fixture.state.exists());
    fixture.protected();
}

#[test]
fn preserves_other_home_sockets_and_refuses_symlink_root() {
    let mut fixture = Fixture::new();
    fixture.install();
    let other = fixture.home.join("other");
    private_dir(&other);
    private_file(
        &other.join("config.toml"),
        b"attention.watchdog = \"off\"\n",
    );
    let other_id = fixture.create(&other, "exec /bin/sleep 120");
    let socket = latchd::paths::socket_path_at(&fixture.sockets, &other, &other_id).unwrap();
    let chosen = fixture.home.join("alias");
    symlink(&other, &chosen).unwrap();
    fixture.state = chosen;
    assert_eq!(
        fixture.uninstall(&["--stop-sessions"], 2)["status"],
        "refused"
    );

    fixture.state = fixture.home.join(".latch");
    let uncertain = fixture.state_file("foreign.json", b"unknown state");
    fixture.uninstall(&[], 0);
    assert!(uncertain.exists());
    assert!(other.join("sessions").exists());
    assert_eq!(
        latchd::client::stat(&socket).unwrap().state,
        latchd::protocol::State::Running
    );
}

#[test]
fn replaced_entry_failure_retries_without_touching_its_symlink_target() {
    let fixture = Fixture::new();
    fixture.install();
    let destination = fixture.home.join(".codex/history.jsonl");
    let key = fixture.state.join("serve.token");
    symlink(&destination, &key).unwrap();
    let report = fixture.uninstall(&[], 1);
    assert!(has_step(&report, "state.ownership", "failed"));
    assert!(has_step(&report, "payload.cli", "retained"));
    assert!(key.is_symlink() && fixture.bin.join("latch").exists());
    assert!(!fixture.bin.join("latchd").exists());
    fixture.protected();
    fs::remove_file(key).unwrap();
    fixture.uninstall(&[], 0);
    assert!(!fixture.state.exists() && !fixture.bin.join("latch").exists());
}

#[test]
fn unmatched_payload_member_is_not_removed_and_receipt_supports_retry() {
    let fixture = Fixture::new();
    fixture.install();
    let daemon = fixture.bin.join("latchd");
    let original = fs::read(&daemon).unwrap();
    fs::write(&daemon, b"a replacement that the installer did not install").unwrap();
    let report = fixture.uninstall(&[], 1);
    assert!(has_step(&report, "payload.changed", "failed"));
    assert!(fixture.bin.join("latch").exists());
    assert_eq!(
        fs::read(&daemon).unwrap(),
        b"a replacement that the installer did not install"
    );
    fs::write(&daemon, original).unwrap();
    fixture.uninstall(&[], 0);
    assert!(!fixture.bin.join("latch").exists() && !daemon.exists());
}

#[test]
fn headless_watchdog_yields_to_uninstall() {
    let mut fixture = Fixture::new();
    fixture.install();
    fixture.state_file("config.toml", b"attention.watchdog = \"on\"\n");
    fixture.create(&fixture.state.clone(), "exec /bin/sleep 120");
    let marker = fixture.state.join("watchdog/headless.pid");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !marker.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(marker.is_file(), "headless owner never claimed the home");
    let report = fixture.uninstall(&["--stop-sessions"], 0);
    assert!(has_step(&report, "owners.quiesce", "removed"));
    assert!(!fixture.state.exists());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn release_installer_receipt_is_understood_by_uninstall() {
    let fixture = Fixture::new();
    let release = fixture.home.join("fake-release");
    let payload = release.join("payload");
    let tools = release.join("tools");
    private_dir(&payload);
    private_dir(&tools);
    let version = env!("CARGO_PKG_VERSION");
    for name in ["latch", "latch-remote", "latchd"] {
        fs::copy(fixture.original.with_file_name(name), payload.join(name)).unwrap();
    }
    let archive_name = format!("latch-{version}-aarch64-apple-darwin.zip");
    let archive = release.join(&archive_name);
    fs::write(
        payload.join("latch-payload.json"),
        serde_json::to_vec(&json!({
            "formatVersion": 1, "version": version, "target": "aarch64-apple-darwin",
            "binaries": ["latch", "latch-remote", "latchd"]
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(Command::new("/usr/bin/ditto")
        .args(["-c", "-k"])
        .arg(&payload)
        .arg(&archive)
        .status()
        .unwrap()
        .success());
    let digest = latch::cli::update::sha256::hex_of_file(&archive).unwrap();
    fs::write(
        release.join("checksums.txt"),
        format!("{digest}  {archive_name}\n"),
    )
    .unwrap();
    fs::write(
        release.join("latest"),
        format!("{{\n  \"tag_name\": \"v{version}\"\n}}\n"),
    )
    .unwrap();
    let curl = r#"#!/bin/bash
set -eu
case "$2" in
    https://api.github.com/*) cat "$FAKE_RELEASE/latest" ;;
    https://github.com/*) cp "$FAKE_RELEASE/${2##*/}" "$4" ;;
    *) exit 99 ;;
esac
"#;
    for (name, script) in [
        ("curl", curl),
        ("codesign", "#!/bin/sh\nexit 0\n"),
        ("spctl", "#!/bin/sh\nexit 0\n"),
    ] {
        let path = tools.join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let installer = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install-cli.sh");
    let output = fixture
        .command(Path::new("/bin/bash"))
        .arg(installer)
        .env("FAKE_RELEASE", &release)
        .env("TMPDIR", &release)
        .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(fixture.bin.join(".latch-install-receipt.json").is_file());
    fixture.uninstall(&[], 0);
    assert!(!fixture.bin.join("latch").exists());
    fixture.protected();
}

#[test]
fn a_session_that_ignores_term_keeps_its_daemon_and_can_be_retried() {
    let mut fixture = Fixture::new();
    fixture.install();
    let marker = fixture.home.join("sigterm-handler-ready");
    let id = fixture.create(
        &fixture.state.clone(),
        &format!(
            "trap '' TERM; touch {}; exec /bin/sleep 120",
            marker.display()
        ),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    while !marker.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(marker.is_file());
    let offline = listen();
    let origin = format!("http://{}", offline.local_addr().unwrap());
    drop(offline);
    let credential = fixture.host(&origin);
    let failed = fixture.uninstall(&["--stop-sessions"], 1);
    assert!(has_step(&failed, &format!("session.{id}"), "failed"));
    assert!(credential.exists() && fixture.bin.join("latch").exists());
    let socket = latchd::paths::socket_path_at(&fixture.sockets, &fixture.state, &id).unwrap();
    let mut client = latchd::client::Client::connect(&socket).unwrap();
    assert_eq!(
        client.stat().unwrap().state,
        latchd::protocol::State::Running
    );
    client
        .call(&latchd::protocol::Request::Signal {
            signal: libc::SIGKILL,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while client.stat().unwrap().state == latchd::protocol::State::Running
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    let report = fixture.uninstall(&[], 1);
    assert_eq!(report["localStatus"], "complete");
    assert_eq!(report["remoteStatus"], "partial");
    assert!(!credential.exists() && !fixture.bin.join("latch").exists());
}

#[test]
fn a_missing_bearer_preserves_the_known_host_for_operator_recovery() {
    let fixture = Fixture::new();
    fixture.install();
    let service = listen();
    service.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", service.local_addr().unwrap());
    fixture.state_file(
        "remote-access/host-credentials.json",
        &serde_json::to_vec(&json!({"address":origin,"deviceID":HOST})).unwrap(),
    );
    let report = fixture.uninstall(&[], 1);
    assert_eq!(report["localStatus"], "complete");
    assert_eq!(report["remoteStatus"], "partial");
    assert_eq!(report["host"]["deviceId"], HOST);
    assert_eq!(report["host"]["controlPlaneOrigin"], origin);
    assert!(has_step(&report, "host.credentials", "failed"));
    assert_eq!(
        service.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!fixture.state.exists() && !fixture.bin.join("latch").exists());
}
