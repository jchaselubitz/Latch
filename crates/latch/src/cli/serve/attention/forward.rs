//! The headless attention forwarder (W8b).
//!
//! Forwards spooled attention entries to the control plane's
//! `POST /v1/attention` when Latch Desktop is not forwarding, with the
//! semantics of Desktop's `AttentionForwarder.swift`:
//!
//! - every pass reads the spool through [`super::pending_events`], which
//!   rechecks each incident entry's expiry, its device's grant and the
//!   incident's current state, and removes what no longer holds;
//! - the Mac-local device id is mapped to the paired phone's control-plane
//!   id; an entry whose device is unknown, revoked or never mirrored is
//!   acknowledged without a request;
//! - the request carries only the phone's control-plane id, the opaque event
//!   id, the sealed blob and the opaque incident id;
//! - success, and a refusal a retry cannot change, acknowledge the entry; a
//!   transient failure keeps it, and the forwarder backs off before trying
//!   again; the spool's own expiry bounds how long an entry can wait.
//!
//! Exactly one forwarder runs at a time ([`lease`]). The forwarder never
//! prompts, never writes a credential, and logs ids and status codes only.
//! The headless owner sends with the alert-only forwarding credential
//! ([`credential::ForwardingCredentialFile`]); a 401 means it was revoked,
//! and the forwarder sends nothing more until the credential changes.
//!
//! It is built for reuse: the Linux host service planned in
//! `docs/PLAN_LINUX_REMOTE_HOST.md` (`latch-remote` `host/attention.rs`) can
//! drive a [`Forwarder`] in-process with its own [`credential::CredentialSource`].

pub mod credential;
pub mod lease;

use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use self::credential::{CredentialProblem, CredentialSource, ForwardingCredential};
use self::lease::Acquire;
use super::AttentionEvent;
use crate::cli::remote_access;
use crate::session::paths::{LatchHome, DIR_MODE, FILE_MODE};

/// How often the forwarder looks at the spool, as Desktop's does.
pub const INTERVAL: Duration = Duration::from_secs(2);
/// Entries sent in one pass at most; the rest wait for the next pass.
pub const MAX_PER_PASS: usize = 32;
/// First wait after a transient failure; doubles per consecutive failure.
pub const BACKOFF_BASE: Duration = Duration::from_secs(4);
/// Longest wait between attempts.
pub const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// One request's deadline.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// After the host wakes from sleep, the forwarder waits this long before
/// its next pass so a running Desktop renews its lease first.
pub const WAKE_GRACE: Duration = Duration::from_secs(5);
/// The forwarder rewrites an unchanged status this often.
const STATUS_HEARTBEAT: u64 = 30;
/// A status older than this no longer describes a running forwarder.
const STATUS_STALE: u64 = 90;

/// What the headless forwarder is doing. Content-free; shown to the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwarderState {
    /// Holds the lease and forwards.
    Forwarding,
    /// Another forwarder (Desktop) holds the lease.
    Standby,
    /// Remote Access is off: nothing to forward to.
    RemoteAccessOff,
    /// This host has no control-plane enrollment the forwarder can use: no
    /// forwarding credential file.
    NotEnrolled,
    /// The stored credential is unreadable or not owner-only.
    CredentialInvalid,
    /// The control plane refused the credential (401): it was revoked. Not
    /// used again until the credential changes.
    CredentialRejected,
    /// The control plane was unreachable or failed; retried with backoff.
    BackingOff,
}

impl ForwarderState {
    /// Whether phone alerts reach the control plane in this state (directly
    /// or through the forwarder holding the lease).
    pub fn delivers(self) -> bool {
        matches!(self, Self::Forwarding | Self::Standby)
    }

