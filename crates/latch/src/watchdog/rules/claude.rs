//! Claude Code screen rules. All Claude-specific text the watchdog knows is
//! in this file.
//!
//! Two layouts matter. Before the TUI starts (workspace trust) Claude paints a
//! plain dialog on the primary screen. Inside the TUI (recorded 2.1.221 runs
//! it on the alternate screen) the bottom of the screen is the composer frame:
//!
//! ```text
//! ────────────────────────────────   top border
//! ❯                                  empty composer
//! ────────────────────────────────   bottom border
//!   ⏸ manual mode on · ? for shortcuts   footer (indented)
//! ```
//!
//! and a dialog replaces the frame. A notice can sit right-aligned on the row
//! directly above the top border ("◉ xhigh · /effort"), or start there with a
//! warning sign ("  ⚠ claude.ai connectors are disabled…").
//!
//! Since 2.1.339 a dialog raised while an unsent message is in the composer is
//! *held*: Claude paints it above the composer without a pointer and with the
//! footer "Send or clear your message to answer", and no key answers it. A
//! plan approval is not painted at all; one row says a question is waiting.

use crate::attention::contract::{AttentionCategory, AttentionKind};
use crate::conversation::is_empty_composer;

use super::layout::{
    after_ignore_case, clock_time, contains_ignore_case, duration_words, indent, is_blank,
    is_rule_line, prev_content, rows_above, starts_with_ignore_case, starts_with_month,
    trailing_dialog, unselected_option_list_ending_at, Dialog, OptionList,
};
use super::{Agent, Finding, RetryAt, RuleMeta, RulePurpose, Screen, Signature};

const POINTER: char = '❯';
const EN: &[&str] = &["en"];
/// Footer of a dialog held back by an unsent message.
const HELD_FOOTER: &str = "Send or clear your message to answer";
/// The row that stands in for a held dialog Claude does not paint.
const HELD_NOTICE: &str =
    "Claude has a question for you. It shows once you send or clear what you're typing.";
/// Composer hint after a turn the API failed.
const TRY_AGAIN_HINT: &str = "Send a message to try again";

pub(super) static RULES: [&RuleMeta; 8] = [
    &WORKSPACE_TRUST,
    &REMOTE_CONTROL,
    &PERMISSION,
    &RATE_LIMIT,
    &CHOICE,
    &LOGIN_REQUIRED,
    &API_RETRY,
    &SIGNATURE,
];

static WORKSPACE_TRUST: RuleMeta = RuleMeta {
    id: "claude.workspace_trust",
    version: 3,
    agent: Agent::ClaudeCode,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::NeedsInput,
        kinds: &[AttentionKind::WorkspaceTrust],
    },
    prompt: "Startup workspace-trust dialog (\"Yes, I trust this folder\" / \"No, exit\")",
    evidence: "Primary screen; an \"Enter to confirm\" footer (any case) within two blank rows \
               of the options, as the last content on the screen; and either exactly two numbered \
               options with the ❯ pointer on one, option 1 \"Yes, I trust…\", option 2 \"No…\", \
               or (2.1.346 and later) exactly two adjacent unnumbered, aligned options \"No, exit\" \
               and \"Yes, I trust…\" in either order with the ❯ pointer on one, under an \
               \"Accessing workspace:\" or (@3, 2.1.353) \"Trust this folder?\" heading in the same \
               dialog.",
    languages: EN,
    known_gaps: &[
        "Older trust dialogs (\"Do you trust the files in this folder?\" with \"Yes, proceed\") are not matched.",
        "The first captured fixture did not record the Claude Code version; the unnumbered dialog is captured from 2.1.346 and 2.1.353.",
    ],
};

