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
//! Two owner decisions of 2026-12-14 keep a watcher alive when its owner goes
//! away. [`hand_off`]: when `latch serve` shuts down cleanly with sessions
//! still running, it starts the headless owner as its last act, after the
//! lock it held is released, so watching continues. [`ensure_owner_for_command`]:
//! every user-run `latch` command checks, cheaply, that someone holds the
//! lock while sessions run, which covers a gateway that crashed or was
//! killed. Neither starts anything from inside an owner.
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
/// How long a starting headless owner keeps trying for the lock. It covers a
/// concurrent probe by a `latch attention` command, and the gateway that
/// started it still letting go of the lock as it exits ([`hand_off`]).
const LOCK_WAIT: Duration = Duration::from_secs(3);
/// A headless owner was started this recently: another command does not
/// start a second one while the first is still taking the lock.
const SPAWN_DEBOUNCE: Duration = Duration::from_secs(3);
/// Sessions a command probes at most when it asks whether any is running.
const PROBE_LIMIT: usize = 256;

/// Set in a process that is a gateway owner (`latch serve`, the headless
/// owner). Such a process never starts another owner.
static IS_OWNER_PROCESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Marks this process as a gateway owner: from here on it starts no owner.
pub fn mark_owner_process() {
    IS_OWNER_PROCESS.store(true, std::sync::atomic::Ordering::SeqCst);
}

fn is_owner_process() -> bool {
    IS_OWNER_PROCESS.load(std::sync::atomic::Ordering::SeqCst)
}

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

pub(crate) fn ensure_dir(home: &LatchHome) -> std::io::Result<PathBuf> {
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
///
/// For a caller that has just created a session; it does not ask whether
/// any session runs.
pub fn ensure_owner(home: &LatchHome) {
    if is_owner_process() || !enabled(home) || owner_running(home) {
        return;
    }
    // Not debounced: a session was just created, and an owner that lost the
    // lock to one already starting gives up on its own.
    let Ok(latch) = std::env::current_exe() else {
        return;
    };
    stamp_spawn(home);
    let _ = spawn_headless(home, &latch);
}

/// Owner decision, 2026-12-14: every user-run `latch` command calls this.
/// When sessions are running and nobody holds the gateway lock (a gateway
/// that crashed or was killed), it starts the headless owner.
///
/// It stays cheap. The order is the cheapest check first: the mode in
/// `config.toml`, then one `flock` probe, and only when no owner runs, a
/// look for a running session that stops at the first one. With an owner
/// running, or the watchdog off, it reads one small file and returns.
/// Never starts an owner from inside an owner.
pub fn ensure_owner_for_command(home: &LatchHome) {
    if is_owner_process() || !enabled(home) || owner_running(home) {
        return;
    }
    if !any_session_running(home) {
        return;
    }
    spawn_debounced(home);
}

/// Owner decision, 2026-12-14: called by `latch serve` as its last act when
/// it shuts down cleanly. With the watchdog on and sessions still running it
/// starts the headless owner so watching continues.
///
/// Lock ordering: the caller must have dropped every Hub clone first (the
/// gateway lock is released when the last one goes), so this does not ask
/// whether an owner runs. It does not matter if the lock is still held for a
/// moment: the new owner retries it for [`LOCK_WAIT`], and the caller exits
/// at once. A `latch serve` that starts right after finds the headless
/// owner holding the lock and takes it over as it always has
/// ([`acquire_hub`]).
pub fn hand_off(home: &LatchHome) {
    if !enabled(home) || !any_session_running(home) {
        return;
    }
    let Ok(latch) = std::env::current_exe() else {
        return;
    };
    // Commands that run while this owner is still starting must not start a
    // second one.
    stamp_spawn(home);
    let _ = spawn_headless(home, &latch);
}

/// Records that a headless owner was just started.
fn stamp_spawn(home: &LatchHome) {
    let Ok(_gate) = crate::session::lifecycle::creation_guard(home) else {
        return;
    };
    if let Ok(dir) = ensure_dir(home) {
        let stamp = dir.join("headless.spawned");
        let _ = fs::write(&stamp, b"");
        let _ = fs::set_permissions(&stamp, fs::Permissions::from_mode(FILE_MODE));
    }
}

fn spawn_debounced(home: &LatchHome) {
    let Ok(latch) = std::env::current_exe() else {
        return;
    };
    let stamp = watchdog_dir(home).join("headless.spawned");
    let recent = fs::metadata(&stamp)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age < SPAWN_DEBOUNCE);
    if recent {
        return;
    }
    stamp_spawn(home);
    let _ = spawn_headless(home, &latch);
}

