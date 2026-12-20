//! Agent-neutral readers of screen structure: blank rows, horizontal rules,
//! numbered option lists with a selection pointer, trailing dialogs, and the
//! small time parsers the retry rules share. No agent text lives here.

use super::Screen;
use crate::conversation::numbered_option;

/// Whether a row has no visible content.
pub(super) fn is_blank(row: &str) -> bool {
    row.trim().is_empty()
}

/// Leading spaces.
pub(super) fn indent(row: &str) -> usize {
    row.chars().take_while(|c| *c == ' ').count()
}

/// A full horizontal rule, as agents draw around composers and dialogs.
pub(super) fn is_rule_line(row: &str) -> bool {
    let row = row.trim();
    row.chars().count() >= 20 && row.chars().all(|c| c == '─' || c == '━')
}

/// The nearest row above `before` with content.
pub(super) fn prev_content(rows: &[&str], before: usize) -> Option<usize> {
    rows[..before.min(rows.len())]
        .iter()
        .rposition(|row| !is_blank(row))
}

/// One numbered option row: `❯ 1. Yes` (selected) or `  2. No`.
#[derive(Debug, Clone, Copy)]
pub(super) struct OptionRow<'a> {
    pub number: u8,
    pub label: &'a str,
    pub selected: bool,
    /// Column where the pointer or, without one, the number starts.
    pub column: usize,
}

pub(super) fn option_row(row: &str, pointer: char) -> Option<OptionRow<'_>> {
    let column = indent(row);
    let trimmed = row.trim_start();
    let (selected, rest) = match trimmed.strip_prefix(pointer) {
        Some(rest) => (true, rest),
        None => (false, trimmed),
    };
    // Another agent's pointer is not this agent's option row.
    if !selected && rest.starts_with(['❯', '›', '>']) {
        return None;
    }
    let (number, label) = numbered_option(rest)?;
    Some(OptionRow {
        number: number.parse().ok()?,
        label,
        selected,
        column,
    })
}

/// A run of consecutive numbered options, `1.` to `n.`, exactly one of them
/// under the selection pointer. Rows between options that are indented past
/// the option column are descriptions or wrapped labels.
#[derive(Debug, Clone)]
pub(super) struct OptionList<'a> {
    pub start: usize,
    pub labels: Vec<&'a str>,
}

impl OptionList<'_> {
    pub fn label_starts_with(&self, index: usize, prefix: &str) -> bool {
        self.labels
            .get(index)
            .is_some_and(|label| starts_with_ignore_case(label, prefix))
    }

    pub fn last_label_starts_with(&self, prefix: &str) -> bool {
        self.labels
            .last()
            .is_some_and(|label| starts_with_ignore_case(label, prefix))
    }
}

/// The option list whose last row (an option or its description) is `last`,
/// with the pointer on exactly one option.
pub(super) fn option_list_ending_at<'a>(
    rows: &[&'a str],
    last: usize,
    pointer: char,
) -> Option<OptionList<'a>> {
    options_ending_at(rows, last, pointer, 1)
}

/// The option list whose last row is `last`, with the pointer on none of its
/// options: a dialog that is painted but takes no keys.
pub(super) fn unselected_option_list_ending_at<'a>(
    rows: &[&'a str],
    last: usize,
    pointer: char,
) -> Option<OptionList<'a>> {
    options_ending_at(rows, last, pointer, 0)
}

fn options_ending_at<'a>(
    rows: &[&'a str],
    last: usize,
    pointer: char,
    pointers: usize,
) -> Option<OptionList<'a>> {
    // Option 1 is in the same unbroken block of rows, above `last`.
    let block_start = rows[..=last]
        .iter()
        .rposition(|row| is_blank(row))
        .map_or(0, |blank| blank + 1);
    let start = (block_start..=last)
        .rev()
        .find(|&index| option_row(rows[index], pointer).is_some_and(|row| row.number == 1))?;

    let mut labels = Vec::new();
    let mut selected = 0usize;
    let mut column = usize::MAX;
    for row in &rows[start..=last] {
        if let Some(option) = option_row(row, pointer) {
            if usize::from(option.number) != labels.len() + 1 {
                return None;
            }
            column = option.column;
            selected += usize::from(option.selected);
            labels.push(option.label);
        } else if indent(row) <= column.saturating_add(1) {
            return None;
        }
    }
    (labels.len() >= 2 && selected == pointers).then_some(OptionList { start, labels })
}

/// A selection dialog that is the last content on the screen: numbered
/// options with the pointer on one, then (after at most two blank rows) a
/// footer row and nothing else.
#[derive(Debug, Clone)]
pub(super) struct Dialog<'a> {
    pub options: OptionList<'a>,
    pub footer: usize,
}