    /// The coverage reason shown by `latch attention list`.
    pub fn reason(self) -> &'static str {
        match self {
            Self::Forwarding | Self::Standby => "phone alerts are being forwarded",
            Self::RemoteAccessOff => "Remote Access is off",
            Self::NotEnrolled => {
                "this host has no control-plane enrollment the headless owner can use"
            }
            Self::CredentialInvalid => {
                "the stored control-plane credential is unreadable or not owner-only"
            }
            Self::CredentialRejected => {
                "the control plane refused the headless owner's forwarding credential (revoked); nothing is sent until Latch Desktop replaces it"
            }
            Self::BackingOff => "the control plane is unreachable; retrying",
        }
    }
}

/// The headless forwarder's last reported state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwarderStatus {
    /// What it is doing.
    pub state: ForwarderState,
    /// Its pid.
    pub pid: u32,
    /// Unix seconds.
    pub updated_at: u64,
}

fn status_path(home: &LatchHome) -> PathBuf {
    super::spool_dir(home)
        .parent()
        .expect("spool has a parent")
        .join("attention-forwarder-status.json")
}

/// The headless forwarder's status, when one is running and reported
/// recently.
pub fn read_status(home: &LatchHome, now: u64) -> Option<ForwarderStatus> {
    let status: ForwarderStatus =
        serde_json::from_slice(&fs::read(status_path(home)).ok()?).ok()?;
    (now.saturating_sub(status.updated_at) < STATUS_STALE && lease::pid_alive(status.pid))
        .then_some(status)
}

fn write_status(home: &LatchHome, status: &ForwarderStatus) {
    // Never creates the Remote Access directory: with Remote Access never
    // set up there is nothing to report beyond what `delivery_problem` reads.
    if !home.remote_access_dir().is_dir() {
        return;
    }
    let path = status_path(home);
    let Some(parent) = path.parent() else { return };
    if fs::create_dir_all(parent).is_err()
        || fs::set_permissions(parent, fs::Permissions::from_mode(DIR_MODE)).is_err()
    {
        return;
    }
    let temporary = parent.join(".attention-forwarder-status.json.tmp");
    let written = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .open(&temporary)
        .and_then(|mut file| file.write_all(&serde_json::to_vec(status).unwrap_or_default()));
    if written.is_ok() {
        let _ = fs::rename(&temporary, &path);
    }
}

/// Why phone alerts are not reaching the control plane right now, for the
/// attention inbox, or `None` when a forwarder (Desktop or headless) is
/// delivering. Content-free.
pub fn delivery_problem(home: &LatchHome, now: u64) -> Option<&'static str> {
    if !remote_access::status(home).is_ok_and(|status| status.enabled) {
        return Some(ForwarderState::RemoteAccessOff.reason());
    }
    if let Some(record) = lease::read(home) {
        if record.holder == lease::Holder::Desktop && record.live(now) {
            return None;
        }
    }
    match read_status(home, now) {
        Some(status) if status.state.delivers() => None,
        Some(status) => Some(status.state.reason()),
        None => Some("neither Latch Desktop nor the headless owner is forwarding them"),
    }
}

/// Desktop's poll (`latch remote-access attention-events --json`, which
/// the Swift `AttentionForwarder` runs every 2 s): claims the lease for the
/// calling process (Desktop, the parent of this command) and returns the
/// entries to forward. When the claim could not be made in [`lease::CLAIM_WAIT`]
/// (a headless pass still running), it returns nothing, and Desktop forwards
/// on its next poll. Desktop needs no change for this: its existing poll is
/// the claim.
pub fn desktop_poll(home: &LatchHome) -> anyhow::Result<Vec<AttentionEvent>> {
    // SAFETY: getppid has no preconditions.
    let parent = unsafe { libc::getppid() };
    let parent = u32::try_from(parent).unwrap_or_default();
    if !lease::claim_desktop(home, parent, crate::util::unix_secs(), lease::CLAIM_WAIT) {
        return Ok(Vec::new());
    }
    super::pending_events(home)
}