/// Whether any session of `home` is running, found without starting
/// anything: a kernel record, no retained exit, and a `Stat` the daemon
/// answers as running. Stops at the first one.
pub(crate) fn any_session_running(home: &LatchHome) -> bool {
    super::runtime::any_session_running(home, PROBE_LIMIT)
}

fn spawn_headless(home: &LatchHome, latch: &Path) -> std::io::Result<()> {
    let _gate = crate::session::lifecycle::creation_guard(home)?;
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
    /// Answers `latch attention` commands on the owner's local socket.
    ipc: Option<crate::cli::attention::ipc::Listener>,
    /// The loopback MCP endpoint, when `attention.mcp_http_port` is set.
    mcp: Option<crate::cli::attention::mcp::http::Listener>,
    /// Subscriptions: delivery of the journal to webhook destinations.
    delivery: Option<crate::attention::delivery::Running>,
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

    /// The operations every attention surface shares: the engine, and the
    /// runtime its per-session settings reach. `None` when the engine did
    /// not start.
    pub fn service(&self) -> Option<crate::cli::attention::service::Service> {
        let runtime = self.runtime.as_ref().map(Runtime::handle);
        let delivery = self.delivery.as_ref().map(|running| running.handle());
        self.attention().map(|attention| {
            let service = crate::cli::attention::service::Service::new(attention, runtime);
            match delivery {
                Some(delivery) => service.with_delivery(delivery),
                None => service,
            }
        })
    }

    /// Stops the engine, then the runtime.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.mcp = None;
        self.ipc = None;
        self.delivery = None;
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
    let delivery = attention
        .as_ref()
        .map(|running| crate::attention::delivery::start(running.attention()));
    let mut watchdog = OwnerWatchdog {
        ipc: None,
        mcp: None,
        delivery,
        attention,
        runtime: Some(runtime),
    };
    if let Some(service) = watchdog.service() {
        match crate::cli::attention::ipc::serve(home, service.clone()) {
            Ok(listener) => watchdog.ipc = Some(listener),
            Err(error) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "latch attention: local socket not started: {error}"
                );
            }
        }
        match crate::cli::attention::mcp::http::start_configured(home, service) {
            Ok(listener) => watchdog.mcp = listener,
            Err(error) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "latch attention: MCP endpoint not started: {error}"
                );
            }
        }
    }
    Ok(Some(watchdog))
}

/// Runs the headless owner until no session has run for
/// [`EMPTY_EXIT_AFTER`], `latch serve` asks for the lock, or a signal.
pub fn run_headless(home: LatchHome) -> anyhow::Result<()> {
    if !enabled(&home) {
        return Ok(());
    }
    let lease = crate::session::lifecycle::ServiceLease::acquire(&home)?;
    mark_owner_process();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("cannot start the watchdog owner runtime")?;
    let service_lease = &lease;
    runtime.block_on(async move {
        // The lock may still be held for a moment by whoever started this
        // owner as it leaves (`hand_off`), or by a command probing it.
        let waited = Instant::now();
        let hub = loop {
            let connector_home = home.clone();
            match ConversationHub::with_connector_factory(
                home.root().to_owned(),
                Arc::new(move |id| {
                    crate::conversation::connector_for_session(connector_home.clone(), id)
                }),
            ) {
                Ok(hub) => break hub,
                Err(_) if waited.elapsed() < LOCK_WAIT => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                // Another owner holds the lock: it watches already.
                Err(_) => return Ok(()),
            }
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
        let watchdog = start_in_owner(&home, &hub)?;
        // W8b: in mode `on` incidents drive phone alerts here as they do in
        // `latch serve` (with the startup rescan), before the legacy
        // producer starts.
        if let Some(service) = watchdog.as_ref().and_then(OwnerWatchdog::service) {
            attention.drive_incidents(&service);
        }
        tokio::spawn(attention.run());
        // W8b: forward the spool while Latch Desktop does not. The lease
        // keeps this forwarder standing by whenever Desktop forwards.
        let forwarder = crate::cli::serve::attention::forward::spawn_headless(&home);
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
            if service_lease.removal_requested() {
                break "home removal requested";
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
        if let Some(forwarder) = forwarder {
            let _ = forwarder.send(true);
        }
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
