//! Small helpers shared across the CLI, the gateway, and the observers.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// Seconds since the Unix epoch.
pub(crate) fn unix_secs() -> u64 {
    since_epoch().as_secs()
}

/// Milliseconds since the Unix epoch.
pub(crate) fn unix_millis() -> u64 {
    u64::try_from(since_epoch().as_millis()).unwrap_or(u64::MAX)
}

/// Nanoseconds since the Unix epoch, for names that must not collide.
pub(crate) fn unix_nanos() -> u128 {
    since_epoch().as_nanos()
}

/// Random bytes from the kernel.
pub(crate) fn random_bytes(count: usize) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0u8; count];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buffer)?;
    Ok(buffer)
}

/// `n` random bytes from the kernel, as `2 * n` lowercase hex characters.
pub(crate) fn random_hex(n: usize) -> io::Result<String> {
    Ok(crate::hex::encode(&random_bytes(n)?))
}

/// Compares two byte strings in time that depends only on their length.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0_u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The largest char boundary of `s` that is at most `index`.
pub(crate) fn floor_char_boundary(s: &str, index: usize) -> usize {
    let mut index = index.min(s.len());
    while !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Wraps a value as a single POSIX shell word.
///
/// The escape for an embedded single quote is `'"'"'` — close the quoted run,
/// emit one double-quoted apostrophe, reopen. It has to be exactly that, with
/// no backslashes: `open` quotes the session id, then quotes the whole attach
/// command again, so any error here is applied twice and reaches `latch attach`
/// as extra characters in the session id rather than as a syntax error.
pub(crate) fn shell_quote(value: impl AsRef<OsStr>) -> String {
    use std::os::unix::ffi::OsStrExt;

    let text = String::from_utf8_lossy(value.as_ref().as_bytes());
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}