/// What one pass did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    /// The state the pass ended in.
    pub state: Option<ForwarderState>,
    /// Entries the control plane accepted.
    pub forwarded: usize,
    /// Entries acknowledged without a successful send (expired, unknown
    /// device, permanent refusal).
    pub skipped: usize,
    /// Entries kept for a later pass after a transient failure.
    pub retained: usize,
}

/// How a send ended.
#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Accepted(u16),
    /// A refusal a retry cannot change.
    Refused(u16),
    /// The credential was refused.
    Unauthorized,
    /// Worth retrying: a 5xx, 429, 408 or a transport failure (`None`).
    Transient(Option<u16>),
}

fn classify(status: u16) -> Sent {
    match status {
        200..=299 => Sent::Accepted(status),
        401 => Sent::Unauthorized,
        408 | 425 | 429 | 500..=599 => Sent::Transient(Some(status)),
        400..=499 => Sent::Refused(status),
        _ => Sent::Transient(Some(status)),
    }
}

#[derive(Default)]
struct Backoff {
    failures: u32,
    until: u64,
    state: Option<ForwarderState>,
}

impl Backoff {
    fn fail(&mut self, now: u64, state: ForwarderState) {
        let wait = BACKOFF_BASE
            .as_secs()
            .saturating_mul(1u64 << self.failures.min(16))
            .min(BACKOFF_MAX.as_secs());
        self.failures = self.failures.saturating_add(1);
        self.until = now + wait;
        self.state = Some(state);
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn waiting(&self, now: u64) -> Option<ForwarderState> {
        (now < self.until).then_some(self.state).flatten()
    }
}

/// Where the forwarder's log lines go: the headless owner's log by default.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

fn stderr_log() -> Log {
    Arc::new(|line| {
        let _ = writeln!(std::io::stderr(), "latch attention: {line}");
    })
}

/// A short, non-reversible label for an event id in logs.
fn short(event_id: &str) -> &str {
    event_id.get(..8).unwrap_or(event_id)
}

/// The headless forwarder.
pub struct Forwarder {
    home: LatchHome,
    source: Arc<dyn CredentialSource>,
    client: reqwest::Client,
    loopback: reqwest::Client,
    pid: u32,
    backoff: Backoff,
    log: Log,
    reported: Option<(ForwarderState, u64)>,
    /// The credential the control plane last refused (401), in memory only.
    /// While the source still yields it, nothing is sent.
    rejected: Option<ForwardingCredential>,
}

impl Forwarder {
    /// A forwarder for `home` with credentials from `source`.
    pub fn new(home: LatchHome, source: Arc<dyn CredentialSource>) -> anyhow::Result<Self> {
        let builder = || {
            reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .connect_timeout(Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::none())
        };
        Ok(Self {
            home,
            source,
            client: builder().build()?,
            // A local control plane is never reached through a proxy.
            loopback: builder().no_proxy().build()?,
            pid: std::process::id(),
            backoff: Backoff::default(),
            log: stderr_log(),
            reported: None,
            rejected: None,
        })
    }

    /// Sends log lines to `log` instead of standard error.
    pub fn with_log(mut self, log: Log) -> Self {
        self.log = log;
        self
    }

    /// Uses `pid` as this forwarder's lease identity (tests run several
    /// forwarders in one process).
    pub fn with_pid(mut self, pid: u32) -> Self {
        self.pid = pid;
        self
    }

    /// One pass at `now` (Unix seconds), recorded in the status file.
    pub async fn pass(&mut self, now: u64) -> PassReport {
        let report = self.pass_inner(now).await;
        if let Some(state) = report.state {
            self.report(state, now);
        }
        report
    }

    fn report(&mut self, state: ForwarderState, now: u64) {
        let changed = self.reported.map(|(last, _)| last) != Some(state);
        let due = self
            .reported
            .is_none_or(|(_, at)| now.saturating_sub(at) >= STATUS_HEARTBEAT);
        if changed {
            (self.log)(&format!("forwarder {}", state_name(state)));
        }
        if changed || due {
            write_status(
                &self.home,
                &ForwarderStatus {
                    state,
                    pid: self.pid,
                    updated_at: now,
                },
            );
            self.reported = Some((state, now));
        }
    }

