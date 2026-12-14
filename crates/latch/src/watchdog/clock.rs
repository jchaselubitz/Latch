//! Turns a retry time as the agent showed it into an instant.
//!
//! The rules read no clock. A relative wait ("retrying in 4 seconds") is
//! counted from the moment the screen was read. A wall-clock time ("resets
//! 3pm") means the next such time in the host's local zone, unless the agent
//! named another zone: that zone is resolved only when it is the host's own;
//! any other stays [`RetryInstant::Unresolved`], because this crate carries
//! no time-zone database.

use std::path::Path;

use super::observation::RetryInstant;
use super::rules::RetryAt;

/// Resolves `shown` against `now` (Unix seconds) in `local_zone`, the
/// host's IANA zone name when known.
pub(crate) fn resolve(shown: &RetryAt, now: u64, local_zone: Option<&str>) -> RetryInstant {
    match shown {
        RetryAt::After { seconds } => RetryInstant::At {
            unix_seconds: now.saturating_add(*seconds),
        },
        RetryAt::ClockTime { hour, minute, zone } => {
            let local = match zone.as_deref() {
                None => true,
                Some(zone) => local_zone.is_some_and(|local| same_zone(zone, local)),
            };
            match local.then(|| next_local(now, *hour, *minute)).flatten() {
                Some(unix_seconds) => RetryInstant::At { unix_seconds },
                None => RetryInstant::Unresolved {
                    hour: *hour,
                    minute: *minute,
                    zone: zone.clone().unwrap_or_else(|| "local".to_owned()),
                },
            }
        }
    }
}

fn same_zone(shown: &str, local: &str) -> bool {
    shown.eq_ignore_ascii_case(local) || (is_utc(shown) && is_utc(local))
}

fn is_utc(zone: &str) -> bool {
    matches!(
        zone.to_ascii_uppercase().as_str(),
        "UTC" | "ETC/UTC" | "GMT" | "ETC/GMT" | "UNIVERSAL" | "ZULU"
    )
}

/// The next `hour:minute` at or after `now - 60s` in the process's local
/// zone, via the C library's own zone rules.
fn next_local(now: u64, hour: u8, minute: u8) -> Option<u64> {
    if hour > 23 || minute > 59 {
        return None;
    }
    let now_t = libc::time_t::try_from(now).ok()?;
    // SAFETY: `tm` is plain data that localtime_r fills; mktime reads and
    // normalizes the struct we own.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now_t, &mut tm).is_null() {
            return None;
        }
        tm.tm_hour = i32::from(hour);
        tm.tm_min = i32::from(minute);
        tm.tm_sec = 0;
        tm.tm_isdst = -1;
        let mut at = libc::mktime(&mut tm);
        if at == -1 {
            return None;
        }
        // A time a minute or more in the past means tomorrow's.
        if at < now_t - 60 {
            tm.tm_mday += 1;
            tm.tm_isdst = -1;
            at = libc::mktime(&mut tm);
            if at == -1 {
                return None;
            }
        }
        u64::try_from(at).ok()
    }
}

/// The host's IANA zone: `TZ` when it names one, else the `/etc/localtime`
/// link target.
pub(crate) fn local_zone() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim_start_matches(':');
        if !tz.is_empty() && !tz.starts_with('/') {
            return Some(tz.to_owned());
        }
    }
    zone_from_link(&std::fs::read_link("/etc/localtime").ok()?)
}

fn zone_from_link(target: &Path) -> Option<String> {
    let text = target.to_str()?;
    let (_, zone) = text.split_once("zoneinfo/")?;
    (!zone.is_empty()).then(|| zone.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_wait_counts_from_the_read() {
        assert_eq!(
            resolve(&RetryAt::After { seconds: 4 }, 1_000, None),
            RetryInstant::At {
                unix_seconds: 1_004
            }
        );
    }

    #[test]
    fn a_clock_time_is_the_next_one_in_the_local_zone() {
        let now = crate::util::unix_secs();
        let RetryInstant::At { unix_seconds } = resolve(
            &RetryAt::ClockTime {
                hour: 15,
                minute: 0,
                zone: None,
            },
            now,
            None,
        ) else {
            panic!("a local clock time resolves");
        };
        assert!(unix_seconds + 60 >= now, "not in the past");
        assert!(unix_seconds <= now + 25 * 3600, "within a day");
    }

    #[test]
    fn only_the_hosts_own_zone_resolves_by_name() {
        let shown = RetryAt::ClockTime {
            hour: 9,
            minute: 30,
            zone: Some("Europe/Berlin".into()),
        };
        assert!(matches!(
            resolve(&shown, 1_000_000, Some("Europe/Berlin")),
            RetryInstant::At { .. }
        ));
        assert_eq!(
            resolve(&shown, 1_000_000, Some("America/New_York")),
            RetryInstant::Unresolved {
                hour: 9,
                minute: 30,
                zone: "Europe/Berlin".into()
            }
        );
    }

    #[test]
    fn the_zone_name_comes_from_the_localtime_link() {
        assert_eq!(
            zone_from_link(Path::new("/var/db/timezone/zoneinfo/Europe/Berlin")).as_deref(),
            Some("Europe/Berlin")
        );
        assert_eq!(zone_from_link(Path::new("/etc/UTC")), None);
    }
}
