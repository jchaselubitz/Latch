//! Which known agent holds a session terminal's foreground.
//!
//! The kernel reports only numbers: the terminal's foreground process group
//! (`latchd` `Stat.foreground`). Naming that group happens here, in `latch`,
//! so the kernel never reads another process's name, argv or environment.
//!
//! The answer is a hint, not an identity. The child chooses which of its own
//! groups holds the foreground and can name its executable anything, so a
//! caller pairs this with other evidence (the screen) before treating a
//! session as an agent session. Every failure is "unknown".

use std::path::{Path, PathBuf};

use latchd::protocol::Foreground;

use crate::session::manifest::AgentKind;
use crate::session::meta::harness_kind;

/// The few facts about another process this lookup needs.
pub trait ProcessTable {
    /// Process group id of `pid`.
    fn group(&self, pid: i32) -> Option<i32>;
    /// Session id of `pid`.
    fn session(&self, pid: i32) -> Option<i32>;
    /// Path of the executable `pid` runs.
    fn executable(&self, pid: i32) -> Option<PathBuf>;
}

/// The host's process table.
pub struct SystemProcesses;

impl ProcessTable for SystemProcesses {
    fn group(&self, pid: i32) -> Option<i32> {
        // SAFETY: getpgid only reads process state.
        let group = unsafe { libc::getpgid(pid) };
        (group > 0).then_some(group)
    }

    fn session(&self, pid: i32) -> Option<i32> {
        // SAFETY: getsid only reads process state.
        let session = unsafe { libc::getsid(pid) };
        (session > 0).then_some(session)
    }

    fn executable(&self, pid: i32) -> Option<PathBuf> {
        executable_path(pid)
    }
}

/// The known agent whose executable leads the foreground group of the
/// session whose child is `session_leader`, if any.
///
/// The group leader is named only when it still leads that group inside that
/// session: a group whose leader exited leaves its pid free for reuse, and a
/// reused pid belongs to another session.
pub fn foreground_agent(
    table: &impl ProcessTable,
    session_leader: i32,
    foreground: Foreground,
) -> Option<&'static str> {
    let leader = foreground.pgid;
    if leader <= 1 || session_leader <= 1 {
        return None;
    }
    if table.group(leader)? != leader || table.session(leader)? != session_leader {
        return None;
    }
    agent_kind(&table.executable(leader)?)
}

/// Maps an executable path to a known agent, with the names `harness_kind`
/// recognizes in launch argv.
///
/// Claude Code's native installer runs `…/claude/versions/<version>`, so the
/// basename there is a version number; that layout also counts as Claude.
pub fn agent_kind(executable: &Path) -> Option<&'static str> {
    let path = executable.to_str()?;
    if let Some(kind) = harness_kind(&[path.to_owned()]) {
        return Some(kind.harness());
    }
    let parent = executable.parent()?;
    let installer = parent.parent()?.file_name()?;
    (parent.file_name()? == "versions" && installer == "claude")
        .then_some(AgentKind::Claude.harness())
}

#[cfg(target_os = "macos")]
fn executable_path(pid: i32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    if pid <= 1 {
        return None;
    }
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: proc_pidpath writes at most `buffer.len()` bytes into a buffer
    // we own and returns how many it wrote.
    let written =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if written <= 0 {
        return None;
    }
    buffer.truncate(written as usize);
    let path = PathBuf::from(std::ffi::OsString::from_vec(buffer));
    path.is_absolute().then_some(path)
}

