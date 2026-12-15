use std::ffi::CString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path};

use anyhow::{bail, Context, Result};

pub(super) fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

pub(super) fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn owned(meta: &Metadata, private: bool) -> bool {
    meta.uid() == uid()
        && !meta.file_type().is_symlink()
        && if private {
            meta.mode() & 0o077 == 0
        } else {
            meta.mode() & 0o022 == 0
        }
        && (!meta.is_file() || meta.nlink() == 1)
}

pub(super) fn same(left: &Metadata, right: &Metadata) -> bool {
    (left.dev(), left.ino(), left.uid(), left.mode())
        == (right.dev(), right.ino(), right.uid(), right.mode())
        && (!left.is_file()
            || (left.nlink(), left.ctime(), left.ctime_nsec(), left.size())
                == (
                    right.nlink(),
                    right.ctime(),
                    right.ctime_nsec(),
                    right.size(),
                ))
}

/// Open every component without following links. The caller operates through
/// the returned descriptor even if an ancestor is renamed later.
pub(super) fn directory(path: &Path) -> Result<File> {
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        bail!("an absolute directory is required");
    }
    let mut dir = File::open("/")?;
    for component in components {
        let Component::Normal(name) = component else {
            bail!("unexpected directory component");
        };
        let name = CString::new(name.as_encoded_bytes())?;
        // SAFETY: the parent descriptor and NUL-terminated name are valid.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error())
                .context("cannot open a directory without following links");
        }
        // SAFETY: openat returned a new descriptor.
        dir = unsafe { File::from_raw_fd(fd) };
    }
    Ok(dir)
}

pub(super) fn read(path: &Path, expected: &Metadata, max: u64) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !expected.is_file() || !same(expected, &file.metadata()?) {
        bail!("file identity changed");
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        bail!("file exceeds the inventory size limit");
    }
    Ok(bytes)
}

pub(super) fn remove(path: &Path, expected: &Metadata, parent: &Metadata) -> Result<()> {
    let dir = directory(path.parent().context("missing parent")?)?;
    if !same(parent, &dir.metadata()?) {
        bail!("parent directory changed since inventory");
    }
    let name = CString::new(
        path.file_name()
            .context("missing filename")?
            .as_encoded_bytes(),
    )?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let fd = dir.as_raw_fd();
    // SAFETY: the output buffer, descriptor, and name are valid.
    if unsafe {
        libc::fstatat(
            fd,
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(());
        }
        return Err(error.into());
    }
    // SAFETY: a successful fstatat initialized the result.
    let stat = unsafe { stat.assume_init() };
    // libc::stat field widths differ between macOS and Linux, so these casts are
    // redundant on one and required on the other.
    #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
    if stat.st_dev as u64 != expected.dev()
        || stat.st_ino as u64 != expected.ino()
        || u32::from(stat.st_mode) != expected.mode()
        || stat.st_uid != expected.uid()
        || (expected.is_file()
            && (
                stat.st_nlink as u64,
                stat.st_ctime as i64,
                stat.st_ctime_nsec as i64,
                stat.st_size as u64,
            ) != (
                expected.nlink(),
                expected.ctime(),
                expected.ctime_nsec(),
                expected.size(),
            ))
    {
        bail!("entry changed since inventory");
    }
    let flags = if expected.is_dir() {
        libc::AT_REMOVEDIR
    } else {
        0
    };
    // SAFETY: unlinkat is anchored to the verified parent and never follows
    // the final component; directories are removed only if empty.
    if unsafe { libc::unlinkat(fd, name.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

/// Write a private checkpoint atomically, through the validated directory.
pub(super) fn write_private(path: &Path, parent: &Metadata, bytes: &[u8]) -> Result<()> {
    let dir = directory(path.parent().context("missing checkpoint parent")?)?;
    if !same(parent, &dir.metadata()?) || !owned(parent, true) {
        bail!("checkpoint parent changed");
    }
    let target = CString::new(
        path.file_name()
            .context("missing checkpoint filename")?
            .as_encoded_bytes(),
    )?;
    let temp = CString::new(format!(".uninstall-{}.tmp", std::process::id()))?;
    let fd = dir.as_raw_fd();
    // SAFETY: fd and both path strings remain live through these calls.
    let temporary = unsafe {
        libc::openat(
            fd,
            temp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if temporary < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: openat returned a new descriptor.
    let mut file = unsafe { File::from_raw_fd(temporary) };
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        if unsafe { libc::renameat(fd, temp.as_ptr(), fd, target.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        dir.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        unsafe { libc::unlinkat(fd, temp.as_ptr(), 0) };
    }
    result
}