static REMOTE_CONTROL: RuleMeta = RuleMeta {
    id: "claude.remote_control",
    version: 2,
    agent: Agent::ClaudeCode,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::NeedsInput,
        kinds: &[AttentionKind::Confirmation],
    },
    prompt: "Remote Control confirmation: the /remote-control dialog (\"Enable Remote Control\" / \"Never mind\"), or the question asked before it turns on by default (\"Turn on remote control?\", \"Keep remote control on?\")",
    evidence: "(@2, 2.1.353) Exactly two numbered options with the ❯ pointer on one, option 1 \"Enable \
               Remote Control…\", option 2 \"Never mind…\", under a \"Remote Control\" heading in the same \
               dialog, and an \"Enter to confirm\" footer (any case) within two blank rows as the last \
               content on the screen. Or a row reading exactly \"Turn on remote control?\" or \"Keep remote control on?\", within \
               twelve rows above a ❯ pointer row and under no rule line in between; an \"Esc to …\" \
               or \"Enter to …\" footer below the pointer as the last content on the screen. The \
               options may be numbered or not.",
    languages: EN,
    known_gaps: &[
        "The default-on question (\"Turn on remote control?\", \"Keep remote control on?\") has no live capture: the headings are strings of the 2.1.353 binary; the option and footer layout is assumed from its other dialogs. Claude asks it only where its auto-connect default is on.",
    ],
};

static PERMISSION: RuleMeta = RuleMeta {
    id: "claude.permission",
    version: 2,
    agent: Agent::ClaudeCode,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::NeedsInput,
        kinds: &[AttentionKind::Permission],
    },
    prompt:
        "Tool permission dialog (\"Do you want to proceed?\", \"Do you want to make this edit…?\")",
    evidence: "A \"Do you want to …?\" question row directly above (at most one blank row) \
               a numbered option list with the ❯ pointer on one option, option 1 \"Yes…\", \
               last option \"No…\"; an \"Esc to cancel\" footer within two blank rows; the footer \
               is the last content on the screen (primary or alternate). (@2) Or the same question \
               and options without any pointer, a \"Send or clear your message to answer\" footer, \
               and directly below it the composer frame holding a draft as the last content: the \
               dialog is held until the draft is sent or cleared.",
    languages: EN,
    known_gaps: &["Boxed pre-2.0 dialogs without a footer are not matched."],
};

static RATE_LIMIT: RuleMeta = RuleMeta {
    id: "claude.rate_limit",
    version: 2,
    agent: Agent::ClaudeCode,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::RateLimited,
        kinds: &[AttentionKind::RateLimit],
    },
    prompt: "Usage-limit wait: the limit options dialog, or a \"limit reached · resets <time>\" result above an idle composer",
    evidence: "Either a selection dialog (pointer, numbered siblings, \"Esc to cancel\"/\"Enter to confirm\" \
               footer as last content) whose heading names the limit; or a result row starting with ●, ⏺ or ∷ at \
               column 0 naming the limit and its reset, as the last transcript row above the composer \
               frame, which is the last content. The reset time is parsed when shown as a clock time.",
    languages: EN,
    known_gaps: &[
        "A reset shown with a date (\"resets Dec 16, 3pm\") is matched but retry_at is left empty.",
        "An API 429 retried automatically is reported by claude.api_retry as connection_problem.",
        "No live capture yet: fixtures are synthetic.",
    ],
};

static CHOICE: RuleMeta = RuleMeta {
    id: "claude.choice",
    version: 2,
    agent: Agent::ClaudeCode,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::NeedsInput,
        kinds: &[AttentionKind::Choice, AttentionKind::Confirmation],
    },
    prompt: "Any other selection dialog (AskUserQuestion, plan approval, first-run pickers); a Yes/No pair is a confirmation",
    evidence: "A numbered option list (descriptions allowed between options) with the ❯ pointer on \
               exactly one option; an \"Esc to cancel\", \"Enter to confirm\" or \"Enter to select\" footer \
               within two blank rows; the footer is the last content on the screen. (@2) Or the same \
               list without any pointer, held above a composer draft as in claude.permission; or the \
               row \"Claude has a question for you. It shows once you send or clear what you're \
               typing.\" directly above a composer frame holding a draft.",
    languages: EN,
    known_gaps: &[
        "Plan approval is reported as choice, not plan_approval.",
        "Unnumbered pickers (checkbox lists without 1., 2.) are not matched, nor is a multi-select question while the pointer is on its Submit row.",
    ],
};

