//! Who runs the watchdog (decision D1).
//!
//! The watchdog lives in the process that holds the Conversation Hub's
//! gateway lock: `latch serve` (started by Desktop's Remote Access or by
//! hand) or, when none is running, a **headless owner**. `latch create`
//! starts the headless owner when no process holds the lock. It serves the
//! Hub, the existing attention watcher and the watchdog only: no listener,
//! no remote link. It exits once no session has been running for
//! [`EMPTY_EXIT_AFTER`], and yields at once when `latch serve` starts and
//! needs the lock.
//!
//! `latch` reports every new session to the owner with one datagram on an
//! owner-only Unix socket, so watching starts at creation instead of at the
//! next scan.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;

use super::runtime::{creation_socket, Runtime, RuntimeConfig, RuntimeHandle};
use super::structured::HubSource;
use crate::conversation::ConversationHub;
use crate::session::paths::{LatchHome, SessionId, DIR_MODE, FILE_MODE, SESSION_ID_ENV};

/// The `latch` subcommand that runs the headless owner.
pub const HEADLESS_COMMAND: &str = "__watchdog-owner";
/// Config key: `off` turns the watchdog, the incident engine and the
/// headless owner off; `shadow` (the default) records incidents without
/// notifying; `on` also notifies. See [`crate::attention::WatchdogMode`].
pub const CONFIG_KEY: &str = crate::attention::config::MODE_KEY;
/// The headless owner leaves after no session has run for this long.
pub const EMPTY_EXIT_AFTER: Duration = Duration::from_secs(10);
/// A new headless owner waits this long for its first session.
pub const STARTUP_GRACE: Duration = Duration::from_secs(30);
/// Debug builds only: overrides both [`STARTUP_GRACE`] and
/// [`EMPTY_EXIT_AFTER`], in milliseconds, so tests need not wait them out.
const IDLE_OVERRIDE_ENV: &str = "LATCH_WATCHDOG_OWNER_IDLE_MS";
/// How long `latch serve` waits for a headless owner to yield the lock.
const DISPLACE_WITHIN: Duration = Duration::from_secs(5);
/// How long `latch serve` retries the lock when no headless owner holds it,
/// covering a concurrent `latch create` probing it.
const CONTEND_WITHIN: Duration = Duration::from_secs(1);
/// The headless owner's log is restarted beyond this size.
const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// `~/.latch/watchdog`: the owner socket, the headless marker and its log.
pub(crate) fn watchdog_dir(home: &LatchHome) -> PathBuf {
    home.root().join("watchdog")
}

fn marker_path(home: &LatchHome) -> PathBuf {
    watchdog_dir(home).join("headless.pid")
}

fn log_path(home: &LatchHome) -> PathBuf {
    watchdog_dir(home).join("headless.log")
}

fn lock_path(home: &LatchHome) -> PathBuf {
    // The Hub's cache root is the Latch root; see `ConversationHub`.
    home.root().join("conversation-gateway.lock")
}

/// Whether the owner turned the watchdog off (`attention.watchdog = "off"`).
pub fn enabled(home: &LatchHome) -> bool {
    crate::attention::WatchdogMode::read(home).records()
}

fn ensure_dir(home: &LatchHome) -> std::io::Result<PathBuf> {
    let dir = watchdog_dir(home);
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(DIR_MODE))?;
    Ok(dir)
}

/// Tells a running owner that `id` was just created. Best effort and
/// non-blocking: with no owner listening, nothing happens.
pub fn notify_created(home: &LatchHome, id: &SessionId) {
    let Ok(socket) = UnixDatagram::unbound() else {
        return;
    };
    let _ = socket.set_nonblocking(true);
    let _ = socket.send_to(id.as_str().as_bytes(), creation_socket(home));
}

/// Datagram prefix of a stop notice: `stop <session id>`.
pub(crate) const STOP_NOTICE_PREFIX: &str = "stop ";

/// Tells a running owner that Latch is about to stop `id`, so the exit that
/// follows counts as intentional rather than a crash. Best effort and
/// non-blocking, like [`notify_created`].
pub fn notify_stop(home: &LatchHome, id: &SessionId) {
    if !enabled(home) {
        return;
    }
    let Ok(socket) = UnixDatagram::unbound() else {
        return;
    };
    let _ = socket.set_nonblocking(true);
    let notice = format!("{STOP_NOTICE_PREFIX}{}", id.as_str());
    let _ = socket.send_to(notice.as_bytes(), creation_socket(home));
}

