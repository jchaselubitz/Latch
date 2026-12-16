//! RFC 3339 UTC timestamps: the one calendar implementation in the crate.

use std::time::{SystemTime, UNIX_EPOCH};

const MS_PER_DAY: u64 = 86_400_000;

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` for a Unix millisecond instant.
pub fn rfc3339(unix_ms: u64) -> String {
    let (date, clock) = split(unix_ms / 1000);
    format!("{date}T{clock}.{:03}Z", unix_ms % 1000)
}

/// `YYYY-MM-DDTHH:MM:SSZ` (no fractional seconds) for a Unix second instant.
pub fn rfc3339_secs(unix_secs: u64) -> String {
    let (date, clock) = split(unix_secs);
    format!("{date}T{clock}Z")
}

/// [`rfc3339_secs`] for the current time.
pub fn now_rfc3339_secs() -> String {
    rfc3339_secs(crate::util::unix_secs())
}

/// [`rfc3339_secs`] for a `SystemTime`; instants before the epoch read as the
/// epoch.
pub fn format_system_time(time: SystemTime) -> String {
    rfc3339_secs(
        time.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
}

fn split(unix_secs: u64) -> (String, String) {
    let days = (unix_secs / 86_400) as i64;
    let in_day = unix_secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    (
        format!("{year:04}-{month:02}-{day:02}"),
        format!(
            "{:02}:{:02}:{:02}",
            in_day / 3600,
            (in_day / 60) % 60,
            in_day % 60
        ),
    )
}

/// Parses the contract's UTC timestamp back to Unix milliseconds.
pub fn parse_rfc3339(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 || !text.ends_with('Z') {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u64> {
        let part = text.get(range)?;
        part.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    };
    if bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    let year = number(0..4)? as i64;
    let month = number(5..7)? as u32;
    let day = number(8..10)? as u32;
    let hour = number(11..13)?;
    let minute = number(14..16)?;
    let second = number(17..19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    let mut millis = 0;
    let rest = &text[19..text.len() - 1];
    if let Some(fraction) = rest.strip_prefix('.') {
        if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let padded: String = fraction.chars().chain("000".chars()).take(3).collect();
        millis = padded.parse().ok()?;
    } else if !rest.is_empty() {
        return None;
    }
    let days = days_from_civil(year, month, day);
    u64::try_from(days)
        .ok()
        .map(|days| days * MS_PER_DAY + ((hour * 60 + minute) * 60 + second) * 1000 + millis)
}

// Howard Hinnant's civil calendar algorithms (public domain).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let month = i64::from(month);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_round_trip_in_the_contract_format() {
        for ms in [0, 1_797_264_137_829, 951_782_400_000, 4_102_444_799_999] {
            let text = rfc3339(ms);
            assert_eq!(parse_rfc3339(&text), Some(ms), "{text}");
        }
        assert_eq!(rfc3339(1_797_264_000_000), "2026-12-14T16:00:00.000Z");
        assert_eq!(
            parse_rfc3339("2026-12-14T12:00:02Z"),
            Some(1_797_264_000_000 - 4 * 3_600_000 + 2_000)
        );
        assert_eq!(parse_rfc3339("2026-12-14 12:00:02Z"), None);
        assert_eq!(parse_rfc3339("2026-12-14T12:00:02+01:00"), None);
    }

    #[test]
    fn seconds_form_is_the_millisecond_form_without_the_fraction() {
        for secs in [
            0u64,
            951_782_400,
            1_709_208_000,
            4_102_444_799,
            4_107_542_400,
            32_503_680_000,
            253_402_300_799,
        ] {
            let ms = rfc3339(secs * 1000 + 123);
            let expected = format!("{}Z", &ms[..ms.len() - 5]);
            assert_eq!(rfc3339_secs(secs), expected);
        }
        assert_eq!(rfc3339_secs(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_secs(1_709_164_800), "2024-02-29T00:00:00Z");
        assert_eq!(rfc3339_secs(4_107_542_400), "2100-03-01T00:00:00Z");
        assert_eq!(rfc3339_secs(32_503_680_000), "3000-01-01T00:00:00Z");
    }

    #[test]
    fn format_system_time_matches_the_previous_libc_output() {
        let at = |secs: u64| UNIX_EPOCH + std::time::Duration::from_secs(secs);
        assert_eq!(format_system_time(at(0)), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_system_time(at(1_709_164_800 + 86_399)),
            "2024-02-29T23:59:59Z"
        );
        assert_eq!(
            format_system_time(at(1_797_264_137)),
            "2026-12-14T16:02:17Z"
        );
        assert_eq!(
            format_system_time(at(4_102_444_799)),
            "2099-12-31T23:59:59Z"
        );
        assert_eq!(
            format_system_time(UNIX_EPOCH - std::time::Duration::from_secs(5)),
            "1970-01-01T00:00:00Z"
        );
    }
}