static LOGIN_REQUIRED: RuleMeta = RuleMeta {
    id: "claude.login_required",
    version: 2,
    agent: Agent::ClaudeCode,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::SignInRequired,
        kinds: &[AttentionKind::SignIn],
    },
    prompt: "Turn ended with \"Login expired · Please run /login\" (or invalid API key / not logged in)",
    evidence: "A result row starting with ● or ⏺ at column 0 that ends in \"run /login\" and names a login \
               failure, or (@2) a notice row starting with ∷ that begins \"Please run /login\", as the \
               last transcript row (an elapsed-time row may follow) directly above the empty composer \
               frame (its \"Once fixed, send a message\" hint counts as empty), which is the last \
               content on the screen.",
    languages: EN,
    known_gaps: &[
        "The /login method picker is reported by claude.choice, not as sign-in.",
        "An assistant reply consisting of exactly the login result line would be indistinguishable.",
    ],
};

static API_RETRY: RuleMeta = RuleMeta {
    id: "claude.api_retry",
    version: 3,
    agent: Agent::ClaudeCode,
    purpose: RulePurpose::Blocker {
        category: AttentionCategory::ConnectionProblem,
        kinds: &[AttentionKind::Retrying, AttentionKind::RetriesExhausted],
    },
    prompt: "API error retry countdown (\"API Error … · Retrying in N seconds… (attempt X/Y)\"); the final attempt is retries exhausted",
    evidence: "A ⎿ status row reading \"Retrying in … (attempt X/Y)\" directly under the live activity \
               row (spinner glyph and \"esc to interrupt\"), as the last transcript rows above the empty \
               composer frame, which is the last content on the screen. The countdown is parsed. \
               (@2) X ≥ Y, the final attempt, is reported as retries exhausted. (@3, 2.1.353) Or the \
               live activity row itself reading \"… · retrying in N · attempt X/Y\", wrapped or not, \
               above an empty composer whose footer says \"esc to interrupt\"; or, once Claude gave up, \
               a \"∷ API Error…\" row above a composer showing \"Send a message to try again\", reported \
               as retries exhausted.",
    languages: EN,
    known_gaps: &[
        "The ⎿ form predates 2.1.353 and has only synthetic fixtures.",
        "An API error Claude does not retry leaves the same give-up screen and is reported the same way.",
    ],
};

static SIGNATURE: RuleMeta = RuleMeta {
    id: "claude.signature",
    version: 1,
    agent: Agent::ClaudeCode,
    purpose: RulePurpose::Signature,
    prompt: "The screen belongs to Claude Code",
    evidence: "The empty composer frame (rule, ❯, rule, indented footer) is the last content, or a \
               Claude Code blocker rule matches. The \"Claude Code vX\" banner supplies the version \
               but never establishes the agent on its own.",
    languages: EN,
    known_gaps: &[
        "A composer holding a draft is recognised only under a held dialog.",
        "The \"Try …\" suggestion in a new session's composer is read as a draft.",
    ],
};

pub(super) fn evaluate(screen: &Screen<'_>) -> Option<Finding> {
    workspace_trust(screen)
        .or_else(|| remote_control(screen))
        .or_else(|| permission(screen))
        .or_else(|| rate_limit_dialog(screen))
        .or_else(|| choice(screen))
        .or_else(|| held_dialog(screen))
        .or_else(|| login_required(screen))
        .or_else(|| rate_limit_result(screen))
        .or_else(|| api_retry(screen))
}

pub(super) fn signature(screen: &Screen<'_>) -> Option<Signature> {
    if composer_frame(screen).is_none() && evaluate(screen).is_none() {
        return None;
    }
    let version = screen
        .rows()
        .iter()
        .find_map(|row| after_ignore_case(row, "Claude Code v"))
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect::<String>()
        })
        .filter(|version| !version.is_empty());
    Some(SIGNATURE.signature(version))
}

fn footer_has(row: &str, markers: &[&str]) -> bool {
    markers
        .iter()
        .any(|marker| contains_ignore_case(row, marker))
}

fn dialog_finding(
    rule: &'static RuleMeta,
    dialog: &Dialog<'_>,
    top: usize,
    kind: AttentionKind,
    retry_at: Option<RetryAt>,
) -> Finding {
    rule.finding(kind, top..dialog.footer + 1, retry_at)
}

