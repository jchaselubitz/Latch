//! Latch's headless session kernel.
#![allow(missing_docs)]

use std::fs::{self, OpenOptions};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, bail, Context, Result};

use crate::session::manifest::{self, LaunchManifest, TerminalSize};
use crate::session::meta::{ExitRecord, SessionMeta};
use crate::session::paths::{LatchHome, SessionId, SessionPaths, FILE_MODE, SESSION_ID_ENV};
use crate::session::{timing, viewer};

mod latchd_kernel;
pub(crate) use latchd_kernel::retained_exit;
pub use latchd_kernel::{latchd_binary, latchd_version, BUNDLED_LATCHD_NAME};

/// The one session kernel, as reports name it.
pub const KERNEL_NAME: &str = latchd::paths::KERNEL_NAME;

/// Refuses a session directory that a retired kernel left behind, before any
/// verb mistakes it for a latchd session.
pub fn require_latchd_session(home: &LatchHome, id: &SessionId) -> Result<()> {
    let session_dir = home.session(id);
    if !session_dir.dir().exists() {
        return Ok(());
    }
    let record = latchd::paths::KernelRecord::read(session_dir.dir())
        .with_context(|| format!("cannot read the kernel identity for {id}"))?;
    match record.as_ref().map(|record| record.kernel.as_str()) {
        Some(KERNEL_NAME) => Ok(()),
        Some(other) => bail!("session {id} names unsupported retired kernel `{other}`"),
        None => bail!("session {id} predates the latchd-only release; use an older Latch release to close or export it"),
    }
}

pub const PROTOCOL_VERSION: u32 = 2;
pub const DEFAULT_TERMINAL: &str = "xterm-256color";
pub const BUNDLED_REMOTE_NAME: &str = "latch-remote";
const FIRST_VIEWER_GRACE: Duration = Duration::from_secs(3);
const FIRST_VIEWER_MAX_WAIT: Duration = Duration::from_secs(30);
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(50);
const STOP_GRACE_POLLS: usize = 100;
const STOP_FORCE_POLLS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Running,
    Exited,
    Lost,
}
impl SessionState {
    pub const fn as_wire(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Exited => "exited",
            Self::Lost => "lost",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub id: String,
    pub state: SessionState,
    pub size: TerminalSize,
    pub activity: SystemTime,
    pub pane_pid: i32,
    pub exit_status: Option<i32>,
    pub exited_at: Option<SystemTime>,
    pub signal: Option<i32>,
}
pub struct CreateRequest {
    pub home: LatchHome,
    pub manifest: LaunchManifest,
}
pub struct CreateResult {
    pub id: SessionId,
    pub paths: SessionPaths,
    pub meta: SessionMeta,
}
pub struct ResizeRequest<'a> {
    pub home: &'a LatchHome,
    pub id: &'a SessionId,
    pub size: TerminalSize,
    pub pin: bool,
}
pub struct StopRequest<'a> {
    pub home: &'a LatchHome,
    pub id: &'a SessionId,
    pub force: bool,
}

pub fn create(request: CreateRequest) -> Result<CreateResult> {
    let home = request.home.clone();
    let result = latchd_kernel::create(request)?;
    // Watching starts at creation, not at the owner's next scan. One
    // non-blocking datagram; nothing happens when no owner listens.
    crate::watchdog::owner::notify_created(&home, &result.id);
    Ok(result)
}