#[cfg(target_os = "linux")]
fn executable_path(pid: i32) -> Option<PathBuf> {
    if pid <= 1 {
        return None;
    }
    let link = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let path = without_deleted_marker(link);
    path.is_absolute().then_some(path)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn executable_path(_pid: i32) -> Option<PathBuf> {
    None
}

/// Linux appends ` (deleted)` to `/proc/<pid>/exe` once the file is gone,
/// which is what an agent's self-update does to the running version.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn without_deleted_marker(link: PathBuf) -> PathBuf {
    match link
        .to_str()
        .and_then(|text| text.strip_suffix(" (deleted)"))
    {
        Some(path) => PathBuf::from(path),
        None => link,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const SESSION: i32 = 500;

    #[derive(Default)]
    struct FakeTable {
        processes: HashMap<i32, (i32, i32, Option<&'static str>)>,
    }

    impl FakeTable {
        fn with(mut self, pid: i32, group: i32, session: i32, exe: Option<&'static str>) -> Self {
            self.processes.insert(pid, (group, session, exe));
            self
        }
    }

    impl ProcessTable for FakeTable {
        fn group(&self, pid: i32) -> Option<i32> {
            self.processes.get(&pid).map(|process| process.0)
        }
        fn session(&self, pid: i32) -> Option<i32> {
            self.processes.get(&pid).map(|process| process.1)
        }
        fn executable(&self, pid: i32) -> Option<PathBuf> {
            self.processes
                .get(&pid)
                .and_then(|process| process.2)
                .map(PathBuf::from)
        }
    }

    fn job(pgid: i32) -> Foreground {
        Foreground {
            pgid,
            is_leader: pgid == SESSION,
        }
    }

    #[test]
    fn a_known_agent_leading_the_foreground_job_is_named() {
        for (exe, kind) in [
            ("/opt/homebrew/Caskroom/codex/0.177.3/bin/codex", "codex"),
            ("/usr/local/bin/claude", "claude"),
            ("/home/me/.local/share/claude/versions/2.1.346", "claude"),
            ("/home/me/.local/bin/cursor-agent", "cursor"),
            ("/home/me/.local/bin/agent", "cursor"),
        ] {
            let table = FakeTable::default().with(700, 700, SESSION, Some(exe));
            assert_eq!(
                foreground_agent(&table, SESSION, job(700)),
                Some(kind),
                "{exe}"
            );
        }
    }

    #[test]
    fn the_session_leader_itself_can_be_the_agent() {
        let table = FakeTable::default().with(SESSION, SESSION, SESSION, Some("/bin/claude"));
        assert_eq!(
            foreground_agent(&table, SESSION, job(SESSION)),
            Some("claude")
        );
    }

    #[test]
    fn shells_interpreters_and_lookalikes_are_unknown() {
        for exe in [
            "/bin/zsh",
            "/usr/bin/node",
            "/usr/bin/claude-wrapper",
            "/home/me/versions/2.1.346",
            "/home/me/claude/2.1.346",
        ] {
            let table = FakeTable::default().with(700, 700, SESSION, Some(exe));
            assert_eq!(foreground_agent(&table, SESSION, job(700)), None, "{exe}");
        }
    }

    #[test]
    fn a_group_whose_leader_is_gone_or_reused_is_unknown() {
        // Leader exited: nothing at that pid.
        let gone = FakeTable::default();
        assert_eq!(foreground_agent(&gone, SESSION, job(700)), None);
        // The pid now runs in another group.
        let regrouped = FakeTable::default().with(700, 650, SESSION, Some("/bin/claude"));
        assert_eq!(foreground_agent(&regrouped, SESSION, job(700)), None);
        // The pid was reused by a process in another session.
        let elsewhere = FakeTable::default().with(700, 700, 900, Some("/bin/claude"));
        assert_eq!(foreground_agent(&elsewhere, SESSION, job(700)), None);
    }

    #[test]
    fn lookup_errors_are_unknown() {
        let unreadable = FakeTable::default().with(700, 700, SESSION, None);
        assert_eq!(foreground_agent(&unreadable, SESSION, job(700)), None);
        let table = FakeTable::default().with(1, 1, SESSION, Some("/bin/claude"));
        for pgid in [-1, 0, 1] {
            assert_eq!(foreground_agent(&table, SESSION, job(pgid)), None, "{pgid}");
        }
        let anywhere = FakeTable::default().with(700, 700, 0, Some("/bin/claude"));
        assert_eq!(foreground_agent(&anywhere, 0, job(700)), None);
    }

    #[test]
    fn a_deleted_executable_keeps_its_name() {
        assert_eq!(
            without_deleted_marker(PathBuf::from(
                "/home/me/.local/share/claude/versions/2.1.341 (deleted)"
            )),
            PathBuf::from("/home/me/.local/share/claude/versions/2.1.341")
        );
        assert_eq!(
            without_deleted_marker(PathBuf::from("/bin/codex")),
            PathBuf::from("/bin/codex")
        );
    }

    #[test]
    fn the_system_table_reads_a_real_group_leader() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let table = SystemProcesses;
        let group = table.group(pid);
        let session = table.session(pid);
        let exe = table.executable(pid);
        // SAFETY: getsid(0) reads this process's own session.
        let ours = unsafe { libc::getsid(0) };
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(group, Some(pid));
        assert_eq!(session, Some(ours));
        let exe = exe.expect("executable path");
        assert_eq!(exe.file_name().unwrap(), "sleep");
        assert_eq!(
            foreground_agent(
                &table,
                ours,
                Foreground {
                    pgid: pid,
                    is_leader: false
                }
            ),
            None
        );
        assert_eq!(table.executable(-1), None);
    }
}