    async fn pass_inner(&mut self, now: u64) -> PassReport {
        let mut report = PassReport::default();
        if let Some(state) = self.backoff.waiting(now) {
            report.state = Some(state);
            return report;
        }
        let enabled = remote_access::status(&self.home).is_ok_and(|status| status.enabled);
        if !enabled {
            report.state = Some(ForwarderState::RemoteAccessOff);
            return report;
        }
        let credential = match self.source.load() {
            Ok(credential) => credential,
            Err(problem) => {
                report.state = Some(match problem {
                    CredentialProblem::NotEnrolled => ForwarderState::NotEnrolled,
                    CredentialProblem::Malformed => ForwarderState::CredentialInvalid,
                });
                return report;
            }
        };
        // A revoked credential is not retried: only a different one (the
        // file was replaced) resumes sending.
        if let Some(rejected) = &self.rejected {
            if rejected.same_as(&credential) {
                report.state = Some(ForwarderState::CredentialRejected);
                return report;
            }
            self.rejected = None;
            (self.log)("credential replaced; resuming");
        }
        let _guard = match lease::acquire_headless(&self.home, self.pid, now) {
            Acquire::Granted(guard) => guard,
            Acquire::HeldBy(_) | Acquire::Busy => {
                report.state = Some(ForwarderState::Standby);
                return report;
            }
        };
        // Everything below runs inside the lease's critical section.
        let directory: HashMap<String, String> = remote_access::list_devices(&self.home)
            .unwrap_or_default()
            .into_iter()
            .filter(|device| !device.revoked)
            .filter_map(|device| Some((device.device_id, device.control_plane_device_id?)))
            .collect();
        let events = super::pending_events(&self.home).unwrap_or_default();
        let mut failed = None;
        for (index, event) in events.iter().enumerate() {
            if index >= MAX_PER_PASS || failed.is_some() {
                report.retained += 1;
                continue;
            }
            if super::expired(event, now) {
                self.acknowledge(event);
                report.skipped += 1;
                continue;
            }
            let Some(client_id) = directory.get(&event.device_id) else {
                self.acknowledge(event);
                report.skipped += 1;
                continue;
            };
            match self.send(&credential, client_id, event).await {
                Sent::Accepted(status) => {
                    self.acknowledge(event);
                    report.forwarded += 1;
                    (self.log)(&format!(
                        "forwarded event {} ({status})",
                        short(&event.event_id)
                    ));
                }
                Sent::Refused(status) => {
                    self.acknowledge(event);
                    report.skipped += 1;
                    (self.log)(&format!(
                        "dropped event {}: refused ({status})",
                        short(&event.event_id)
                    ));
                }
                Sent::Unauthorized => {
                    report.retained += 1;
                    failed = Some(ForwarderState::CredentialRejected);
                    self.rejected = Some(credential.clone());
                    (self.log)(
                        "control plane refused the credential (401); not sending until it is replaced",
                    );
                }
                Sent::Transient(status) => {
                    report.retained += 1;
                    failed = Some(ForwarderState::BackingOff);
                    match status {
                        Some(status) => (self.log)(&format!(
                            "event {} kept: control plane answered {status}; backing off",
                            short(&event.event_id)
                        )),
                        None => (self.log)(&format!(
                            "event {} kept: control plane unreachable; backing off",
                            short(&event.event_id)
                        )),
                    }
                }
            }
        }
        match failed {
            // No backoff: the refused credential itself stops sending, and a
            // replaced one is used on the very next pass.
            Some(ForwarderState::CredentialRejected) => {
                self.backoff.reset();
                report.state = Some(ForwarderState::CredentialRejected);
            }
            Some(state) => {
                self.backoff.fail(now, state);
                report.state = Some(state);
            }
            None => {
                self.backoff.reset();
                report.state = Some(ForwarderState::Forwarding);
            }
        }
        report
    }