fn workspace_trust(screen: &Screen<'_>) -> Option<Finding> {
    if screen.alternate_screen() {
        return None;
    }
    let numbered = trailing_dialog(screen, POINTER, |row| {
        footer_has(row, &["Enter to confirm"])
    })
    .filter(|dialog| {
        let options = &dialog.options;
        options.labels.len() == 2
            && options.label_starts_with(0, "Yes, I trust")
            && options.label_starts_with(1, "No")
    });
    if let Some(dialog) = numbered {
        return Some(dialog_finding(
            &WORKSPACE_TRUST,
            &dialog,
            dialog.options.start,
            AttentionKind::WorkspaceTrust,
            None,
        ));
    }
    unnumbered_workspace_trust(screen)
}

/// The 2.1.346 dialog: `❯ No, exit` above `  Yes, I trust this folder` (or
/// the other way round), no numbers, a lowercase "enter to confirm" footer,
/// and a heading inside the dialog's top rule: "Accessing workspace:", or
/// "Trust this folder?" in 2.1.353.
fn unnumbered_workspace_trust(screen: &Screen<'_>) -> Option<Finding> {
    let rows = screen.rows();
    let footer = screen.last_content()?;
    if !footer_has(rows[footer].trim(), &["Enter to confirm"]) {
        return None;
    }
    let second = prev_content(rows, footer)?;
    if footer - second > 3 || second == 0 {
        return None;
    }
    let first = second - 1;
    let a = unnumbered_option(rows[first])?;
    let b = unnumbered_option(rows[second])?;
    let labels = [a.1, b.1];
    let aligned = a.0 == b.0;
    let one_pointer = a.2 != b.2;
    let yes_and_no = (starts_with_ignore_case(labels[0], "Yes, I trust")
        && starts_with_ignore_case(labels[1], "No"))
        || (starts_with_ignore_case(labels[0], "No")
            && starts_with_ignore_case(labels[1], "Yes, I trust"));
    let headed = rows_above(rows, first, 12).any(|(_, row)| {
        starts_with_ignore_case(row.trim(), "Accessing workspace:")
            || row.trim().eq_ignore_ascii_case("Trust this folder?")
    });
    (aligned && one_pointer && yes_and_no && headed)
        .then(|| WORKSPACE_TRUST.finding(AttentionKind::WorkspaceTrust, first..footer + 1, None))
}

/// One unnumbered option row: the label's column, the label, and whether the
/// ❯ pointer is on it.
fn unnumbered_option(row: &str) -> Option<(usize, &str, bool)> {
    let column = indent(row);
    let trimmed = row.trim_start();
    if let Some(rest) = trimmed.strip_prefix(POINTER) {
        let gap = indent(rest);
        let label = rest.trim();
        return (gap > 0 && !label.is_empty()).then_some((column + 1 + gap, label, true));
    }
    if trimmed.is_empty() || trimmed.starts_with(['❯', '›', '>']) {
        return None;
    }
    Some((column, trimmed.trim_end(), false))
}

/// The dialog `/remote-control` opens before it connects for the first time.
fn remote_control(screen: &Screen<'_>) -> Option<Finding> {
    let connect = trailing_dialog(screen, POINTER, |row| {
        footer_has(row, &["Enter to confirm"])
    })
    .filter(|dialog| {
        let options = &dialog.options;
        options.labels.len() == 2
            && options.label_starts_with(0, "Enable Remote Control")
            && options.label_starts_with(1, "Never mind")
    });
    let Some(dialog) = connect else {
        return remote_control_default(screen);
    };
    let (heading, _) = rows_above(screen.rows(), dialog.options.start, 12)
        .find(|(_, row)| row.trim().eq_ignore_ascii_case("Remote Control"))?;
    Some(dialog_finding(
        &REMOTE_CONTROL,
        &dialog,
        heading,
        AttentionKind::Confirmation,
        None,
    ))
}

