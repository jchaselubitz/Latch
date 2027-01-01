//! Coordinates session creation and service owners with removal of one home.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

use super::paths::LatchHome;

pub(crate) const OWNER_LEASE: &str = "uninstall-owner.lock";
pub(crate) const REMOVAL_REQUEST: &str = "uninstall-request.lock";

fn flock(file: &File, operation: libc::c_int) -> io::Result<()> {
    // SAFETY: the descriptor stays open for this call.
    if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Takes an advisory `flock` of `kind` (`LOCK_SH` or `LOCK_EX`) without
/// waiting; a lock held elsewhere fails with [`io::ErrorKind::WouldBlock`].
pub(crate) fn try_lock(file: &File, kind: libc::c_int) -> io::Result<()> {
    flock(file, kind | libc::LOCK_NB)
}

/// Takes an advisory `flock` of `kind`, waiting for other holders.
pub(crate) fn lock_blocking(file: &File, kind: libc::c_int) -> io::Result<()> {
    flock(file, kind)
}

/// Releases this descriptor's advisory lock. Closing it does the same.
pub(crate) fn unlock(file: &File) {
    let _ = flock(file, libc::LOCK_UN);
}

/// Whether another open file description holds a lock on `path`. A missing
/// or unreadable file counts as unheld; any failure to probe counts as held.
pub(crate) fn held_by_other(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    if try_lock(&file, libc::LOCK_SH).is_err() {
        return true;
    }
    unlock(&file);
    false
}

/// Opens (creating if missing) a private lock file for `flock`: read-write,
/// mode 0600, never through a symlink, and without truncating what a holder
/// may have recorded in it.
pub(crate) fn open_lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(super::paths::FILE_MODE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// An exclusive advisory `flock` that waits for other holders and is
/// released when dropped (or when the process exits).
#[derive(Debug)]
pub(crate) struct ExclusiveLock {
    file: File,
}

impl ExclusiveLock {
    /// Opens `path` with [`open_lock_file`] and waits for an exclusive lock.
    pub(crate) fn acquire(path: &Path) -> io::Result<Self> {
        Self::lock(open_lock_file(path)?)
    }

    /// Waits for an exclusive lock on an already opened lock file.
    pub(crate) fn lock(file: File) -> io::Result<Self> {
        lock_blocking(&file, libc::LOCK_EX)?;
        Ok(Self { file })
    }
}

impl Drop for ExclusiveLock {
    fn drop(&mut self) {
        unlock(&self.file);
    }
}

/// Why [`PidLock::acquire`] failed.
#[derive(Debug)]
pub(crate) enum PidLockError {
    /// The lock file could not be opened.
    Open(io::Error),
    /// Another process holds the lock.
    Held,
    /// The lock was taken but recording the pid failed.
    Write(io::Error),
}

/// An exclusive, non-blocking `flock` on a private file that records the
/// holder's pid. The kernel drops it when the process exits or crashes, so
/// it never wedges after SIGKILL the way a create-new sentinel would.
#[derive(Debug)]
pub(crate) struct PidLock {
    file: File,
}

impl PidLock {
    /// Opens `path` (mode 0600, never through a symlink, without
    /// truncating), locks it exclusively and writes this process's pid.
    pub(crate) fn acquire(path: &Path) -> Result<Self, PidLockError> {
        let file = open_lock_file(path).map_err(PidLockError::Open)?;
        try_lock(&file, libc::LOCK_EX).map_err(|_| PidLockError::Held)?;
        let lock = Self { file };
        let file = &lock.file;
        file.set_permissions(std::fs::Permissions::from_mode(super::paths::FILE_MODE))
            .and_then(|()| file.set_len(0))
            .and_then(|()| writeln!(&*file, "{}", std::process::id()))
            .and_then(|()| file.sync_data())
            .map_err(PidLockError::Write)?;
        Ok(lock)
    }
}

impl Drop for PidLock {
    fn drop(&mut self) {
        unlock(&self.file);
    }
}

pub(crate) fn directory_lock(path: &Path, kind: libc::c_int) -> io::Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)?;
    try_lock(&dir, kind)?;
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
            crate::fsio::ensure_private_dir(home.root())?;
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
        try_lock(&lease, libc::LOCK_SH)?;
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
            try_lock(&file, libc::LOCK_SH)
                .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_lock_is_exclusive_private_and_records_the_pid() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("owner.lock");
        std::fs::write(&path, b"stale contents that are longer than a pid\n").unwrap();
        let first = PidLock::acquire(&path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{}\n", std::process::id())
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().mode() & 0o777,
            super::super::paths::FILE_MODE
        );
        assert!(matches!(PidLock::acquire(&path), Err(PidLockError::Held)));
        assert!(held_by_other(&path));
        drop(first);
        assert!(!held_by_other(&path));
        let _again = PidLock::acquire(&path).unwrap();
    }

    #[test]
    fn exclusive_lock_is_private_keeps_contents_and_releases_on_drop() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("create.lock");
        std::fs::write(&path, b"kept").unwrap();
        let lock = ExclusiveLock::acquire(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"kept");
        assert!(held_by_other(&path));
        drop(lock);
        assert!(!held_by_other(&path));
        let fresh = temp.path().join("fresh.lock");
        let _lock = ExclusiveLock::acquire(&fresh).unwrap();
        assert_eq!(
            std::fs::metadata(&fresh).unwrap().mode() & 0o777,
            super::super::paths::FILE_MODE
        );
        let link = temp.path().join("link.lock");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(ExclusiveLock::acquire(&link).is_err());
        assert!(open_lock_file(&link).is_err());
    }

    #[test]
    fn pid_lock_refuses_a_symlink() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        std::fs::write(&target, b"keep").unwrap();
        let path = temp.path().join("owner.lock");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(matches!(
            PidLock::acquire(&path),
            Err(PidLockError::Open(_))
        ));
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    }

    #[test]
    fn try_lock_reports_would_block_and_blocking_lock_waits() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("a.lock");
        let first = File::create(&path).unwrap();
        let second = File::open(&path).unwrap();
        try_lock(&first, libc::LOCK_EX).unwrap();
        let error = try_lock(&second, libc::LOCK_SH).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(!held_by_other(&temp.path().join("missing.lock")));
        let waiter = std::thread::spawn(move || lock_blocking(&second, libc::LOCK_EX));
        std::thread::sleep(Duration::from_millis(50));
        unlock(&first);
        waiter.join().unwrap().unwrap();
    }
}
