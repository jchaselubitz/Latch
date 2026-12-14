//! Codex screen rules. All Codex-specific text the watchdog knows is in this
//! file.
//!
//! Codex draws an inline viewport on the primary screen. History cells start
//! at column 0 with a bullet (`•` for output, `■` for errors) and continue
//! indented by two. The bottom pane is either the composer
//!
//! ```text
//! › Ask Codex to do anything      composer (placeholder or draft)
//!
//!   100% context left · ? for shortcuts   footer (indented)
//! ```
//!
//! with the live status row ("• Working (12s • esc to interrupt)") above it
//! while a turn runs, or a selection view (onboarding, approvals) with the `›`
//! pointer and a "Press enter …" footer.

use crate::attention::contract::{AttentionCategory, AttentionKind};

use super::layout::{
    after_ignore_case, clock_time, contains_ignore_case, duration_words, indent, is_blank,
    option_row, prev_content, rows_above, starts_with_ignore_case, starts_with_month,
    trailing_dialog,
};
use super::{Agent, Finding, RetryAt, RuleMeta, RulePurpose, Screen, Signature};

const POINTER: char = '›';
const EN: &[&str] = &["en"];

pub(super) static RULES: [&RuleMeta; 6] = [
    &SIGN_IN,
    &PROJECT_TRUST,
    &APPROVAL,
    &RATE_LIMIT,
    &STREAM_RETRY,
    &SIGNATURE,
];

static SIGN_IN: RuleMeta = RuleMeta {
    id: "codex.sign_in",
    version: 1,
    agent: Agent::Codex,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::SignInRequired,
        kinds: &[AttentionKind::SignIn],
    },
    prompt: "Sign-in screen: the sign-in method picker, or \"Finish signing in via your browser\"",
    evidence: "Primary screen; either a numbered option list with the › pointer on one option and a \
               \"Sign in with …\" option, with a \"Press enter to continue\" footer as the last content; \
               or the \"Finish signing in via your browser\" heading with \"Press esc to cancel\" as the \
               last content on the screen.",
    languages: EN,
    known_gaps: &[
        "The device-code screen is not matched.",
        "The captured browser-wait screen did not record the Codex version.",
    ],
};

static PROJECT_TRUST: RuleMeta = RuleMeta {
    id: "codex.project_trust",
    version: 1,
    agent: Agent::Codex,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::NeedsInput,
        kinds: &[AttentionKind::WorkspaceTrust],
    },
    prompt: "Startup project-trust prompt (\"Do you trust the contents of this directory?\")",
    evidence: "Primary screen; a numbered option list with the › pointer on one option, option 1 \
               \"Yes…\"; a heading about trusting the directory within ten rows above; a \"Press enter \
               to continue\" footer within two blank rows as the last content on the screen.",
    languages: EN,
    known_gaps: &["No live capture yet: fixtures are synthetic."],
};

static APPROVAL: RuleMeta = RuleMeta {
    id: "codex.approval",
    version: 1,
    agent: Agent::Codex,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::NeedsInput,
        kinds: &[AttentionKind::Permission],
    },
    prompt: "Approval prompt (\"Would you like to run the following command?\", edits, permissions)",
    evidence: "A \"Would you like to …?\" question within twelve rows above a numbered option list with \
               the › pointer on one option and option 1 \"Yes…\"; a \"Press enter to confirm\" footer \
               within two blank rows as the last content on the screen.",
    languages: EN,
    known_gaps: &[
        "MCP elicitation and request_user_input views are not matched.",
        "No live capture yet: fixtures are synthetic.",
    ],
};

static RATE_LIMIT: RuleMeta = RuleMeta {
    id: "codex.rate_limit",
    version: 1,
    agent: Agent::Codex,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::RateLimited,
        kinds: &[AttentionKind::RateLimit],
    },
    prompt: "Usage limit reached (\"■ You've hit your usage limit … try again in/at …\")",
    evidence: "An error cell starting with ■ at column 0 (continuation rows indented) naming the usage \
               limit, as the last history cell directly above the composer, whose indented footer ends \
               the screen. \"try again in …\" and \"try again at <time>\" are parsed.",
    languages: EN,
    known_gaps: &[
        "A retry time shown with a date is matched but retry_at is left empty.",
        "No live capture yet: fixtures are synthetic.",
    ],
};