/// "Turn on remote control?" and "Keep remote control on?". Anchored on the
/// exact heading, since the option layout has not been captured.
fn remote_control_default(screen: &Screen<'_>) -> Option<Finding> {
    let rows = screen.rows();
    let footer = screen.last_content()?;
    if !["Esc to ", "Enter to "]
        .iter()
        .any(|key| contains_ignore_case(rows[footer], key))
    {
        return None;
    }
    let (pointer, _) = rows_above(rows, footer, 12)
        .find(|(_, row)| unnumbered_option(row).is_some_and(|(_, _, selected)| selected))?;
    let (heading, _) = rows_above(rows, pointer, 12).find(|(_, row)| {
        ["Turn on remote control?", "Keep remote control on?"]
            .iter()
            .any(|heading| row.trim().eq_ignore_ascii_case(heading))
    })?;
    Some(REMOTE_CONTROL.finding(AttentionKind::Confirmation, heading..footer + 1, None))
}

fn permission(screen: &Screen<'_>) -> Option<Finding> {
    let dialog = trailing_dialog(screen, POINTER, |row| footer_has(row, &["Esc to cancel"]))?;
    let question = permission_question(screen.rows(), &dialog.options)?;
    Some(dialog_finding(
        &PERMISSION,
        &dialog,
        question,
        AttentionKind::Permission,
        None,
    ))
}

/// The "Do you want to …?" row directly above a Yes…/No… option list.
fn permission_question(rows: &[&str], options: &OptionList<'_>) -> Option<usize> {
    if !(options.label_starts_with(0, "Yes") && options.last_label_starts_with("No")) {
        return None;
    }
    let question = prev_content(rows, options.start)?;
    let text = rows[question].trim();
    (options.start - question <= 2
        && starts_with_ignore_case(text, "Do you want to")
        && text.ends_with('?'))
    .then_some(question)
}

/// A dialog held back by the draft in the composer below it, or the row that
/// stands in for one Claude does not paint.
fn held_dialog(screen: &Screen<'_>) -> Option<Finding> {
    let rows = screen.rows();
    let frame_top = drafted_composer_frame(screen)?;
    let footer = prev_content(rows, frame_top)?;
    if frame_top - footer > 2 {
        return None;
    }
    if rows[footer].trim_end() == HELD_NOTICE {
        return Some(CHOICE.finding(AttentionKind::Choice, footer..footer + 1, None));
    }
    if indent(rows[footer]) > 4 || !starts_with_ignore_case(rows[footer].trim(), HELD_FOOTER) {
        return None;
    }
    let last = prev_content(rows, footer)?;
    if footer - last > 3 {
        return None;
    }
    let options = unselected_option_list_ending_at(rows, last, POINTER)?;
    Some(match permission_question(rows, &options) {
        Some(question) => PERMISSION.finding(AttentionKind::Permission, question..footer + 1, None),
        None => CHOICE.finding(selection_kind(&options), options.start..footer + 1, None),
    })
}

fn rate_limit_dialog(screen: &Screen<'_>) -> Option<Finding> {
    let dialog = trailing_dialog(screen, POINTER, |row| {
        footer_has(row, &["Esc to cancel", "Enter to confirm"])
    })?;
    let (heading, _) =
        rows_above(screen.rows(), dialog.options.start, 8).find(|(_, row)| names_limit(row))?;
    let retry_at = reset_time(screen.rows()[heading]);
    Some(dialog_finding(
        &RATE_LIMIT,
        &dialog,
        heading,
        AttentionKind::RateLimit,
        retry_at,
    ))
}

fn rate_limit_result(screen: &Screen<'_>) -> Option<Finding> {
    let (row, end) = last_result_row(screen)?;
    let text = screen.rows()[row];
    (names_limit(text) && contains_ignore_case(text, "reset"))
        .then(|| RATE_LIMIT.finding(AttentionKind::RateLimit, row..end, reset_time(text)))
}

fn names_limit(row: &str) -> bool {
    ["hit your limit", "limit reached", "usage limit"]
        .iter()
        .any(|phrase| contains_ignore_case(row, phrase))
}

