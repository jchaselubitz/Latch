use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use zeroize::Zeroizing;

/// Desktop owns the helper restart policy and Keychain enrollment. Find only
/// the Desktop instance supervising this home, without signalling processes.
pub(super) fn is_running(root: &Path) -> Result<bool> {
    let output = std::process::Command::new("/bin/ps")
        .args([
            "-ww",
            "-U",
            &super::files::uid().to_string(),
            "-o",
            "pid=,comm=",
        ])
        .output()?;
    if !output.status.success() {
        bail!("process inventory failed");
    }
    for line in output.stdout.split(|byte| *byte == b'\n') {
        let line = line.trim_ascii();
        let Some(separator) = line.iter().position(u8::is_ascii_whitespace) else {
            continue;
        };
        let name = Path::new(OsStr::from_bytes(line[separator..].trim_ascii()));
        if name.file_name() != Some(OsStr::new("LatchDesktop")) {
            continue;
        }
        let pid: libc::pid_t = std::str::from_utf8(&line[..separator])?.parse()?;
        let home = launch_home(pid)?
            .or_else(|| super::login_home().map(|home| home.join(".latch")))
            .context("could not establish Desktop's Latch home")?;
        if !home.is_absolute() {
            bail!("Desktop is running with a relative Latch home");
        }
        if home == root || home.canonicalize().is_ok_and(|home| home == root) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn launch_home(pid: libc::pid_t) -> Result<Option<PathBuf>> {
    // Apple's ps also uses KERN_PROCARGS2 to read the launch environment.
    // The returned buffer contains other variables; discard it after extracting
    // LATCH_HOME and never log or include it in the uninstall result.
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut bytes = Zeroizing::new(vec![0_u8; 1024 * 1024]);
    let mut len = bytes.len();
    // SAFETY: mib and the bounded output buffer are valid for this call.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as _,
            bytes.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error()).context("cannot read Desktop's launch home");
    }
    parse_launch_home(bytes.get(..len).context("invalid process buffer length")?)
}

fn parse_launch_home(bytes: &[u8]) -> Result<Option<PathBuf>> {
    let argc = i32::from_ne_bytes(
        bytes
            .get(..4)
            .context("invalid process buffer")?
            .try_into()?,
    );
    if argc <= 0 {
        bail!("Desktop's process arguments could not be inspected");
    }
    let rest = &bytes[4..];
    let path_end = rest
        .iter()
        .position(|byte| *byte == 0)
        .context("invalid executable path")?;
    if Path::new(OsStr::from_bytes(&rest[..path_end])).file_name()
        != Some(OsStr::new("LatchDesktop"))
    {
        bail!("Desktop process changed during inventory");
    }
    let rest = &rest[path_end + 1..];
    let argv_start = rest
        .iter()
        .position(|byte| *byte != 0)
        .context("missing process arguments")?;
    let mut strings = rest[argv_start..].split(|byte| *byte == 0);
    for _ in 0..argc {
        strings.next().context("missing process argument")?;
    }
    Ok(strings
        .take_while(|value| !value.is_empty())
        .find_map(|value| value.strip_prefix(b"LATCH_HOME="))
        .filter(|value| !value.is_empty())
        .map(|value| PathBuf::from(OsStr::from_bytes(value))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reads_latch_home_from_environment_after_argv() {
        let args = [
            &2i32.to_ne_bytes()[..],
            b"/Applications/Latch.app/Contents/MacOS/LatchDesktop\0\0",
            b"LatchDesktop\0LATCH_HOME=/wrong\0",
            b"HOME=/Users/other\0LATCH_HOME=/tmp/some home\0\0",
        ]
        .concat();
        assert_eq!(
            parse_launch_home(&args).unwrap(),
            Some(PathBuf::from("/tmp/some home"))
        );
    }
}