static STREAM_RETRY: RuleMeta = RuleMeta {
    id: "codex.stream_retry",
    version: 1,
    agent: Agent::Codex,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::ConnectionProblem,
        kinds: &[AttentionKind::Retrying],
    },
    prompt: "Stream error retry banner (\"Reconnecting… 2/5\" in the live status row)",
    evidence:
        "The live status row (glyph, \"Reconnecting\"/\"Retrying\" with an N/M count, and \"esc \
               to interrupt\"), optionally followed by indented └ detail rows, as the last history \
               rows directly above the composer, whose indented footer ends the screen.",
    languages: EN,
    known_gaps: &[
        "Retries exhausted (the final stream error cell) is not distinguished from a failed turn.",
        "No live capture yet: fixtures are synthetic.",
    ],
};

static SIGNATURE: RuleMeta = RuleMeta {
    id: "codex.signature",
    version: 1,
    agent: Agent::Codex,
    purpose: RulePurpose::Signature,
    prompt: "The screen belongs to Codex",
    evidence: "The composer with a Codex footer (\"context left\" or \"? for shortcuts\") ends the \
               screen, or a Codex blocker rule matches. The \">_ OpenAI Codex (vX)\" header supplies \
               the version but never establishes the agent on its own.",
    languages: EN,
    known_gaps: &[],
};

pub(super) fn evaluate(screen: &Screen<'_>) -> Option<Finding> {
    sign_in(screen)
        .or_else(|| project_trust(screen))
        .or_else(|| approval(screen))
        .or_else(|| rate_limit(screen))
        .or_else(|| stream_retry(screen))
}

pub(super) fn signature(screen: &Screen<'_>) -> Option<Signature> {
    let rows = screen.rows();
    let composer_ends_screen = composer(screen).is_some_and(|composer| {
        rows[composer + 1..].iter().any(|row| {
            contains_ignore_case(row, "context left") || contains_ignore_case(row, "for shortcuts")
        })
    });
    if !composer_ends_screen && evaluate(screen).is_none() {
        return None;
    }
    let version = rows
        .iter()
        .find_map(|row| after_ignore_case(row, "OpenAI Codex (v"))
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
                .collect::<String>()
        })
        .filter(|version| !version.is_empty());
    Some(SIGNATURE.signature(version))
}

fn sign_in(screen: &Screen<'_>) -> Option<Finding> {
    if screen.alternate_screen() {
        return None;
    }
    if let Some(dialog) = trailing_dialog(screen, POINTER, |row| {
        contains_ignore_case(row, "Press enter to continue")
    }) {
        return dialog
            .options
            .labels
            .iter()
            .any(|label| starts_with_ignore_case(label, "Sign in with"))
            .then(|| {
                SIGN_IN.finding(
                    AttentionKind::SignIn,
                    dialog.options.start..dialog.footer + 1,
                    None,
                )
            });
    }
    let rows = screen.rows();
    let footer = screen.last_content()?;
    if !rows[footer]
        .trim()
        .eq_ignore_ascii_case("Press esc to cancel")
        || indent(rows[footer]) > 4
    {
        return None;
    }
    let (heading, _) = rows_above(rows, footer, 20)
        .find(|(_, row)| contains_ignore_case(row, "Finish signing in via your browser"))?;
    Some(SIGN_IN.finding(AttentionKind::SignIn, heading..footer + 1, None))
}

fn project_trust(screen: &Screen<'_>) -> Option<Finding> {
    if screen.alternate_screen() {
        return None;
    }
    let dialog = trailing_dialog(screen, POINTER, |row| {
        contains_ignore_case(row, "Press enter to continue")
    })?;
    if !dialog.options.label_starts_with(0, "Yes") {
        return None;
    }
    let (heading, _) = rows_above(screen.rows(), dialog.options.start, 10).find(|(_, row)| {
        contains_ignore_case(row, "trust the contents of this directory")
            || contains_ignore_case(row, "allow Codex to work in this folder")
    })?;
    Some(PROJECT_TRUST.finding(
        AttentionKind::WorkspaceTrust,
        heading..dialog.footer + 1,
        None,
    ))
}