/// "resets 3pm (Europe/Berlin)", "will reset at 3:30pm".
fn reset_time(text: &str) -> Option<RetryAt> {
    let rest = after_ignore_case(text, "reset at ")
        .or_else(|| after_ignore_case(text, "resets at "))
        .or_else(|| after_ignore_case(text, "resets "))?;
    if starts_with_month(rest) {
        return None;
    }
    let (hour, minute, used) = clock_time(rest)?;
    let zone = rest[used..]
        .trim_start()
        .strip_prefix('(')
        .and_then(|zone| zone.split_once(')'))
        .map(|(zone, _)| zone.trim().to_owned())
        .filter(|zone| !zone.is_empty() && zone.contains('/'));
    Some(RetryAt::ClockTime { hour, minute, zone })
}

fn choice(screen: &Screen<'_>) -> Option<Finding> {
    let dialog = trailing_dialog(screen, POINTER, |row| {
        footer_has(
            row,
            &["Esc to cancel", "Enter to confirm", "Enter to select"],
        )
    })?;
    let kind = selection_kind(&dialog.options);
    Some(dialog_finding(
        &CHOICE,
        &dialog,
        dialog.options.start,
        kind,
        None,
    ))
}

/// A Yes/No pair is a confirmation, anything else a choice.
fn selection_kind(options: &OptionList<'_>) -> AttentionKind {
    if options.labels.len() == 2
        && options.label_starts_with(0, "Yes")
        && options.label_starts_with(1, "No")
    {
        AttentionKind::Confirmation
    } else {
        AttentionKind::Choice
    }
}

fn login_required(screen: &Screen<'_>) -> Option<Finding> {
    let (row, end) = last_result_row(screen)?;
    let text = screen.rows()[row].trim_end_matches(['.', ' ']);
    let names_login = [
        "login expired",
        "not logged in",
        "invalid api key",
        "oauth token",
        "authentication",
    ]
    .iter()
    .any(|phrase| contains_ignore_case(text, phrase));
    let notice = text
        .strip_prefix("∷ ")
        .is_some_and(|text| starts_with_ignore_case(text, "Please run /login"));
    (notice || (names_login && text.to_ascii_lowercase().ends_with("run /login")))
        .then(|| LOGIN_REQUIRED.finding(AttentionKind::SignIn, row..end, None))
}

fn api_retry(screen: &Screen<'_>) -> Option<Finding> {
    inline_retry(screen)
        .or_else(|| gave_up(screen))
        .or_else(|| nested_retry(screen))
}

/// The 2.1.353 countdown, in the activity row itself:
/// `✻ Connection refused … · retrying in 4s · attempt 4/10`, wrapped onto
/// indented rows on a narrow screen.
fn inline_retry(screen: &Screen<'_>) -> Option<Finding> {
    let frame_top = composer_frame(screen)?;
    let rows = screen.rows();
    if !contains_ignore_case(rows[screen.last_content()?], "esc to interrupt") {
        return None;
    }
    let last = transcript_tail(rows, frame_top)?;
    let (attempt, attempts) = trailing_attempt(rows[last])?;
    let first = (last.saturating_sub(3)..=last)
        .rev()
        .take_while(|&index| !is_blank(rows[index]))
        .find(|&index| after_glyph(rows[index]).is_some())?;
    if rows[first + 1..=last].iter().any(|row| indent(row) != 2) {
        return None;
    }
    let text = rows[first..=last]
        .iter()
        .map(|row| row.trim())
        .collect::<Vec<_>>()
        .join(" ");
    let wait = after_ignore_case(&text, "· retrying in ")?;
    if attempts > 0 && attempt >= attempts {
        return Some(API_RETRY.finding(AttentionKind::RetriesExhausted, first..last + 1, None));
    }
    let retry_at = duration_words(wait).map(|seconds| RetryAt::After { seconds });
    Some(API_RETRY.finding(AttentionKind::Retrying, first..last + 1, retry_at))
}

/// The error row Claude leaves once it stops retrying, above a composer that
/// offers to try again.
fn gave_up(screen: &Screen<'_>) -> Option<Finding> {
    let (row, end) = last_result_row(screen)?;
    let rows = screen.rows();
    let hint = (end..rows.len()).find(|&index| rows[index].starts_with(POINTER))?;
    (starts_with_ignore_case(rows[row], "∷ API Error")
        && rows[hint].trim_start_matches(POINTER).trim() == TRY_AGAIN_HINT)
        .then(|| API_RETRY.finding(AttentionKind::RetriesExhausted, row..end, None))
}