pub fn launch_from_fifo(path: &Path) -> Result<()> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("cannot read launch pipe {}", path.display()))?;
    let mut manifest = manifest::read(&mut file)?;
    drop(file);
    let _ = fs::remove_file(path);
    wait_for_first_viewer(&manifest);
    ensure_interactive_login_shell(&mut manifest.launch.argv);
    let mut command = Command::new(&manifest.launch.argv[0]);
    command
        .args(&manifest.launch.argv[1..])
        .current_dir(&manifest.launch.cwd);
    if !manifest.launch.inherit_env {
        command.env_clear();
    }
    command.env_remove("TMUX").env("TERM", DEFAULT_TERMINAL);
    for (key, value) in &manifest.launch.env {
        if key != "TMUX" && key != "TERM" && key != SESSION_ID_ENV {
            command.env(key, value);
        }
    }
    // The kernel exports this session's own id; it is applied last so a
    // manifest can never hand the program another session's identity.
    if let Some(id) = std::env::var_os(SESSION_ID_ENV) {
        command.env(SESSION_ID_ENV, id);
    }
    Err(command.exec()).context("cannot execute session command")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceRelease {
    Normal,
    Stolen,
    SlowClient,
    SessionExited,
}
impl SurfaceRelease {
    const EXIT_STOLEN: i32 = 75;
    const EXIT_SLOW_CLIENT: i32 = 76;
    const EXIT_SESSION_EXITED: i32 = 77;
    pub fn from_exit_code(code: Option<i32>) -> Option<Self> {
        match code? {
            0 => Some(Self::Normal),
            Self::EXIT_STOLEN => Some(Self::Stolen),
            Self::EXIT_SLOW_CLIENT => Some(Self::SlowClient),
            Self::EXIT_SESSION_EXITED => Some(Self::SessionExited),
            _ => None,
        }
    }
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Normal => 0,
            Self::Stolen => Self::EXIT_STOLEN,
            Self::SlowClient => Self::EXIT_SLOW_CLIENT,
            Self::SessionExited => Self::EXIT_SESSION_EXITED,
        }
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Stolen => "stolen",
            Self::SlowClient => "slow_client",
            Self::SessionExited => "session_exited",
        }
    }
}

pub fn attach_exclusive(home: &LatchHome, id: &SessionId) -> Result<SurfaceRelease> {
    require_latchd_session(home, id)?;
    latchd_kernel::attach_exclusive(home, id)
}

fn wait_for_first_viewer(manifest: &LaunchManifest) {
    if manifest.display.source.kind != "overlord" {
        return;
    }
    let Ok(home) = LatchHome::from_env() else {
        return;
    };
    let Some(id) = std::env::var(SESSION_ID_ENV)
        .ok()
        .and_then(|value| SessionId::parse(&value).ok())
    else {
        return;
    };
    let paths = home.session(&id);
    let watch = timing::Stopwatch::start();
    let outcome = latchd_kernel::await_first_viewer(&home, &id, &paths);
    timing::record(
        &paths,
        "launch.first_viewer_wait",
        watch.total(),
        Some(outcome),
    );
    viewer::clear(&paths);
}