fn approval(screen: &Screen<'_>) -> Option<Finding> {
    let dialog = trailing_dialog(screen, POINTER, |row| {
        contains_ignore_case(row, "Press enter to confirm")
    })?;
    if !dialog.options.label_starts_with(0, "Yes") {
        return None;
    }
    let (question, _) = rows_above(screen.rows(), dialog.options.start, 12).find(|(_, row)| {
        let row = row.trim();
        starts_with_ignore_case(row, "Would you like to") && row.ends_with('?')
    })?;
    Some(APPROVAL.finding(AttentionKind::Permission, question..dialog.footer + 1, None))
}

fn rate_limit(screen: &Screen<'_>) -> Option<Finding> {
    let rows = screen.rows();
    let last = prev_content(rows, composer(screen)?)?;
    let head = history_cell_head(rows, last)?;
    if !rows[head].starts_with("■ ") {
        return None;
    }
    // The cell ends with the sentence that says when to try again; a row
    // after it is not part of the cell.
    let mut text = String::new();
    for (offset, row) in rows[head..=last].iter().enumerate() {
        if offset > 0 && contains_ignore_case(&text, "try again") && text.ends_with('.') {
            return None;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(row.trim());
    }
    if !contains_ignore_case(&text, "usage limit") {
        return None;
    }
    let retry_at = if let Some(rest) = after_ignore_case(&text, "try again in ") {
        duration_words(rest).map(|seconds| RetryAt::After { seconds })
    } else if let Some(rest) = after_ignore_case(&text, "try again at ") {
        (!starts_with_month(rest))
            .then(|| clock_time(rest))
            .flatten()
            .map(|(hour, minute, _)| RetryAt::ClockTime {
                hour,
                minute,
                zone: None,
            })
    } else {
        None
    };
    Some(RATE_LIMIT.finding(AttentionKind::RateLimit, head..last + 1, retry_at))
}

fn stream_retry(screen: &Screen<'_>) -> Option<Finding> {
    let rows = screen.rows();
    let last = prev_content(rows, composer(screen)?)?;
    // Detail rows hang under the status row: "  └ stream disconnected …".
    let status = (last.saturating_sub(4)..=last)
        .rev()
        .take_while(|&index| !is_blank(rows[index]))
        .find(|&index| indent(rows[index]) == 0)?;
    if rows[status + 1..=last]
        .iter()
        .any(|row| indent(row) < 2 || !row.trim_start().starts_with('└'))
    {
        return None;
    }
    let status_row = rows[status];
    let mut chars = status_row.chars();
    let glyph = chars.next()?;
    let header = chars.as_str().trim_start();
    if glyph.is_alphanumeric() || glyph == '■' {
        return None;
    }
    let retrying = ["Reconnecting", "Re-connecting", "Retrying"]
        .iter()
        .any(|word| starts_with_ignore_case(header, word));
    let counted = header.split_whitespace().any(|word| {
        let word = word.trim_matches(|c: char| !c.is_ascii_digit() && c != '/');
        word.split_once('/').is_some_and(|(n, m)| {
            !n.is_empty()
                && !m.is_empty()
                && n.chars().all(|c| c.is_ascii_digit())
                && m.chars().all(|c| c.is_ascii_digit())
        })
    });
    if !(retrying && counted && contains_ignore_case(header, "esc to interrupt")) {
        return None;
    }
    let retry_at = after_ignore_case(header, " in ")
        .and_then(duration_words)
        .map(|seconds| RetryAt::After { seconds });
    Some(STREAM_RETRY.finding(AttentionKind::Retrying, status..last + 1, retry_at))
}

/// The composer row, when it and its indented footer end the screen.
fn composer(screen: &Screen<'_>) -> Option<usize> {
    let rows = screen.rows();
    let last = screen.last_content()?;
    let composer = (last.saturating_sub(3)..=last)
        .rev()
        .find(|&index| rows[index].trim_start().starts_with(POINTER))?;
    if indent(rows[composer]) > 1 || option_row(rows[composer], POINTER).is_some() {
        return None;
    }
    rows[composer + 1..=last]
        .iter()
        .all(|row| is_blank(row) || indent(row) >= 2)
        .then_some(composer)
}

/// The column-0 row that starts the history cell ending at `last`.
fn history_cell_head(rows: &[&str], last: usize) -> Option<usize> {
    (last.saturating_sub(6)..=last)
        .rev()
        .take_while(|&index| !is_blank(rows[index]))
        .find(|&index| indent(rows[index]) == 0)
}