/// `· attempt X/Y` at the end of a row, as numbers.
fn trailing_attempt(row: &str) -> Option<(u32, u32)> {
    let (before, count) = row.trim_end().rsplit_once("attempt ")?;
    let before = before.trim_end();
    if !(before.is_empty() || before.ends_with('·')) {
        return None;
    }
    let (attempt, attempts) = count.split_once('/')?;
    Some((attempt.parse().ok()?, attempts.parse().ok()?))
}

/// The countdown before 2.1.353: a ⎿ row under the activity row.
fn nested_retry(screen: &Screen<'_>) -> Option<Finding> {
    let frame_top = composer_frame(screen)?;
    let rows = screen.rows();
    let last = transcript_tail(rows, frame_top)?;
    // The status cell may wrap: continuation rows are indented under ⎿.
    let status = (last.saturating_sub(3)..=last)
        .rev()
        .take_while(|&index| index == last || !is_blank(rows[index]))
        .find(|&index| rows[index].trim_start().starts_with('⎿'))?;
    // A status row that already closes its "(attempt X/Y)" did not wrap, so
    // nothing may follow it; a wrapped one continues on rows indented under ⎿
    // until the count closes.
    let mut closed = false;
    for (offset, row) in rows[status..=last].iter().enumerate() {
        let continuation = offset > 0;
        if closed || (continuation && (indent(row) < 5 || row.trim_start().starts_with('⎿'))) {
            return None;
        }
        closed = attempt_closed(row);
    }
    if !closed {
        return None;
    }
    let text = rows[status..=last]
        .iter()
        .map(|row| row.trim())
        .collect::<Vec<_>>()
        .join(" ");
    if !(contains_ignore_case(&text, "Retrying in") && contains_ignore_case(&text, "attempt")) {
        return None;
    }
    let activity = status.checked_sub(1)?;
    if !is_activity_row(rows[activity]) {
        return None;
    }
    // "(attempt 10/10)": the last retry is under way; none follows it.
    if attempt_count(&text).is_some_and(|(attempt, attempts)| attempts > 0 && attempt >= attempts) {
        return Some(API_RETRY.finding(AttentionKind::RetriesExhausted, activity..last + 1, None));
    }
    let retry_at = after_ignore_case(&text, "Retrying in ")
        .and_then(duration_words)
        .map(|seconds| RetryAt::After { seconds });
    Some(API_RETRY.finding(AttentionKind::Retrying, activity..last + 1, retry_at))
}

/// `(attempt X/Y)` as numbers.
fn attempt_count(text: &str) -> Option<(u32, u32)> {
    let rest = after_ignore_case(text, "(attempt ")?;
    let (count, _) = rest.split_once(')')?;
    let (attempt, attempts) = count.trim().split_once('/')?;
    Some((attempt.trim().parse().ok()?, attempts.trim().parse().ok()?))
}

/// The top border of the empty composer frame, when the frame and its footer
/// are the last content on the screen.
fn composer_frame(screen: &Screen<'_>) -> Option<usize> {
    let rows = screen.rows();
    let bottom = composer_bottom(screen)?;
    let composer = bottom.checked_sub(1)?;
    let top = bottom.checked_sub(2)?;
    (is_empty_composer("claude", rows[composer]) && is_rule_line(rows[top])).then_some(top)
}

/// The top border of a composer frame that holds a draft, one or more rows
/// long, when the frame and its footer are the last content on the screen.
fn drafted_composer_frame(screen: &Screen<'_>) -> Option<usize> {
    let rows = screen.rows();
    let bottom = composer_bottom(screen)?;
    let top = rows[..bottom].iter().rposition(|row| is_rule_line(row))?;
    let first = *rows[..bottom].get(top + 1)?;
    (first.starts_with(POINTER)
        && !is_empty_composer("claude", first)
        && rows[top + 2..bottom]
            .iter()
            .all(|row| is_blank(row) || indent(row) >= 2))
    .then_some(top)
}