pub(super) fn trailing_dialog<'a>(
    screen: &Screen<'a>,
    pointer: char,
    is_footer: impl Fn(&str) -> bool,
) -> Option<Dialog<'a>> {
    let rows = screen.rows();
    let footer = screen.last_content()?;
    if !is_footer(rows[footer].trim()) {
        return None;
    }
    let options_last = prev_content(rows, footer)?;
    if footer - options_last > 3 {
        return None;
    }
    let options = option_list_ending_at(rows, options_last, pointer)?;
    Some(Dialog { options, footer })
}

/// Rows above `start`, nearest first, up to `max` of them and stopping at a
/// horizontal rule (the top edge of a dialog).
pub(super) fn rows_above<'a, 'r>(
    rows: &'r [&'a str],
    start: usize,
    max: usize,
) -> impl Iterator<Item = (usize, &'a str)> + 'r {
    (start.saturating_sub(max)..start)
        .rev()
        .map(move |index| (index, rows[index]))
        .take_while(|(_, row)| !is_rule_line(row))
}

pub(super) fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.is_char_boundary(prefix.len())
        && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}

pub(super) fn contains_ignore_case(text: &str, needle: &str) -> bool {
    find_ignore_case(text, needle).is_some()
}

/// Byte offset of `needle` in `text`, ASCII case ignored.
pub(super) fn find_ignore_case(text: &str, needle: &str) -> Option<usize> {
    let hay = text.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len())
        .find(|&at| hay[at..at + needle.len()].eq_ignore_ascii_case(needle))
}

/// The text after the first occurrence of `marker` (ASCII case ignored).
pub(super) fn after_ignore_case<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    let at = find_ignore_case(text, marker)?;
    text.get(at + marker.len()..)
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// Whether `text` starts with a month name: a date the rules do not resolve.
pub(super) fn starts_with_month(text: &str) -> bool {
    let text = text.trim_start();
    MONTHS
        .iter()
        .any(|month| starts_with_ignore_case(text, month))
}

/// A wall-clock time at the start of `text`: `3pm`, `3:30 pm`, `11:05 AM`,
/// `15:00`. A bare number without am/pm is ambiguous and not a time.
/// Returns (hour 0–23, minute, bytes consumed).
pub(super) fn clock_time(text: &str) -> Option<(u8, u8, usize)> {
    let start = text.len() - text.trim_start().len();
    let bytes = text.as_bytes();
    let mut at = start;
    let digits = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count()
    };
    let hour_len = digits(at);
    if hour_len == 0 || hour_len > 2 {
        return None;
    }
    let mut hour: u8 = text[at..at + hour_len].parse().ok()?;
    at += hour_len;
    let mut minute = 0u8;
    let mut has_minute = false;
    if bytes.get(at) == Some(&b':') && digits(at + 1) == 2 {
        minute = text[at + 1..at + 3].parse().ok()?;
        at += 3;
        has_minute = true;
    }
    let after_space = at + bytes[at..].iter().take_while(|b| **b == b' ').count();
    let meridiem = text
        .get(after_space..after_space + 2)
        .map(str::to_ascii_lowercase);
    let alpha_follows = bytes
        .get(after_space + 2)
        .is_some_and(|b| b.is_ascii_alphabetic());
    match meridiem.as_deref() {
        Some(m @ ("am" | "pm")) if !alpha_follows => {
            if hour == 0 || hour > 12 {
                return None;
            }
            hour %= 12;
            if m == "pm" {
                hour += 12;
            }
            at = after_space + 2;
        }
        _ if has_minute => {}
        _ => return None,
    }
    (hour <= 23 && minute <= 59).then_some((hour, minute, at))
}

/// A spoken duration at the start of `text`: `4 seconds`, `2 hours 5
/// minutes`, `1 hour and 30 minutes`, `45m`. Returns seconds.
pub(super) fn duration_words(text: &str) -> Option<u64> {
    let mut total = 0u64;
    let mut pending: Option<u64> = None;
    let mut any = false;
    for token in text.split([' ', ',']).filter(|token| !token.is_empty()) {
        let token = token.to_ascii_lowercase();
        if let Some(number) = pending.take() {
            let unit = token.trim_end_matches(|c: char| !c.is_ascii_alphabetic());
            let scale = unit_seconds(unit)?;
            total = total.checked_add(number.checked_mul(scale)?)?;
            any = true;
            continue;
        }
        if token == "and" && any {
            continue;
        }
        let digits: String = token.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            break;
        }
        let number: u64 = digits.parse().ok()?;
        let unit = token[digits.len()..].trim_end_matches(|c: char| !c.is_ascii_alphabetic());
        if unit.is_empty() {
            pending = Some(number);
        } else {
            total = total.checked_add(number.checked_mul(unit_seconds(unit)?)?)?;
            any = true;
        }
    }
    any.then_some(total)
}

fn unit_seconds(unit: &str) -> Option<u64> {
    Some(match unit {
        "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
        "d" | "day" | "days" => 86_400,
        _ => return None,
    })
}