pub fn surface_attached(home: &LatchHome, id: &SessionId) -> bool {
    latchd_kernel::surface_attached(home, id)
}
pub fn has_session(home: &LatchHome, id: &SessionId) -> bool {
    latchd_kernel::has_session(home, id)
}
pub fn list(home: &LatchHome) -> Result<Vec<SessionInfo>> {
    latchd_kernel::list(home)
}
pub fn inspect(home: &LatchHome, id: &SessionId) -> Result<Option<SessionInfo>> {
    require_latchd_session(home, id)?;
    latchd_kernel::inspect(home, id)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CapturePaneOptions {
    pub styled: bool,
    pub scrollback_lines: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneMetrics {
    pub cols: u16,
    pub rows: u16,
    pub alternate_screen: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationScreen {
    pub lines: Vec<String>,
    pub history: Vec<String>,
    pub alternate_screen: bool,
    pub title: Option<String>,
    /// The styled cells behind `lines`, one per column.
    pub cells: Vec<Vec<ConversationCell>>,
    /// Row and column of the cursor, whether or not it is shown.
    pub cursor: Option<(usize, usize)>,
}
/// One screen cell, with the styles that tell an agent's hints from typed text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversationCell {
    pub text: String,
    pub dim: bool,
    pub reverse: bool,
}
impl ConversationScreen {
    /// The visible screen in a kernel's structured snapshot; no history.
    pub(crate) fn from_kernel(screen: &serde_json::Value) -> Result<Self> {
        let lines = screen["lines"]
            .as_array()
            .ok_or_else(|| anyhow!("kernel returned an invalid structured screen"))?
            .iter()
            .filter_map(|line| line.as_str().map(str::to_owned))
            .collect();
        let cell = |cell: &serde_json::Value| ConversationCell {
            text: cell["t"].as_str().unwrap_or_default().to_owned(),
            dim: cell["a"]["dim"] == true,
            reverse: cell["a"]["reverse"] == true,
        };
        let cells = screen["cells"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| row.as_array().into_iter().flatten().map(cell).collect())
            .collect();
        let position = |axis: &str| usize::try_from(screen["cursor"][axis].as_u64()?).ok();
        Ok(Self {
            lines,
            history: Vec::new(),
            alternate_screen: screen["alternate_screen"].as_bool().unwrap_or(false),
            title: screen["title"].as_str().map(str::to_owned),
            cells,
            cursor: position("row").zip(position("col")),
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationWake {
    Timeout,
    Resynchronized,
    OutputQuiet { ms: u64 },
    ChildExited,
    AlternateScreen { active: bool },
    TitleChanged { title: Option<String> },
    SurfaceChanged,
}

pub struct ConversationControl {
    id: SessionId,
    socket: PathBuf,
    control: Option<latchd::client::Client>,
    events: Option<latchd::client::Subscription>,
}
impl std::fmt::Debug for ConversationControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConversationControl")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}
impl ConversationControl {
    pub fn open(home: &LatchHome, id: &SessionId) -> Result<Self> {
        require_latchd_session(home, id)?;
        let record = latchd::paths::KernelRecord::read(home.session(id).dir())?
            .ok_or_else(|| anyhow!("session {id} has no latchd kernel record"))?;
        Ok(Self {
            id: id.clone(),
            socket: record.socket,
            control: None,
            events: None,
        })
    }
    pub fn wait_for_activity(&mut self, event_timeout: Duration) -> Result<ConversationWake> {
        self.wait_for_activity_inner(event_timeout, None)
    }
    pub(crate) fn wait_for_activity_or_refresh(
        &mut self,
        event_timeout: Duration,
        wake: &crate::conversation::ObservationWake,
    ) -> Result<ConversationWake> {
        self.wait_for_activity_inner(event_timeout, Some(wake))
    }
    fn wait_for_activity_inner(
        &mut self,
        event_timeout: Duration,
        wake: Option<&crate::conversation::ObservationWake>,
    ) -> Result<ConversationWake> {
        if self.events.is_none() {
            self.events = Some(
                latchd::client::Client::connect_with_timeout(&self.socket, event_timeout)?
                    .subscribe()?,
            );
            return Ok(ConversationWake::Resynchronized);
        }
        let events = self.events.as_mut().expect("subscription installed");
        if let Some(wake) = wake {
            if !wake.wait(event_timeout, Some(events.as_fd()))? {
                return Ok(ConversationWake::Timeout);
            }
        }
        let event = match events.recv_timeout(event_timeout) {
            Ok(Some(event)) => event,
            Ok(None) => return Ok(ConversationWake::Timeout),
            Err(_) => {
                self.events = None;
                return Ok(ConversationWake::Resynchronized);
            }
        };
        Ok(match event {
            latchd::protocol::Event::OutputQuiet { ms } => ConversationWake::OutputQuiet { ms },
            latchd::protocol::Event::ChildExited { .. } => ConversationWake::ChildExited,
            latchd::protocol::Event::AltScreen { active } => {
                ConversationWake::AlternateScreen { active }
            }
            latchd::protocol::Event::TitleChanged { title } => {
                ConversationWake::TitleChanged { title }
            }
            latchd::protocol::Event::SurfaceAttached { .. }
            | latchd::protocol::Event::SurfaceDetached { .. } => ConversationWake::SurfaceChanged,
        })
    }
    pub fn snapshot(&mut self, timeout: Duration) -> Result<ConversationScreen> {
        let reply = self.query(
            &latchd::protocol::Request::Snapshot {
                format: latchd::protocol::SnapshotFormat::Json,
                scrollback_lines: 0,
            },
            timeout,
        )?;
        let screen = reply.screen.ok_or_else(|| {
            anyhow!(
                "kernel returned no structured screen for session {}",
                self.id
            )
        })?;
        let mut screen = ConversationScreen::from_kernel(&screen)?;
        if !screen.alternate_screen {
            screen.history = self
                .query(&latchd::protocol::Request::History { max: 200 }, timeout)?
                .lines
                .unwrap_or_default();
        }
        Ok(screen)
    }
    pub fn submit(&mut self, text: &str, timeout: Duration) -> Result<()> {
        self.action(
            &latchd::protocol::Request::Submit {
                text: text.to_owned(),
            },
            timeout,
        )
    }
    pub fn paste(&mut self, text: &str, timeout: Duration) -> Result<()> {
        self.action(
            &latchd::protocol::Request::Paste {
                text: text.to_owned(),
            },
            timeout,
        )
    }
    pub fn key(&mut self, keys: &[String], timeout: Duration) -> Result<()> {
        self.action(
            &latchd::protocol::Request::Key {
                keys: keys.to_vec(),
            },
            timeout,
        )
    }
    fn query(
        &mut self,
        request: &latchd::protocol::Request,
        timeout: Duration,
    ) -> Result<latchd::protocol::Reply> {
        let mut last = None;
        for _ in 0..2 {
            if self.control.is_none() {
                self.control = Some(latchd::client::Client::connect_with_timeout(
                    &self.socket,
                    timeout,
                )?);
            }
            let client = self.control.as_mut().expect("control installed");
            client.set_timeout(timeout)?;
            match client.call(request) {
                Ok(reply) => return Ok(reply),
                Err(error) => {
                    last = Some(error);
                    self.control = None;
                }
            }
        }
        Err(last.expect("query attempted"))
            .with_context(|| format!("persistent control query failed for session {}", self.id))
    }
    fn action(&mut self, request: &latchd::protocol::Request, timeout: Duration) -> Result<()> {
        if self.control.is_none() {
            self.control = Some(latchd::client::Client::connect_with_timeout(
                &self.socket,
                timeout,
            )?);
        }
        let client = self.control.as_mut().expect("control installed");
        client.set_timeout(timeout)?;
        let result = client.call(request);
        if result.is_err() {
            self.control = None;
        }
        result
            .map(|_| ())
            .with_context(|| format!("persistent control action failed for session {}", self.id))
    }
}

pub fn pane_metrics_with_timeout(
    home: &LatchHome,
    id: &SessionId,
    _timeout: Duration,
) -> Result<PaneMetrics> {
    require_latchd_session(home, id)?;
    latchd_kernel::pane_metrics(home, id)
}
pub fn capture_pane_with_timeout(
    home: &LatchHome,
    id: &SessionId,
    timeout: Duration,
    options: CapturePaneOptions,
) -> Result<String> {
    require_latchd_session(home, id)?;
    latchd_kernel::capture_pane(home, id, timeout, options)
}
pub fn resize(request: ResizeRequest<'_>) -> Result<()> {
    require_latchd_session(request.home, request.id)?;
    latchd_kernel::resize(request)
}

pub fn stop(request: StopRequest<'_>) -> Result<SessionState> {
    let info = inspect(request.home, request.id)?
        .ok_or_else(|| anyhow!("session {} is not running", request.id))?;
    if info.state == SessionState::Exited {
        return Ok(SessionState::Exited);
    }
    // The watchdog must not report this exit as a crash.
    crate::watchdog::owner::notify_stop(request.home, request.id);
    let signal = if request.force {
        libc::SIGKILL
    } else {
        libc::SIGTERM
    };
    signal_child(&info, signal).with_context(|| format!("cannot signal session {}", request.id))?;
    let polls = if request.force {
        STOP_FORCE_POLLS
    } else {
        STOP_GRACE_POLLS
    };
    if wait_until_exited(request.home, request.id, polls)? {
        return Ok(SessionState::Exited);
    }
    if !request.force {
        signal_child(&info, libc::SIGKILL)
            .with_context(|| format!("cannot force session {} to stop", request.id))?;
        if wait_until_exited(request.home, request.id, STOP_FORCE_POLLS)? {
            return Ok(SessionState::Exited);
        }
    }
    Ok(SessionState::Running)
}
fn wait_until_exited(home: &LatchHome, id: &SessionId, polls: usize) -> Result<bool> {
    for _ in 0..polls {
        if inspect(home, id)?.is_some_and(|current| current.state == SessionState::Exited) {
            return Ok(true);
        }
        std::thread::sleep(STOP_POLL_INTERVAL);
    }
    Ok(false)
}
pub(crate) fn attach_is_retryable(home: &LatchHome, id: &SessionId) -> bool {
    inspect(home, id)
        .ok()
        .flatten()
        .is_some_and(|info| info.state == SessionState::Running)
}
fn signal_child(info: &SessionInfo, signal: i32) -> std::io::Result<()> {
    let result = unsafe { libc::kill(-info.pane_pid, signal) };
    if result == -1 {
        let direct = unsafe { libc::kill(info.pane_pid, signal) };
        if direct == -1 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}
pub fn kill_session(home: &LatchHome, id: &SessionId) -> Result<()> {
    require_latchd_session(home, id)?;
    latchd_kernel::kill_session(home, id)
}
pub fn exit_record(info: &SessionInfo) -> Option<ExitRecord> {
    (info.state == SessionState::Exited).then(|| ExitRecord {
        code: info.signal.map(|signal| 128 + signal).or(info.exit_status),
        signal: info.signal.map(signal_name),
        exited_at: format_rfc3339(info.exited_at.unwrap_or_else(SystemTime::now)),
    })
}

const CLAUDE_IMAGE_THUMBNAILS_ENV: &str = "CLAUDE_CODE_IMAGE_THUMBNAILS";

fn materialize_environment(manifest: &mut LaunchManifest) {
    if manifest.launch.inherit_env {
        let explicit = std::mem::take(&mut manifest.launch.env);
        manifest.launch.env = inheritable_environment(std::env::vars());
        manifest.launch.env.extend(
            explicit
                .into_iter()
                .filter(|(key, _)| key != SESSION_ID_ENV),
        );
        manifest.launch.inherit_env = false;
    }
    // Claude Code draws image thumbnails with the kitty graphics protocol when
    // the terminal attached at startup answers for it. The screen model keeps
    // no images, so a reattach or a second surface would show the private-use
    // placeholder cells instead. A value the creator set wins.
    manifest
        .launch
        .env
        .entry(CLAUDE_IMAGE_THUMBNAILS_ENV.to_owned())
        .or_insert_with(|| "0".to_owned());
}

/// The creator's variables a new session may inherit.
///
/// `TMUX` and `TERM` describe the creator's terminal, not the session's.
/// `LATCH_SESSION_ID` names the session enclosing the creator when a gateway
/// or `latch create` itself runs inside a Latch session; the kernel exports
/// the new session's own id, and inheriting the enclosing one would point the
/// agent's conversation hooks at the wrong session.
fn inheritable_environment(
    vars: impl IntoIterator<Item = (String, String)>,
) -> std::collections::BTreeMap<String, String> {
    vars.into_iter()
        .filter(|(key, _)| key != "TMUX" && key != "TERM" && key != SESSION_ID_ENV)
        .collect()
}
fn make_fifo(path: &Path) -> Result<()> {
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    let path = std::ffi::CString::new(bytes).context("launch pipe path contains NUL")?;
    if unsafe { libc::mkfifo(path.as_ptr(), FILE_MODE as libc::mode_t) } == -1 {
        return Err(std::io::Error::last_os_error()).context("cannot create launch pipe");
    }
    Ok(())
}
fn open_fifo_writer(path: &Path) -> Result<fs::File> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => {
                let fd = file.as_raw_fd();
                let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                if flags == -1
                    || unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) } == -1
                {
                    return Err(std::io::Error::last_os_error())
                        .context("cannot make the launch pipe blocking");
                }
                return Ok(file);
            }
            Err(error)
                if error.raw_os_error() == Some(libc::ENXIO)
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot open launch pipe {}", path.display()))
            }
        }
    }
}
fn ensure_interactive_login_shell(argv: &mut Vec<String>) {
    let Some(program) = argv.first() else { return };
    let name = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if !matches!(name, "zsh" | "bash" | "sh" | "ksh" | "dash") {
        return;
    }
    match argv.get(1).map(String::as_str) {
        None => argv.insert(1, "-il".to_owned()),
        Some("-c") => argv[1] = "-ilc".to_owned(),
        Some(flags)
            if flags.starts_with('-')
                && !flags.starts_with("--")
                && flags.chars().skip(1).all(|c| c.is_ascii_alphabetic()) =>
        {
            let mut letters: String = flags.chars().skip(1).collect();
            if !letters.contains('i') {
                letters.insert(0, 'i');
            }
            // Command shells also need login startup files.
            if letters.contains('c') && !letters.contains('l') {
                letters.insert(0, 'l');
            }
            argv[1] = format!("-{letters}");
        }
        _ => {}
    }
}
fn signal_name(signal: i32) -> String {
    match signal {
        libc::SIGHUP => "SIGHUP".to_owned(),
        libc::SIGINT => "SIGINT".to_owned(),
        libc::SIGQUIT => "SIGQUIT".to_owned(),
        libc::SIGKILL => "SIGKILL".to_owned(),
        libc::SIGTERM => "SIGTERM".to_owned(),
        _ => format!("SIG{signal}"),
    }
}
pub fn format_rfc3339(time: SystemTime) -> String {
    crate::time::format_system_time(time)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn inherited_environment_drops_the_creators_terminal_and_session_identity() {
        let vars = vec![
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("TMUX".to_owned(), "/tmp/tmux".to_owned()),
            ("TERM".to_owned(), "screen".to_owned()),
            (SESSION_ID_ENV.to_owned(), "ses_enclosing".to_owned()),
            ("HOME".to_owned(), "/Users/person".to_owned()),
        ];
        let inherited = inheritable_environment(vars);
        assert_eq!(
            inherited.into_iter().collect::<Vec<_>>(),
            vec![
                ("HOME".to_owned(), "/Users/person".to_owned()),
                ("PATH".to_owned(), "/usr/bin".to_owned()),
            ]
        );
    }

    #[test]
    fn a_launch_turns_claude_image_thumbnails_off_unless_the_creator_chose() {
        let launch = |env: &[(&str, &str)]| {
            let env: BTreeMap<_, _> = env.iter().copied().collect();
            let mut manifest: LaunchManifest = serde_json::from_value(serde_json::json!({
                "format_version": 1,
                "launch": {
                    "argv": ["claude"],
                    "cwd": "/tmp",
                    "env": env,
                    "inherit_env": false,
                    "size": {"cols": 80, "rows": 24},
                },
            }))
            .unwrap();
            materialize_environment(&mut manifest);
            manifest.launch.env[CLAUDE_IMAGE_THUMBNAILS_ENV].clone()
        };
        assert_eq!(launch(&[]), "0");
        assert_eq!(launch(&[(CLAUDE_IMAGE_THUMBNAILS_ENV, "1")]), "1");
    }
}
