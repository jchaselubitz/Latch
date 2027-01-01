//! Small helpers shared across the CLI, the gateway, and the observers.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// Seconds since the Unix epoch.
pub(crate) fn unix_secs() -> u64 {
    since_epoch().as_secs()
}

/// Milliseconds since the Unix epoch.
pub(crate) fn unix_millis() -> u64 {
    u64::try_from(since_epoch().as_millis()).unwrap_or(u64::MAX)
}

/// Nanoseconds since the Unix epoch, for names that must not collide.
pub(crate) fn unix_nanos() -> u128 {
    since_epoch().as_nanos()
}

/// Random bytes from the kernel.
pub(crate) fn random_bytes(count: usize) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0u8; count];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buffer)?;
    Ok(buffer)
}

/// `n` random bytes from the kernel, as `2 * n` lowercase hex characters.
pub(crate) fn random_hex(n: usize) -> io::Result<String> {
    Ok(crate::hex::encode(&random_bytes(n)?))
}

/// Compares two byte strings in time that depends only on their length.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0_u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The largest char boundary of `s` that is at most `index`.
pub(crate) fn floor_char_boundary(s: &str, index: usize) -> usize {
    let mut index = index.min(s.len());
    while !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// The smallest char boundary of `s` that is at least `index`, or `s.len()`.
pub(crate) fn ceil_char_boundary(s: &str, index: usize) -> usize {
    let mut index = index.min(s.len());
    while !s.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// Whether `path` is a regular file (after symlinks) with any execute bit.
pub(crate) fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// The first executable `name` in the directories of `path`, a `PATH` value.
pub(crate) fn find_on_path(name: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|directory| directory.join(name))
        .find(|candidate| is_executable_file(candidate))
}

/// The owner's login shell: `$SHELL` when it is absolute, else `/bin/zsh`.
pub(crate) fn login_shell_path() -> PathBuf {
    std::env::var_os("SHELL")
        .filter(|value| Path::new(value).is_absolute())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/bin/zsh"))
}

/// Untrusted text made safe to display: control characters dropped, then cut
/// at `max_chars` characters (not bytes).
pub(crate) fn display_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|character| !character.is_control())
        .take(max_chars)
        .collect()
}

/// Wraps a value as a single POSIX shell word.
///
/// The escape for an embedded single quote is `'"'"'` — close the quoted run,
/// emit one double-quoted apostrophe, reopen. It has to be exactly that, with
/// no backslashes: `open` quotes the session id, then quotes the whole attach
/// command again, so any error here is applied twice and reaches `latch attach`
/// as extra characters in the session id rather than as a syntax error.
pub(crate) fn shell_quote(value: impl AsRef<OsStr>) -> String {
    use std::os::unix::ffi::OsStrExt;

    let text = String::from_utf8_lossy(value.as_ref().as_bytes());
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

/// How often [`run_bounded`] looks for the child's exit.
const CHILD_POLL: Duration = Duration::from_millis(5);
/// The least time [`run_bounded`] allows for reading what an exited child wrote.
const DRAIN_GRACE: Duration = Duration::from_millis(100);

/// Runs a short-lived probe such as `program --version`, and returns its exit
/// status and the first `max_bytes` of its standard output.
///
/// Standard input and error are null. The pipe is read on its own thread and
/// drained past the cap, so a chatty child cannot block on it. `None` when the
/// child cannot be started, or has not exited within `timeout`, in which case
/// it is killed and reaped. A process the child left behind holding the pipe
/// open does not extend the wait: what was read by then is returned.
pub(crate) fn run_bounded(
    command: &mut Command,
    timeout: Duration,
    max_bytes: usize,
) -> Option<(ExitStatus, Vec<u8>)> {
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    let (done, drained) = mpsc::channel::<()>();
    // Never joined: it ends when the last holder of the pipe closes it.
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    let mut kept = sink.lock().unwrap_or_else(PoisonError::into_inner);
                    let room = max_bytes.saturating_sub(kept.len());
                    kept.extend_from_slice(&chunk[..read.min(room)]);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        drop(done);
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(CHILD_POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    // Ends early, as disconnected, once the reader reaches the end of the pipe.
    let remaining = deadline.saturating_duration_since(Instant::now());
    let _ = drained.recv_timeout(remaining.max(DRAIN_GRACE));
    let output = std::mem::take(&mut *captured.lock().unwrap_or_else(PoisonError::into_inner));
    Some((status, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/bin/sh -c script`, or `None` on a host without that shell.
    fn sh(script: &str) -> Option<Command> {
        if !is_executable_file(Path::new("/bin/sh")) {
            return None;
        }
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        Some(command)
    }

    #[test]
    fn run_bounded_returns_status_and_output() {
        let Some(mut command) = sh("printf ok; printf noise >&2; exit 3") else {
            return;
        };
        let (status, output) = run_bounded(&mut command, Duration::from_secs(10), 1024).unwrap();
        assert_eq!(status.code(), Some(3));
        assert_eq!(output, b"ok");
    }

    #[test]
    fn run_bounded_caps_output_without_blocking_the_child() {
        // Far more than a pipe holds.
        let Some(mut command) = sh("head -c 1000000 /dev/zero") else {
            return;
        };
        let (status, output) = run_bounded(&mut command, Duration::from_secs(10), 16).unwrap();
        assert!(status.success());
        assert_eq!(output, [0u8; 16]);
    }

    #[test]
    fn run_bounded_kills_and_reaps_a_child_past_its_deadline() {
        let pid_file = std::env::temp_dir().join(format!(
            "latch-run-bounded-{}-{}",
            std::process::id(),
            unix_nanos()
        ));
        let Some(mut command) = sh("echo $$ > \"$PID_FILE\"; exec sleep 30") else {
            return;
        };
        command.env("PID_FILE", &pid_file);
        let started = Instant::now();
        assert!(run_bounded(&mut command, Duration::from_secs(2), 16).is_none());
        assert!(started.elapsed() < Duration::from_secs(20));
        let pid: libc::pid_t = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let _ = std::fs::remove_file(&pid_file);
        // SAFETY: signal 0 only asks whether the process still exists.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "child was not reaped");
    }

    #[test]
    fn run_bounded_does_not_wait_for_a_process_holding_the_pipe() {
        let Some(mut command) = sh("sleep 30 & printf ok") else {
            return;
        };
        let started = Instant::now();
        let (status, output) = run_bounded(&mut command, Duration::from_secs(2), 16).unwrap();
        assert!(status.success());
        assert_eq!(output, b"ok");
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
