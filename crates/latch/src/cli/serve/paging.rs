//! Opaque page cursors: `"<prefix>-<binding>-<offset>"`.
//!
//! The prefix versions the cursor format, the binding ties a cursor to the
//! exact listing it was issued for (a fingerprint, or the ids it pages
//! through), and the offset is where the next page starts. Each caller keeps
//! its own range checks and error type; this only spells and splits.

/// The cursor for the page of the `binding` listing that starts at `offset`.
pub(crate) fn cursor(prefix: &str, binding: &str, offset: usize) -> String {
    format!("{prefix}-{binding}-{offset}")
}

/// The offset `cursor` names when it was issued under `prefix` for exactly
/// `binding` and is at most `max_len` bytes; `None` when it is stale, forged
/// or malformed.
pub(crate) fn parse_cursor(
    cursor: &str,
    prefix: &str,
    binding: &str,
    max_len: usize,
) -> Option<usize> {
    if cursor.len() > max_len {
        return None;
    }
    let (observed, offset) = cursor
        .strip_prefix(prefix)?
        .strip_prefix('-')?
        .rsplit_once('-')?;
    if observed != binding {
        return None;
    }
    offset.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{cursor, parse_cursor};

    #[test]
    fn a_cursor_round_trips_only_for_its_own_binding() {
        let issued = cursor("v1", "abc-def", 50);
        assert_eq!(issued, "v1-abc-def-50");
        assert_eq!(parse_cursor(&issued, "v1", "abc-def", 160), Some(50));
        assert_eq!(parse_cursor(&issued, "v2", "abc-def", 160), None);
        assert_eq!(parse_cursor(&issued, "v1", "abc", 160), None);
        assert_eq!(parse_cursor(&issued, "v1", "abc-def", 12), None);
        assert_eq!(parse_cursor("v1abc-def-50", "v1", "abc-def", 160), None);
        assert_eq!(parse_cursor("v1-abc-def-x", "v1", "abc-def", 160), None);
        assert_eq!(parse_cursor("v1-abc-def", "v1", "abc-def", 160), None);
    }
}