pub(crate) fn bind_creation_socket(home: &LatchHome) -> Option<UnixDatagram> {
    ensure_dir(home).ok()?;
    let path = creation_socket(home);
    let _ = fs::remove_file(&path);
    let socket = UnixDatagram::bind(&path).ok()?;
    fs::set_permissions(&path, fs::Permissions::from_mode(FILE_MODE)).ok()?;
    Some(socket)
}

pub(crate) fn remove_creation_socket(home: &LatchHome) {
    let _ = fs::remove_file(creation_socket(home));
}

/// Whether some process holds the gateway lock.
pub fn owner_running(home: &LatchHome) -> bool {
    let Ok(file) = OpenOptions::new().read(true).open(lock_path(home)) else {
        return false;
    };
    // SAFETY: flock on a descriptor we own.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
    if locked != 0 {
        return true;
    }
    // SAFETY: releasing the probe lock taken above.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    false
}

/// Decision D1: makes sure a gateway owner runs the watchdog, starting a
/// headless one when none holds the lock. Never fails creation: an owner
/// that cannot start leaves the session unwatched, as before.
pub fn ensure_owner(home: &LatchHome) {
    if !enabled(home) || owner_running(home) {
        return;
    }
    let Ok(latch) = std::env::current_exe() else {
        return;
    };
    let _ = spawn_headless(home, &latch);
}

fn spawn_headless(home: &LatchHome, latch: &Path) -> std::io::Result<()> {
    ensure_dir(home)?;
    let log = log_path(home);
    let truncate = fs::metadata(&log).is_ok_and(|metadata| metadata.len() > MAX_LOG_BYTES);
    let stderr = OpenOptions::new()
        .create(true)
        .append(!truncate)
        .write(true)
        .truncate(truncate)
        .mode(FILE_MODE)
        .open(&log)?;
    let mut command = Command::new(latch);
    command
        .arg(HEADLESS_COMMAND)
        .env("LATCH_HOME", home.root())
        .env_remove(SESSION_ID_ENV)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr));
    // SAFETY: setsid is async-signal-safe; it detaches the owner from the
    // caller's terminal and process group so neither a hangup nor the
    // caller's exit reaches it.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    // Not waited for: the owner outlives `latch create` by design.
    command.spawn().map(drop)
}

/// The pid of a headless owner that holds the lock, if one does.
fn headless_pid(home: &LatchHome) -> Option<i32> {
    let marker: i32 = read_small(&marker_path(home))?.trim().parse().ok()?;
    let holder: i32 = read_small(&lock_path(home))?.trim().parse().ok()?;
    (marker > 1 && marker == holder && owner_running(home)).then_some(marker)
}

