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
//!
//! Before the agent starts, 0.177.3 can draw two full-screen views on the
//! alternate screen (captured live in W14): the update prompt and the folder
//! trust dialog. Both use the `›` pointer with a lowercase
//! "enter continue · esc …" footer:
//!
//! ```text
//!   Update available · 0.177.3 → 0.177.4
//!   Release notes: …
//!
//! › 1. Update now (runs `…`)
//!   2. Skip
//!   3. Skip until next version
//!
//!   enter continue · esc skip
//! ```
//!
//! When Codex ends, its viewport is cleared and the history cells stay on the
//! primary screen, followed by its exit summary (token usage, how to resume)
//! or, for a fatal error, an `ERROR:` line, and then the shell's prompt. The
//! exit rule (`codex.exit_error`) reads that screen once.

use crate::attention::contract::{AttentionCategory, AttentionKind};

use super::layout::{
    after_ignore_case, clock_time, contains_ignore_case, duration_words, indent, is_blank,
    option_row, prev_content, rows_above, starts_with_ignore_case, starts_with_month,
    trailing_dialog,
};
use super::{Agent, ExitClass, Finding, RetryAt, RuleMeta, RulePurpose, Screen, Signature};

const POINTER: char = '›';
const EN: &[&str] = &["en"];

pub(super) static RULES: [&RuleMeta; 8] = [
    &SIGN_IN,
    &PROJECT_TRUST,
    &UPDATE_PROMPT,
    &APPROVAL,
    &RATE_LIMIT,
    &STREAM_RETRY,
    &EXIT_ERROR,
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
    version: 2,
    agent: Agent::Codex,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::NeedsInput,
        kinds: &[AttentionKind::WorkspaceTrust],
    },
    prompt: "Startup project-trust prompt (\"Do you trust the contents of this directory?\", or from \
             0.177.3 \"Folder access / Trust this folder?\")",
    evidence: "A numbered option list with the › pointer on one option and a footer within two blank \
               rows as the last content on the screen; either (@1 wording, primary screen only) option \
               1 \"Yes…\", a heading about trusting the directory within ten rows above and a \"Press \
               enter to continue\" footer; or (@2, 0.177.3, primary or alternate screen) option 1 \
               \"Trust and continue\", a \"Trust this folder?\" row within ten rows above and an \
               \"enter continue\" footer.",
    languages: EN,
    known_gaps: &[
        "The @1 wording has no live capture: its fixtures are synthetic.",
        "Codex sessions that Latch hosts through its app-server do not show this dialog (W14 D8).",
        "The dialog's OSC 7501 state report is not read (future work, docs/DECISION_SESSION_WATCHDOG.md).",
    ],
};

static UPDATE_PROMPT: RuleMeta = RuleMeta {
    id: "codex.update_prompt",
    version: 1,
    agent: Agent::Codex,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::NeedsInput,
        kinds: &[AttentionKind::Choice],
    },
    prompt: "Startup update prompt (\"Update available … 1. Update now 2. Skip 3. Skip until next version\")",
    evidence: "Primary or alternate screen; a numbered option list with the › pointer on one option, \
               option 1 \"Update now…\" and an option \"Skip…\"; an \"Update available\" heading \
               within six rows above; an \"enter continue\" footer that also offers \"esc skip\", within \
               two blank rows, as the last content on the screen.",
    languages: EN,
    known_gaps: &[
        "Captured from 0.177.3 only; other update screens (a failed or running update) are not matched.",
    ],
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
    version: 2,
    agent: Agent::Codex,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::ConnectionProblem,
        kinds: &[AttentionKind::Retrying, AttentionKind::RetriesExhausted],
    },
    prompt: "Stream error retry banner (\"Reconnecting… 2/5\" in the live status row); the final \
             attempt or the give-up error is retries exhausted",
    evidence:
        "The live status row (glyph, \"Reconnecting\"/\"Retrying\" with an N/M count, and \"esc \
               to interrupt\"), optionally followed by indented └ detail rows, as the last history \
               rows directly above the composer, whose indented footer ends the screen; N ≥ M is \
               retries exhausted. Or (@2) an error cell starting with ■ at column 0 that ends with \
               \"exceeded retry limit, last status: <HTTP status>\", as the last history cell \
               directly above the composer: retries exhausted.",
    languages: EN,
    known_gaps: &[
        "No live capture yet: fixtures are synthetic, and the final-attempt and give-up wording is unverified against a real agent.",
    ],
};