    fn acknowledge(&self, event: &AttentionEvent) {
        let _ = super::acknowledge(&self.home, &event.event_id);
    }

    async fn send(
        &self,
        credential: &ForwardingCredential,
        client_device_id: &str,
        event: &AttentionEvent,
    ) -> Sent {
        let mut body = serde_json::Map::new();
        body.insert("clientDeviceId".into(), client_device_id.into());
        body.insert("eventId".into(), event.event_id.clone().into());
        if let Some(sealed) = &event.sealed {
            body.insert("sealed".into(), sealed.clone().into());
        }
        if let Some(incident) = &event.incident_id {
            body.insert("incidentId".into(), incident.clone().into());
        }
        let Ok(url) = credential.base_url.join("v1/attention") else {
            return Sent::Refused(0);
        };
        let loopback = credential.base_url.scheme() == "http";
        let client = if loopback {
            &self.loopback
        } else {
            &self.client
        };
        match client
            .post(url)
            .bearer_auth(credential.token.as_str())
            .json(&body)
            .send()
            .await
        {
            Ok(response) => classify(response.status().as_u16()),
            Err(_) => Sent::Transient(None),
        }
    }

    /// Runs passes every [`INTERVAL`] until `stop` changes or is dropped.
    /// After the host wakes from sleep (the wall clock jumped while the
    /// monotonic clock did not) it waits [`WAKE_GRACE`] first; the next pass
    /// then rechecks everything, as every pass does.
    pub async fn run(mut self, mut stop: tokio::sync::watch::Receiver<bool>) {
        loop {
            self.pass(crate::util::unix_secs()).await;
            let wall = SystemTime::now();
            let monotonic = Instant::now();
            tokio::select! {
                _ = tokio::time::sleep(INTERVAL) => {}
                _ = stop.changed() => break,
            }
            let wall_elapsed = wall.elapsed().unwrap_or_default();
            if woke(wall_elapsed, monotonic.elapsed()) {
                (self.log)("host woke from sleep; rechecking before sending");
                tokio::select! {
                    _ = tokio::time::sleep(WAKE_GRACE) => {}
                    _ = stop.changed() => break,
                }
            }
        }
        let _ = fs::remove_file(status_path(&self.home));
    }
}

/// Whether the host slept between two readings: the wall clock moved much
/// further than the monotonic clock, which stops while the host sleeps.
fn woke(wall: Duration, monotonic: Duration) -> bool {
    wall > monotonic + Duration::from_secs(30)
}

fn state_name(state: ForwarderState) -> &'static str {
    match state {
        ForwarderState::Forwarding => "forwarding",
        ForwarderState::Standby => "standing by (another forwarder holds the lease)",
        ForwarderState::RemoteAccessOff => "idle: Remote Access is off",
        ForwarderState::NotEnrolled => "idle: not enrolled",
        ForwarderState::CredentialInvalid => "idle: credential invalid",
        ForwarderState::CredentialRejected => "stopped: credential rejected (revoked)",
        ForwarderState::BackingOff => "backing off",
    }
}

/// Starts the forwarder for the headless owner with this platform's
/// credential backend. Returns the stop handle: send `true` (or drop it) to
/// stop after the current pass.
pub fn spawn_headless(home: &LatchHome) -> Option<tokio::sync::watch::Sender<bool>> {
    let source: Arc<dyn CredentialSource> = Arc::from(credential::platform_source(home));
    let forwarder = match Forwarder::new(home.clone(), source) {
        Ok(forwarder) => forwarder,
        Err(_) => {
            let _ = writeln!(std::io::stderr(), "latch attention: forwarder not started");
            return None;
        }
    };
    let (stop, stopped) = tokio::sync::watch::channel(false);
    tokio::spawn(forwarder.run(stopped));
    Some(stop)
}

#[cfg(test)]
mod tests;