/// The bottom border of the composer frame, when only its footer follows.
fn composer_bottom(screen: &Screen<'_>) -> Option<usize> {
    let rows = screen.rows();
    let last = screen.last_content()?;
    let bottom = (last.saturating_sub(2)..=last)
        .rev()
        .find(|&index| is_rule_line(rows[index]))?;
    rows[bottom + 1..=last]
        .iter()
        .all(|row| is_blank(row) || indent(row) >= 2)
        .then_some(bottom)
}

/// The last transcript row above the composer frame, skipping blank rows and
/// one right-aligned or ⚠ notice directly above the top border.
fn transcript_tail(rows: &[&str], frame_top: usize) -> Option<usize> {
    let mut row = prev_content(rows, frame_top)?;
    let notice = indent(rows[row]) >= 8 || rows[row].starts_with("  ⚠ ");
    if row + 1 == frame_top && notice && row > 0 && is_blank(rows[row - 1]) {
        row = prev_content(rows, row)?;
    }
    Some(row)
}

/// The result row that ended the last turn (● or, on macOS, ⏺ for a reply; ∷
/// for Claude Code's own notice): the last transcript row, or the row above an
/// elapsed-time row ("✻ Churned for 0s"). Returns the row and the end of the
/// result's rows.
fn last_result_row(screen: &Screen<'_>) -> Option<(usize, usize)> {
    let frame_top = composer_frame(screen)?;
    let rows = screen.rows();
    let mut row = transcript_tail(rows, frame_top)?;
    let end = row + 1;
    if is_elapsed_row(rows[row]) {
        row = prev_content(rows, row)?;
    }
    ["● ", "⏺ ", "∷ "]
        .iter()
        .any(|mark| rows[row].starts_with(mark))
        .then_some((row, end))
}

/// A glyph, a space, then the rest of the row; the glyph is a spinner or
/// status mark, never a letter, digit, bullet or tree mark.
fn after_glyph(row: &str) -> Option<&str> {
    let mut chars = row.chars();
    let glyph = chars.next()?;
    if glyph.is_alphanumeric()
        || glyph.is_whitespace()
        || matches!(glyph, '●' | '⏺' | '∷' | '⎿' | '❯' | '─')
    {
        return None;
    }
    chars.as_str().strip_prefix(' ')
}

/// Whether a row ends the "(attempt X/Y)" count of a retry status.
fn attempt_closed(row: &str) -> bool {
    after_ignore_case(row, "(attempt ").is_some_and(|rest| rest.contains(')'))
}

/// The live activity row, or a retry countdown in it or under it.
pub(super) fn is_status_row(row: &str) -> bool {
    let trimmed = row.trim_start();
    is_activity_row(trimmed)
        || is_spinner_row(trimmed)
        || trailing_attempt(trimmed).is_some()
        || after_glyph(trimmed).is_some_and(|rest| contains_ignore_case(rest, "· retrying in "))
        || (trimmed.starts_with('⎿') && contains_ignore_case(trimmed, "Retrying in"))
}

/// "✻ Churned for 0s", "✻ Worked for 1m 12s".
fn is_elapsed_row(row: &str) -> bool {
    after_glyph(row)
        .and_then(|rest| rest.split_once(" for "))
        .is_some_and(|(verb, duration)| {
            !verb.contains(' ') && duration.starts_with(|c: char| c.is_ascii_digit())
        })
}

/// "✻ Thinking… (esc to interrupt)", "✶ Pondering… (12s · ↓ 300 tokens · esc to interrupt)".
fn is_activity_row(row: &str) -> bool {
    after_glyph(row).is_some_and(|rest| contains_ignore_case(rest, "esc to interrupt"))
}

/// "✽ Concocting… (4s · ↓ 82 tokens)": the activity row since the interrupt
/// hint moved to the composer footer.
fn is_spinner_row(row: &str) -> bool {
    after_glyph(row)
        .and_then(|rest| rest.split_once("… ("))
        .is_some_and(|(_, detail)| detail.starts_with(|c: char| c.is_ascii_digit()))
}