static EXIT_ERROR: RuleMeta = RuleMeta {
    id: "codex.exit_error",
    version: 1,
    agent: Agent::Codex,
    purpose: RulePurpose::ExitError {
        outcomes: &[
            (AttentionCategory::RateLimited, AttentionKind::RateLimit),
            (AttentionCategory::SignInRequired, AttentionKind::SignIn),
            (
                AttentionCategory::ConnectionProblem,
                AttentionKind::RetriesExhausted,
            ),
        ],
    },
    prompt: "Codex ended on an error and the shell prompt is back: its last history cell is an error \
             (usage limit, retry limit, HTTP error status) or it printed a fatal \"ERROR:\" line",
    evidence: "Read once, when Codex leaves a shell session's foreground and output has settled; \
               primary screen. The last content row is the shell prompt at column 0; above it only \
               blank rows and Codex's exit summary (\"Token usage:\", \"To continue this session\") \
               at column 0; above those, ending Codex's output, either an error cell starting with ■ \
               at column 0 (continuation rows indented by two) or a one-row \"ERROR: \" line at \
               column 0, with a blank row directly above. Classes: \
               \"usage limit\" or HTTP 429 is rate_limit (rate_limited); \"exceeded retry limit, last \
               status: <HTTP status>\" is retry_limit, another \"unexpected status <code>\" is \
               api_error, and the ERROR row is fatal (connection_problem/retries_exhausted); HTTP 401 \
               is auth (sign_in_required). Any other error cell (an interrupted turn) is not matched.",
    languages: EN,
    known_gaps: &[
        "No live capture of Codex ending: fixtures are synthetic, and the exit summary, the \
         fatal ERROR line and the blank row above the error are the author's reading of Codex.",
        "Not read when the whole session exits (the agent was the session's own process): the \
         exit status covers that case.",
        "A shell prompt of more than one row, or a fatal ERROR message wrapped onto more than \
         one row, is not matched.",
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
        .or_else(|| update_prompt(screen))
        .or_else(|| approval(screen))
        .or_else(|| rate_limit(screen))
        .or_else(|| stream_retry(screen))
        .or_else(|| stream_gave_up(screen))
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
    project_trust_folder_access(screen).or_else(|| project_trust_directory(screen))
}

/// The @1 wording: "Do you trust the contents of this directory?" on the
/// primary screen.
fn project_trust_directory(screen: &Screen<'_>) -> Option<Finding> {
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

/// The 0.177.3 wording (@2): "Folder access / Trust this folder? … 1. Trust
/// and continue", drawn on the alternate screen with an "enter continue · esc
/// back" footer.
fn project_trust_folder_access(screen: &Screen<'_>) -> Option<Finding> {
    let dialog = trailing_dialog(screen, POINTER, |row| {
        starts_with_ignore_case(row, "enter continue")
    })?;
    if !dialog.options.label_starts_with(0, "Trust and continue") {
        return None;
    }
    let (heading, _) = rows_above(screen.rows(), dialog.options.start, 10)
        .find(|(_, row)| starts_with_ignore_case(row.trim(), "Trust this folder?"))?;
    Some(PROJECT_TRUST.finding(
        AttentionKind::WorkspaceTrust,
        heading..dialog.footer + 1,
        None,
    ))
}

/// The update prompt Codex draws before the agent starts when a newer release
/// exists. It waits for Enter or Esc; nothing else happens until it is
/// answered.
fn update_prompt(screen: &Screen<'_>) -> Option<Finding> {
    let dialog = trailing_dialog(screen, POINTER, |row| {
        starts_with_ignore_case(row, "enter continue") && contains_ignore_case(row, "esc skip")
    })?;
    let options = &dialog.options;
    if !options.label_starts_with(0, "Update now")
        || !options
            .labels
            .iter()
            .skip(1)
            .any(|label| starts_with_ignore_case(label, "Skip"))
    {
        return None;
    }
    let (heading, _) = rows_above(screen.rows(), options.start, 6)
        .find(|(_, row)| starts_with_ignore_case(row.trim(), "Update available"))?;
    Some(UPDATE_PROMPT.finding(AttentionKind::Choice, heading..dialog.footer + 1, None))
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
    let count = header.split_whitespace().find_map(|word| {
        let word = word.trim_matches(|c: char| !c.is_ascii_digit() && c != '/');
        let (n, m) = word.split_once('/')?;
        Some((n.parse::<u32>().ok()?, m.parse::<u32>().ok()?))
    });
    let (attempt, attempts) = count?;
    if !(retrying && contains_ignore_case(header, "esc to interrupt")) {
        return None;
    }
    // The last attempt is under way: nothing retries after it.
    if attempts > 0 && attempt >= attempts {
        return Some(STREAM_RETRY.finding(AttentionKind::RetriesExhausted, status..last + 1, None));
    }
    let retry_at = after_ignore_case(header, " in ")
        .and_then(duration_words)
        .map(|seconds| RetryAt::After { seconds });
    Some(STREAM_RETRY.finding(AttentionKind::Retrying, status..last + 1, retry_at))
}

/// The error cell Codex prints when it gives up on a stream: "■ stream
/// disconnected …: exceeded retry limit, last status: …", as the last
/// history cell above the composer.
fn stream_gave_up(screen: &Screen<'_>) -> Option<Finding> {
    let rows = screen.rows();
    let (head, last) = last_error_cell(screen)?;
    let text = rows[head..=last]
        .iter()
        .map(|row| row.trim())
        .collect::<Vec<_>>()
        .join(" ");
    // The message ends with the last HTTP status ("503 Service
    // Unavailable"); a row after it is not part of the cell.
    let ends_with_status = after_ignore_case(&text, "exceeded retry limit, last status:")
        .is_some_and(|status| is_http_status(status.trim()));
    ends_with_status
        .then(|| STREAM_RETRY.finding(AttentionKind::RetriesExhausted, head..last + 1, None))
}

/// The error Codex ended on, read from the shell screen it left behind.
pub(super) fn exit_error(screen: &Screen<'_>) -> Option<Finding> {
    if screen.alternate_screen() {
        return None;
    }
    let rows = screen.rows();
    let prompt = screen.last_content()?;
    if indent(rows[prompt]) > 0 || is_exit_output(rows[prompt]) {
        return None;
    }
    // Codex's exit summary sits between its last cell and the prompt.
    let end = (prompt.saturating_sub(6)..prompt)
        .rev()
        .find(|&index| !is_blank(rows[index]) && !is_exit_summary(rows[index]))?;
    if rows[end + 1..prompt]
        .iter()
        .any(|row| !is_blank(row) && !is_exit_summary(row))
    {
        return None;
    }
    let (head, class) = fatal_line(rows, end).or_else(|| error_cell(rows, end))?;
    // Codex separates its output from what came before by a blank row; a
    // command line directly above (`cat`) is not Codex's.
    if head == 0 || !is_blank(rows[head - 1]) {
        return None;
    }
    Some(EXIT_ERROR.exit_finding(class, head..prompt + 1))
}

/// Rows Codex prints when it ends: its exit summary or a fatal error.
fn is_exit_output(row: &str) -> bool {
    row.starts_with('■') || row.starts_with("ERROR: ") || is_exit_summary(row)
}

fn is_exit_summary(row: &str) -> bool {
    row.starts_with("Token usage:") || row.starts_with("To continue this session, run codex resume")
}

/// The fatal "ERROR: …" line Codex prints on its way out, as the row at
/// `end`. A message wrapped onto more rows is not told apart from a shell
/// prompt below it, so only a one-row message is read.
fn fatal_line(rows: &[&str], end: usize) -> Option<(usize, ExitClass)> {
    rows[end]
        .starts_with("ERROR: ")
        .then_some((end, ExitClass::Fatal))
}

/// The ■ error cell ending at `end`, and its class. An error cell without a
/// known class (an interrupted turn) is not an error exit.
fn error_cell(rows: &[&str], end: usize) -> Option<(usize, ExitClass)> {
    let head = history_cell_head(rows, end)?;
    if !rows[head].starts_with("■ ") || rows[head + 1..=end].iter().any(|row| indent(row) < 2) {
        return None;
    }
    let text = rows[head..=end]
        .iter()
        .map(|row| row.trim())
        .collect::<Vec<_>>()
        .join(" ");
    let status = |marker: &str| {
        after_ignore_case(&text, marker).and_then(|rest| {
            let code = rest.trim_start().get(..3)?;
            code.chars()
                .all(|c| c.is_ascii_digit())
                .then(|| code.parse::<u16>().ok())
                .flatten()
        })
    };
    let class = if contains_ignore_case(&text, "usage limit") {
        ExitClass::RateLimit
    } else if after_ignore_case(&text, "exceeded retry limit, last status:")
        .is_some_and(|status| is_http_status(status.trim()))
    {
        ExitClass::RetryLimit
    } else {
        match status("unexpected status ")? {
            401 => ExitClass::Auth,
            429 => ExitClass::RateLimit,
            400..=599 => ExitClass::ApiError,
            _ => return None,
        }
    };
    Some((head, class))
}

/// "503", "429 Too Many Requests": a three-digit code and its reason phrase.
fn is_http_status(text: &str) -> bool {
    let mut words = text.split(' ');
    let code = words.next().unwrap_or_default();
    code.len() == 3
        && code.chars().all(|c| c.is_ascii_digit())
        && words.all(|word| {
            word.starts_with(|c: char| c.is_ascii_uppercase())
                && word.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
        })
}

/// The ■ error cell that is the last history cell above the composer: its
/// head row and its last row.
fn last_error_cell(screen: &Screen<'_>) -> Option<(usize, usize)> {
    let rows = screen.rows();
    let last = prev_content(rows, composer(screen)?)?;
    let head = history_cell_head(rows, last)?;
    if !rows[head].starts_with("■ ") || rows[head + 1..=last].iter().any(|row| indent(row) < 2) {
        return None;
    }
    Some((head, last))
}

/// The live status row of a running turn ("• Working (12s • esc to
/// interrupt)", "• Reconnecting… 2/5 (… esc to interrupt)").
pub(super) fn is_status_row(row: &str) -> bool {
    let mut chars = row.chars();
    let Some(glyph) = chars.next() else {
        return false;
    };
    !glyph.is_alphanumeric()
        && !glyph.is_whitespace()
        && !matches!(glyph, '■' | '›' | '└')
        && contains_ignore_case(chars.as_str(), "esc to interrupt")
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
