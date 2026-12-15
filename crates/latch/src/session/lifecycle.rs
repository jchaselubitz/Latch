//! Coordinates session creation and service owners with removal of one home.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::Duration;

use super::paths::LatchHome;

pub(crate) const OWNER_LEASE: &str = "uninstall-owner.lock";
pub(crate) const REMOVAL_REQUEST: &str = "uninstall-request.lock";

pub(crate) fn lock(file: &File, kind: libc::c_int) -> io::Result<()> {
    // SAFETY: the descriptor stays open for this call.
    if unsafe { libc::flock(file.as_raw_fd(), kind | libc::LOCK_NB) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(crate) fn directory_lock(path: &Path, kind: libc::c_int) -> io::Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)?;
    lock(&dir, kind)?;
    let opened = dir.metadata()?;
    let current = std::fs::symlink_metadata(path)?;
    if (opened.dev(), opened.ino()) != (current.dev(), current.ino()) {
        return Err(io::Error::other("Latch home changed while taking its lock"));
    }
    Ok(dir)
}

/// Holds the creation gate while a session is published.
pub(crate) fn creation_guard(home: &LatchHome) -> io::Result<File> {
    // Ordinary session commands may use an existing home through an alias.
    // Uninstall itself only takes the exclusive gate on a verified real path.
    directory_lock(&home.root().canonicalize()?, libc::LOCK_SH)
}

/// Opens the gate, creating the state root only for a new installation.
pub(crate) fn creation_guard_or_init(home: &LatchHome) -> io::Result<File> {
    match creation_guard(home) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(home.root())?;
            creation_guard(home)
        }
        result => result,
    }
}

/// Lifetime lease for a service that can yield to uninstall. Acquire it while
/// holding the creation gate so uninstall cannot miss a starting service.
pub struct ServiceLease {
    home: LatchHome,
    _lease: File,
}

impl ServiceLease {
    /// Registers a service before it opens sockets, credentials or state.
    pub fn acquire(home: &LatchHome) -> anyhow::Result<Self> {
        let _gate = creation_guard_or_init(home)?;
        home.ensure()?;
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(home.root().join(OWNER_LEASE))?;
        let metadata = lease.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
        {
            anyhow::bail!("invalid Latch service lease");
        }
        lock(&lease, libc::LOCK_SH)?;
        Ok(Self {
            home: home.clone(),
            _lease: lease,
        })
    }

    /// True when this home's uninstall has reserved the creation gate.
    pub fn removal_requested(&self) -> bool {
        let request = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.home.root().join(REMOVAL_REQUEST));
        request.is_ok_and(|file| {
            lock(&file, libc::LOCK_SH).is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
        }) || !self.home.root().is_dir()
    }

    /// Waits for the uninstall request for this service's home.
    pub async fn wait_for_removal(&self) {
        while !self.removal_requested() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// A dispatch-side check before launching a replacement service.
pub(crate) fn removal_in_progress(home: &LatchHome) -> bool {
    creation_guard(home).is_err_and(|error| error.kind() != io::ErrorKind::NotFound)
}
