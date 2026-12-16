//! Test daemon harness shared by the kernel's integration suites.
//!
//! Each suite is its own test crate and uses a different subset of this
//! module, so unused items are expected.
#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use latchd::client::{self, Client};
use latchd::protocol::{Request, SnapshotFormat, State};

/// A real `latchd run` process, killed and reaped on drop.
pub struct Daemon {
    _dir: tempfile::TempDir,
    pub session_dir: PathBuf,
    pub socket: PathBuf,
    pub child: Child,
    timeout: Duration,
}

/// How a daemon under test is launched.
pub struct Spec<'a> {
    script: &'a str,
    id: &'a str,
    cwd: &'a str,
    cols: u16,
    rows: u16,
    prefix: &'a str,
    timeout: Duration,
    /// When set, launch through `/bin/sh -c "<prelude> exec latchd ..."`
    /// (for resource limits) instead of executing `latchd` directly.
    prelude: Option<&'a str>,
    payload: Option<&'a [u8]>,
}

impl<'a> Spec<'a> {
    pub fn id(mut self, id: &'a str) -> Self {
        self.id = id;
        self
    }

    pub fn cwd(mut self, cwd: &'a str) -> Self {
        self.cwd = cwd;
        self
    }

    pub fn size(mut self, cols: u16, rows: u16) -> Self {
        self.cols = cols;
        self.rows = rows;
        self
    }

    pub fn prefix(mut self, prefix: &'a str) -> Self {
        self.prefix = prefix;
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Launch through `/bin/sh` with this shell fragment before `exec`.
    pub fn prelude(mut self, prelude: &'a str) -> Self {
        self.prelude = Some(prelude);
        self
    }

    /// The child waits for a line on stdin, then streams this payload from a
    /// file in the harness tempdir. Replaces the script.
    pub fn payload(mut self, payload: &'a [u8]) -> Self {
        self.payload = Some(payload);
        self
    }

    pub fn launch(self) -> Daemon {
        let dir = short_tempdir(self.prefix);
        let script = match self.payload {
            Some(payload) => {
                let payload_path = dir.path().join("payload.bin");
                std::fs::write(&payload_path, payload).expect("write performance payload");
                let quoted = format!(
                    "'{}'",
                    payload_path.display().to_string().replace('\'', "'\\''")
                );
                format!("stty -echo; printf 'READY'; IFS= read -r start; cat {quoted}; sleep 30")
            }
            None => self.script.to_owned(),
        };
        let session_dir = dir.path().join("session");
        std::fs::create_dir(&session_dir).unwrap();
        // Keep the socket inside the harness tempdir. Besides automatic cleanup,
        // this exercises the same private-directory posture as production and
        // works in sandboxes that intentionally forbid binding directly in /tmp.
        let socket = dir.path().join(format!("{}.sock", suffix()));
        assert!(
            socket.as_os_str().len() < 100,
            "test socket path is too long: {}",
            socket.display()
        );
        let latchd = env!("CARGO_BIN_EXE_latchd");
        let mut command = match self.prelude {
            Some(prelude) => {
                let mut command = Command::new("/bin/sh");
                command
                    .arg("-c")
                    .arg(format!("{prelude} exec \"$0\" \"$@\""))
                    .arg(latchd);
                command
            }
            None => Command::new(latchd),
        };
        command
            .args(["run", "--id", self.id, "--socket"])
            .arg(&socket)
            .arg("--session-dir")
            .arg(&session_dir)
            .args(["--cwd", self.cwd])
            .args(["--cols", &self.cols.to_string()])
            .args(["--rows", &self.rows.to_string()])
            .args(["--quiet-ms", "200", "--", "/bin/sh", "-c", &script]);
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn latchd");
        let mut ready = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready.trim(), "ready");
        Daemon {
            _dir: dir,
            session_dir,
            socket,
            child,
            timeout: self.timeout,
        }
    }
}

impl Daemon {
    /// A launch description with the common defaults: 40x10, cwd `/`, five
    /// second waits.
    pub fn builder(script: &str) -> Spec<'_> {
        Spec {
            script,
            id: "ses_test",
            cwd: "/",
            cols: 40,
            rows: 10,
            prefix: "latchd-test-",
            timeout: Duration::from_secs(5),
            prelude: None,
            payload: None,
        }
    }

    pub fn client(&self) -> Client {
        Client::connect(&self.socket).expect("connect")
    }

    pub fn stat(&self) -> latchd::protocol::Stat {
        client::stat(&self.socket).expect("stat")
    }

    pub fn text(&self) -> String {
        self.client()
            .snapshot(SnapshotFormat::Text, 0)
            .unwrap()
            .text
            .unwrap()
    }

    /// Waits for the screen to contain `needle`; prints the screen on timeout.
    pub fn wait_text(&self, needle: &str) -> String {
        let deadline = Instant::now() + self.timeout;
        loop {
            let text = self.text();
            if text.contains(needle) {
                return text;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {needle:?}; screen:\n{text}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn wait_state(&self, state: State) {
        wait_for(self.timeout, &format!("state {state:?}"), || {
            (self.stat().state == state).then_some(())
        });
    }

    pub fn child_alive(&self) -> bool {
        let pid = self.stat().child_pid;
        // SAFETY: signal zero only asks whether the pid exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = client::call(&self.socket, &Request::Kill);
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// A short-path tempdir under `/tmp` so Unix socket paths stay within limits.
pub fn short_tempdir(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in("/tmp")
        .expect("tempdir")
}

/// A process-unique suffix for socket names.
pub fn suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    format!(
        "{:x}{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// Polls `probe` every 20 ms until it yields a value or `timeout` passes.
pub fn wait_for<T>(timeout: Duration, what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}
