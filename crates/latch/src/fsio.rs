//! Private-file I/O: owner-only directories and atomic owner-only writes.
//!
//! Every replacement goes through a fresh temporary file in the target's own
//! directory, named `.<file name>.<16 hex digits>.tmp`, so a reader never sees
//! a torn file and a crash leaves the previous version whole. Uninstall's
//! inventory recognises that name shape (`random_temp`).

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde::Serialize;

use crate::session::paths::{DIR_MODE, FILE_MODE};

/// How [`write_private_atomic_with`] publishes a file.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WriteOptions {
    /// Exact mode of the published file (not reduced by the umask).
    pub mode: u32,
    /// Whether to fsync the parent directory after the rename.
    pub sync_dir: bool,
}

impl WriteOptions {
    /// Mode 0600 without the directory fsync, for state whose loss in a
    /// crash only repeats work.
    pub(crate) const fn no_dir_sync() -> Self {
        Self {
            mode: FILE_MODE,
            sync_dir: false,
        }
    }
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            mode: FILE_MODE,
            sync_dir: true,
        }
    }
}

/// Creates `path` and any missing parents owner-only (0700), then sets the
/// mode of `path` itself to 0700 even when it already existed.
pub(crate) fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE)
        .create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(DIR_MODE))
}

/// Atomically replaces `path` with `bytes`, mode 0600, syncing the directory.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_private_atomic_with(path, bytes, WriteOptions::default())
}

/// Serializes `value` as compact JSON and writes it like
/// [`write_private_atomic`].
pub(crate) fn write_json_private_atomic<T: Serialize + ?Sized>(
    path: &Path,
    value: &T,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    write_private_atomic(path, &bytes)
}

/// Atomically replaces `path` with `bytes`: a fresh temporary file in the same
/// directory (created exclusively, never through a symlink), fsync, rename
/// over the target, and optionally fsync of the directory. The temporary file
/// is removed on any failure before the rename.
pub(crate) fn write_private_atomic_with(
    path: &Path,
    bytes: &[u8],
    options: WriteOptions,
) -> io::Result<()> {
    let temporary = write_private_temp(path, bytes, options.mode)?;
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if options.sync_dir {
        sync_dir(parent_dir(path))?;
    }
    Ok(())
}

/// Writes `bytes` to a new, flushed temporary file beside `target` and
/// returns its path. The caller publishes it (rename or hard link) and is
/// responsible for removing it afterwards.
pub(crate) fn write_private_temp(target: &Path, bytes: &[u8], mode: u32) -> io::Result<PathBuf> {
    let (temporary, mut file) = create_temp(target, mode)?;
    let written = file
        .set_permissions(fs::Permissions::from_mode(mode))
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(temporary)
}

/// Flushes a directory entry so a rename or new link survives a crash.
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Removes temporary files a crashed writer left for `name` in `dir`: both
/// this module's names and the fixed `.<name>.tmp` older versions used.
pub(crate) fn remove_stale_temps(dir: &Path, name: &str) {
    let _ = fs::remove_file(dir.join(format!(".{name}.tmp")));
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|candidate| is_temp_for(candidate, name))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether `candidate` is a temporary name this module makes for `name`.
pub(crate) fn is_temp_for(candidate: &str, name: &str) -> bool {
    candidate
        .strip_prefix('.')
        .and_then(|rest| rest.strip_prefix(name))
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .is_some_and(|nonce| nonce.len() == 16 && nonce.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn create_temp(target: &Path, mode: u32) -> io::Result<(PathBuf, File)> {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let name = target
        .file_name()
        .map(OsStr::to_string_lossy)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let parent = parent_dir(target);
    let mut attempts = 0;
    loop {
        // Unique per process by the counter; across processes by the pid.
        let sequence = (crate::util::unix_nanos() as u32).wrapping_add(
            COUNTER
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_mul(0x9E37_79B9),
        );
        let temporary = parent.join(format!(
            ".{name}.{:08x}{sequence:08x}.tmp",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temporary)
        {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && attempts < 16 => {
                attempts += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn atomic_write_replaces_with_private_mode_and_no_leftovers() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state.json");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_private_atomic(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(mode(&path), 0o600);
        write_json_private_atomic(&path, &serde_json::json!({"a": 1})).unwrap();
        assert_eq!(fs::read(&path).unwrap(), br#"{"a":1}"#);
        assert_eq!(names(temp.path()), ["state.json"]);
    }

    #[test]
    fn atomic_write_uses_the_requested_mode_and_replaces_a_symlink_not_its_target() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        fs::write(&target, b"keep").unwrap();
        let path = temp.path().join("config.toml");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        write_private_atomic_with(
            &path,
            b"x",
            WriteOptions {
                mode: 0o640,
                sync_dir: false,
            },
        )
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(fs::symlink_metadata(&path).unwrap().is_file());
        assert_eq!(mode(&path), 0o640);
    }

    #[test]
    fn failed_publish_leaves_no_temporary() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("occupied");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("child"), b"").unwrap();
        assert!(write_private_atomic(&path, b"x").is_err());
        assert_eq!(names(temp.path()), ["occupied"]);
        assert!(write_private_atomic(&temp.path().join("missing/file"), b"x").is_err());
    }

    #[test]
    fn temporary_names_are_unique_and_recognised() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("a.json");
        let first = write_private_temp(&target, b"1", FILE_MODE).unwrap();
        let second = write_private_temp(&target, b"2", FILE_MODE).unwrap();
        assert_ne!(first, second);
        for path in [&first, &second] {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(is_temp_for(name, "a.json"), "{name}");
            assert_eq!(mode(path), 0o600);
        }
        assert!(!is_temp_for(".a.json.tmp", "a.json"));
        fs::write(temp.path().join(".a.json.tmp"), b"").unwrap();
        fs::write(temp.path().join("b.json"), b"").unwrap();
        remove_stale_temps(temp.path(), "a.json");
        assert_eq!(names(temp.path()), ["b.json"]);
    }

    #[test]
    fn private_dir_is_created_and_tightened() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("a/b");
        ensure_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&temp.path().join("a")), 0o700);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        let file = temp.path().join("file");
        fs::write(&file, b"").unwrap();
        assert!(ensure_private_dir(&file).is_err());
    }
}
