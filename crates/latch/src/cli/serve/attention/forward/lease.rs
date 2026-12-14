//! The single-forwarder lease: exactly one process forwards spool entries.
//!
//! Two files in the owner-only spool runtime directory:
//!
//! - `attention-forwarder.lock`, an `flock` target. It is held only for a
//!   short critical section: by the headless forwarder for the whole of one
//!   pass (read, send, acknowledge), and by Desktop's claim while it records
//!   itself. Nothing ever sends outside it except Desktop, which sends only
//!   after recording a live claim.
//! - `attention-forwarder.json`, the lease record: who holds it (`desktop`
//!   or `headless`), that process's pid, and when it was last renewed.
//!
//! Rules:
//!
//! - **Desktop wins.** Desktop claims on every poll (`latch remote-access
//!   attention-events --json`, which the Swift forwarder calls every 2 s).
//!   The claim waits for a running headless pass to finish, then records
//!   Desktop, whoever held the lease before.
//! - **The headless owner forwards only when nobody else holds a live
//!   lease.** At the start of every pass, under the lock, it reads the
//!   record; a live Desktop record means stand by.
//! - **Live** means the holder's pid exists and the record was renewed within
//!   [`LEASE_TTL`]. A holder that dies loses the lease at once; one that stops
//!   polling (Remote Access turned off, Desktop wedged) loses it after the TTL.
//!
//! Why a hand-over cannot send an entry twice: the headless forwarder sends
//! and acknowledges only inside its pass, under the lock, after checking the
//! record; Desktop's claim cannot complete while that pass runs, and the
//! headless owner cannot start a pass while Desktop's record is live. An
//! entry whose send succeeded but whose acknowledgement was lost (a crash
//! between the two) is sent again by the next holder with the same event id,
//! and the control plane answers a repeated event id with `duplicate`
//! without pushing again.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::session::paths::{LatchHome, DIR_MODE, FILE_MODE};

/// A lease not renewed for this long is free. Longer than any single
/// control-plane request either forwarder makes, so a slow send never loses
/// the lease mid-request.
pub const LEASE_TTL: Duration = Duration::from_secs(120);

/// How long Desktop's claim waits for a headless pass to finish.
pub const CLAIM_WAIT: Duration = Duration::from_secs(5);

/// Who holds the lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Holder {
    /// Latch Desktop's Swift forwarder.
    Desktop,
    /// The headless watchdog owner's Rust forwarder.
    Headless,
}

/// The lease record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaseRecord {
    /// Who holds it.
    pub holder: Holder,
    /// The holder's pid.
    pub pid: u32,
    /// Unix seconds of the last renewal.
    pub renewed_at: u64,
}

impl LeaseRecord {
    /// Whether the holder still holds it: its process exists and it renewed
    /// within [`LEASE_TTL`].
    pub fn live(&self, now: u64) -> bool {
        now.saturating_sub(self.renewed_at) < LEASE_TTL.as_secs() && pid_alive(self.pid)
    }
}

/// Result of the headless forwarder asking for one pass.
pub enum Acquire {
    /// Forward now; the pass lasts as long as the guard.
    Granted(PassGuard),
    /// Another forwarder holds a live lease.
    HeldBy(LeaseRecord),
    /// Another process is inside the critical section right now.
    Busy,
}

/// Holds the lease lock for one pass. Dropping it releases the lock.
pub struct PassGuard {
    _file: File,
}

fn dir(home: &LatchHome) -> PathBuf {
    super::super::spool_dir(home)
        .parent()
        .expect("spool has a parent")
        .to_owned()
}

fn lock_path(home: &LatchHome) -> PathBuf {
    dir(home).join("attention-forwarder.lock")
}

fn record_path(home: &LatchHome) -> PathBuf {
    dir(home).join("attention-forwarder.json")
}

fn open_lock(home: &LatchHome) -> std::io::Result<File> {
    // Never creates the Remote Access directory itself.
    if !home.remote_access_dir().is_dir() {
        return Err(std::io::ErrorKind::NotFound.into());
    }
    let dir = dir(home);
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(DIR_MODE))?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(FILE_MODE)
        .open(lock_path(home))
}

fn try_lock(file: &File) -> bool {
    // SAFETY: flock on a descriptor this function's caller owns.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// The current lease record, live or not.
pub fn read(home: &LatchHome) -> Option<LeaseRecord> {
    let bytes = fs::read(record_path(home)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write(home: &LatchHome, record: &LeaseRecord) -> std::io::Result<()> {
    let path = record_path(home);
    let temporary = dir(home).join(".attention-forwarder.json.tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .open(&temporary)?;
    file.write_all(&serde_json::to_vec(record)?)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

/// The headless forwarder's request for one pass: granted unless another
/// process holds a live lease or is inside the critical section. A grant
/// records (or renews) the headless lease for `pid`.
pub fn acquire_headless(home: &LatchHome, pid: u32, now: u64) -> Acquire {
    let Ok(file) = open_lock(home) else {
        return Acquire::Busy;
    };
    if !try_lock(&file) {
        return Acquire::Busy;
    }
    if let Some(record) = read(home) {
        if record.pid != pid && record.live(now) {
            return Acquire::HeldBy(record);
        }
    }
    let record = LeaseRecord {
        holder: Holder::Headless,
        pid,
        renewed_at: now,
    };
    if write(home, &record).is_err() {
        return Acquire::Busy;
    }
    Acquire::Granted(PassGuard { _file: file })
}

/// Desktop's claim, made on every poll. Waits up to `wait` for a running
/// headless pass to end, then records Desktop (`pid`) as the holder whoever
/// held it before. Returns whether Desktop now holds the lease; when it does
/// not (the wait ran out), Desktop must not forward on this poll.
pub fn claim_desktop(home: &LatchHome, pid: u32, now: u64, wait: Duration) -> bool {
    let Ok(file) = open_lock(home) else {
        return false;
    };
    let deadline = Instant::now() + wait;
    while !try_lock(&file) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    write(
        home,
        &LeaseRecord {
            holder: Holder::Desktop,
            pid,
            renewed_at: now,
        },
    )
    .is_ok()
}

/// Whether a process with this pid exists (and may be signalled by us).
pub fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 only checks for existence and permission.
    let result = unsafe { libc::kill(pid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}