fn read_small(path: &Path) -> Option<String> {
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(64)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// Builds the gateway's Hub, asking a headless owner to yield the lock
/// first when one holds it.
pub(crate) fn acquire_hub(
    home: &LatchHome,
    build: impl Fn() -> anyhow::Result<ConversationHub>,
) -> anyhow::Result<ConversationHub> {
    let started = Instant::now();
    let mut asked = false;
    loop {
        let error = match build() {
            Ok(hub) => return Ok(hub),
            Err(error) => error,
        };
        if !asked {
            if let Some(pid) = headless_pid(home) {
                // SAFETY: signalling a process this user started, identified
                // by both the owner-only marker and the lock file.
                unsafe { libc::kill(pid, libc::SIGTERM) };
                asked = true;
            }
        }
        let within = if asked {
            DISPLACE_WITHIN
        } else {
            CONTEND_WITHIN
        };
        if started.elapsed() >= within {
            return Err(error);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The watchdog as a gateway owner runs it: the observation runtime and the
/// incident engine fed by it. Stopping (or dropping) it stops the engine
/// first, so the runtime's own shutdown is never mistaken for blockers
/// clearing.
pub struct OwnerWatchdog {
    attention: Option<crate::attention::Running>,
    runtime: Option<Runtime>,
}

impl OwnerWatchdog {
    /// The runtime's handle.
    pub fn handle(&self) -> RuntimeHandle {
        self.runtime.as_ref().expect("runtime runs").handle()
    }

    /// The incident engine, unless its store could not be opened.
    pub fn attention(&self) -> Option<crate::attention::Attention> {
        self.attention
            .as_ref()
            .map(crate::attention::Running::attention)
    }

    /// Stops the engine, then the runtime.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(attention) = self.attention.take() {
            attention.stop();
        }
        if let Some(runtime) = self.runtime.take() {
            runtime.stop();
        }
    }
}

impl Drop for OwnerWatchdog {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Starts the watchdog inside a gateway owner that already holds the Hub:
/// the runtime, then the incident engine on `~/.latch/attention/` (the
/// startup pruning pass runs here). Returns `None` when the owner turned it
/// off (`attention.watchdog = "off"`): then nothing runs and nothing is
/// written.
pub(crate) fn start_in_owner(
    home: &LatchHome,
    hub: &ConversationHub,
) -> anyhow::Result<Option<OwnerWatchdog>> {
    if !enabled(home) {
        return Ok(None);
    }
    let source = Arc::new(HubSource::new(
        hub.clone(),
        tokio::runtime::Handle::current(),
    ));
    let mut config = RuntimeConfig::new(home.clone());
    config.log = true;
    let runtime = Runtime::start(config, Some(source))?;
    let attention = match crate::attention::start(home, Arc::new(runtime.handle())) {
        Ok(attention) => {
            // Explicit watches are stored with the preferences; the runtime
            // holds them in memory only.
            if let Some(running) = attention.as_ref() {
                for watch in running.attention().preferences().explicit_watches {
                    let agent = match watch.agent {
                        crate::attention::contract::AttentionWatchAgent::Claude => {
                            super::rules::Agent::ClaudeCode
                        }
                        crate::attention::contract::AttentionWatchAgent::Codex => {
                            super::rules::Agent::Codex
                        }
                    };
                    runtime
                        .handle()
                        .set_watch(&watch.session_ref, super::WatchSetting::Agent(agent));
                }
            }
            attention
        }
        Err(error) => {
            let _ = writeln!(
                std::io::stderr(),
                "latch attention: incident engine not started: {error}"
            );
            None
        }
    };
    Ok(Some(OwnerWatchdog {
        attention,
        runtime: Some(runtime),
    }))
}

/// Runs the headless owner until no session has run for
/// [`EMPTY_EXIT_AFTER`], `latch serve` asks for the lock, or a signal.
pub fn run_headless(home: LatchHome) -> anyhow::Result<()> {
    if !enabled(&home) {
        return Ok(());
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("cannot start the watchdog owner runtime")?;
    runtime.block_on(async move {
        let connector_home = home.clone();
        let Ok(hub) = ConversationHub::with_connector_factory(
            home.root().to_owned(),
            Arc::new(move |id| {
                crate::conversation::connector_for_session(connector_home.clone(), id)
            }),
        ) else {
            // Another owner holds the lock: it watches already.
            return Ok(());
        };
        ensure_dir(&home)?;
        let pid = std::process::id().to_string();
        fs::write(marker_path(&home), &pid)?;
        fs::set_permissions(marker_path(&home), fs::Permissions::from_mode(FILE_MODE))?;
        let _ = writeln!(
            std::io::stderr(),
            "latch watchdog: headless owner {pid} started"
        );
        let attention =
            crate::cli::serve::attention::AttentionWatcher::new(home.clone(), hub.clone());
        tokio::spawn(attention.run());
        let watchdog = start_in_owner(&home, &hub)?;
        let handle = watchdog.as_ref().map(OwnerWatchdog::handle);
        let (grace, empty_after) = idle_timings();
        let started = Instant::now();
        let mut empty_since: Option<Instant> = None;
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let reason = loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                _ = terminate.recv() => break "signalled",
                _ = tokio::signal::ctrl_c() => break "interrupted",
            }
            if !home.root().exists() {
                break "home removed";
            }
            let running = handle.as_ref().map_or(0, |handle| handle.running());
            if running > 0 || started.elapsed() < grace {
                empty_since = None;
                continue;
            }
            let since = *empty_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= empty_after {
                break "no sessions";
            }
        };
        let _ = writeln!(
            std::io::stderr(),
            "latch watchdog: headless owner {pid} exiting ({reason})"
        );
        if let Some(watchdog) = watchdog {
            let _ = tokio::task::spawn_blocking(move || watchdog.stop()).await;
        }
        if read_small(&marker_path(&home)).as_deref() == Some(pid.as_str()) {
            let _ = fs::remove_file(marker_path(&home));
        }
        drop(hub);
        Ok::<_, anyhow::Error>(())
    })?;
    // Dropping the runtime drops the last Hub clones and with them the lock;
    // a connector worker still blocked on a session is not waited for.
    runtime.shutdown_timeout(Duration::from_millis(200));
    Ok(())
}

fn idle_timings() -> (Duration, Duration) {
    let overridden = cfg!(debug_assertions)
        .then(|| std::env::var(IDLE_OVERRIDE_ENV).ok())
        .flatten()
        .and_then(|value| value.parse::<u64>().ok())
        .map(Duration::from_millis);
    match overridden {
        Some(idle) => (idle, idle),
        None => (STARTUP_GRACE, EMPTY_EXIT_AFTER),
    }
}
