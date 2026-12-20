//! Unit tests for the structure readers and time parsers. The fixture-driven
//! suite is `crates/latch/tests/watchdog_rules.rs`.

use super::layout::{clock_time, duration_words, option_list_ending_at};
use super::*;
use crate::attention::contract::AttentionKind;

#[test]
fn clock_times_are_read_as_shown() {
    assert_eq!(clock_time("3pm (UTC)").map(|t| (t.0, t.1)), Some((15, 0)));
    assert_eq!(clock_time("3:30 pm").map(|t| (t.0, t.1)), Some((15, 30)));
    assert_eq!(clock_time("12am").map(|t| (t.0, t.1)), Some((0, 0)));
    assert_eq!(clock_time("12:05 PM.").map(|t| (t.0, t.1)), Some((12, 5)));
    assert_eq!(clock_time("15:00").map(|t| (t.0, t.1)), Some((15, 0)));
    assert_eq!(clock_time("3"), None, "a bare hour is ambiguous");
    assert_eq!(clock_time("3 apples"), None);
    assert_eq!(clock_time("13pm"), None);
}

#[test]
fn durations_are_summed() {
    assert_eq!(duration_words("4 seconds… (attempt 3/10)"), Some(4));
    assert_eq!(duration_words("1 second"), Some(1));
    assert_eq!(duration_words("2 hours 5 minutes."), Some(7_500));
    assert_eq!(duration_words("1 hour and 30 minutes"), Some(5_400));
    assert_eq!(duration_words("45m"), Some(2_700));
    assert_eq!(duration_words("soon"), None);
    assert_eq!(duration_words("5 apples"), None);
}

#[test]
fn an_option_list_needs_one_pointer_and_consecutive_numbers() {
    let rows = ["Question?", "❯ 1. Yes", "  2. No"];
    let list = option_list_ending_at(&rows, 2, '❯').expect("a list");
    assert_eq!(list.start, 1);
    assert_eq!(list.labels, ["Yes", "No"]);

    let no_pointer = ["  1. Yes", "  2. No"];
    assert!(option_list_ending_at(&no_pointer, 1, '❯').is_none());
    let two_pointers = ["❯ 1. Yes", "❯ 2. No"];
    assert!(option_list_ending_at(&two_pointers, 1, '❯').is_none());
    let gap = ["❯ 1. Yes", "  3. No"];
    assert!(option_list_ending_at(&gap, 1, '❯').is_none());
    let single = ["❯ 1. Yes"];
    assert!(option_list_ending_at(&single, 0, '❯').is_none());
    let described = [
        "❯ 1. Fast",
        "     Less thorough",
        "  2. Careful",
        "     Slower",
    ];
    assert_eq!(
        option_list_ending_at(&described, 3, '❯').map(|l| l.labels),
        Some(vec!["Fast", "Careful"])
    );
}

#[test]
fn text_alone_never_matches() {
    // Every rule's prompt text, one per row, with no structure around it.
    let rows = [
        "Yes, I trust this folder",
        "Do you want to proceed?",
        "Enter to confirm · Esc to cancel",
        "● Login expired · Please run /login",
        "API Error (Connection error.) · Retrying in 4 seconds… (attempt 3/10)",
        "You've hit your limit · resets 3pm",
        "Do you trust the contents of this directory?",
        "Would you like to run the following command?",
        "Finish signing in via your browser",
        "■ You've hit your usage limit. Try again in 2 hours.",
        "Reconnecting... 2/5 (esc to interrupt)",
        "Press enter to continue",
        "Update available · 0.177.3 → 0.177.4",
        "› 1. Update now",
        "enter continue · esc skip",
        "Trust this folder?",
        "› 1. Trust and continue",
        "■ stream disconnected: exceeded retry limit, last status: 503",
        "ERROR: Failed to start the session",
        "user@host:~/project$",
    ];
    for agent in Agent::ALL {
        let screen = Screen::new(rows, false);
        assert_eq!(evaluate(agent, &screen), None, "{agent:?}");
        assert_eq!(signature(agent, &screen), None, "{agent:?}");
        assert_eq!(exit_error(agent, &screen), None, "{agent:?}");
    }
}

#[test]
fn every_rule_id_is_unique_and_prefixed_by_its_agent() {
    let mut ids: Vec<&str> = rules().map(|rule| rule.id).collect();
    for rule in rules() {
        assert!(
            rule.id.starts_with(&format!("{}.", rule.agent.id())),
            "{}",
            rule.id
        );
        assert_eq!(rule.languages, ["en"]);
    }
    let count = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), count);
}

fn kind_of(agent: Agent, rows: &[&str], alternate_screen: bool) -> Option<AttentionKind> {
    evaluate(agent, &Screen::new(rows.iter().copied(), alternate_screen)).map(|o| o.kind)
}

#[test]
fn the_final_claude_retry_attempt_is_retries_exhausted_and_an_earlier_one_is_not() {
    let frame = "─".repeat(40);
    let screen = |attempt: &'static str| {
        vec![
            "❯ make the build pass".to_owned(),
            String::new(),
            "✻ Thinking… (esc to interrupt)".to_owned(),
            format!(
                "  ⎿  API Error (Connection error.) · Retrying in 4 seconds… (attempt {attempt})"
            ),
            String::new(),
            frame.clone(),
            "❯ ".to_owned(),
            frame.clone(),
            "  ? for shortcuts".to_owned(),
        ]
    };
    let kind = |attempt| {
        let rows = screen(attempt);
        kind_of(
            Agent::ClaudeCode,
            &rows.iter().map(String::as_str).collect::<Vec<_>>(),
            true,
        )
    };
    assert_eq!(kind("3/10"), Some(AttentionKind::Retrying));
    assert_eq!(kind("9/10"), Some(AttentionKind::Retrying));
    assert_eq!(kind("10/10"), Some(AttentionKind::RetriesExhausted));
}

#[test]
fn the_final_codex_stream_attempt_or_its_give_up_error_is_retries_exhausted() {
    let screen = |history: &[&'static str]| {
        let mut rows = vec!["› run the tests", ""];
        rows.extend_from_slice(history);
        rows.extend(["", "› Ask Codex to do anything", "", "  100% context left"]);
        rows
    };
    let status =
        |count: &'static str| screen(&[count, "  └ stream disconnected before completion"]);
    let kind = |rows: Vec<&str>| kind_of(Agent::Codex, &rows, false);
    assert_eq!(
        kind(status("• Reconnecting... 2/5 (12s • esc to interrupt)")),
        Some(AttentionKind::Retrying)
    );
    assert_eq!(
        kind(status("• Reconnecting... 5/5 (12s • esc to interrupt)")),
        Some(AttentionKind::RetriesExhausted)
    );
    assert_eq!(
        kind(screen(&[
            "■ stream disconnected before completion: exceeded retry limit, last status: 503",
        ])),
        Some(AttentionKind::RetriesExhausted)
    );
    assert_eq!(
        kind(screen(&[
            "■ stream disconnected before completion: exceeded retry limit, last status: 429",
            "  Too Many Requests",
        ])),
        Some(AttentionKind::RetriesExhausted)
    );
    // Any other error cell is an ordinary failed turn, not a give-up.
    assert_eq!(kind(screen(&["■ unexpected status 400 Bad Request"])), None);
}

#[test]
fn an_unnumbered_claude_trust_dialog_needs_one_of_its_two_headings() {
    let dialog = |heading: &'static str, footer: &'static str| {
        [
            heading,
            "",
            " /tmp/project",
            "",
            " Files here can run code without asking.",
            "",
            " ❯ No, exit",
            "   Yes, I trust this folder",
            "",
            footer,
        ]
    };
    let kind = |rows: &[&str], alternate| kind_of(Agent::ClaudeCode, rows, alternate);
    let footer = " enter to confirm · esc to cancel";
    for heading in [" Accessing workspace:", " Trust this folder?"] {
        let rows = dialog(heading, footer);
        assert_eq!(kind(&rows, false), Some(AttentionKind::WorkspaceTrust));
        assert_eq!(kind(&rows, true), None, "only the primary screen");
        let mut answered = rows.to_vec();
        answered.push("$ ls");
        assert_eq!(kind(&answered, false), None, "something follows it");
        assert_eq!(kind(&dialog(heading, " esc to cancel"), false), None);
    }
    for heading in [
        " Delete this folder?",
        " Trust this folder? Codex can read, edit, and run files here.",
        " He asked: Trust this folder?",
    ] {
        assert_eq!(kind(&dialog(heading, footer), false), None, "{heading}");
    }
}

#[test]
fn both_codex_trust_dialog_wordings_match_the_current_rule_version() {
    let old = [
        "> You are in /home/user/project",
        "",
        "  Do you trust the contents of this directory?",
        "",
        "› 1. Yes, continue",
        "  2. No, quit",
        "",
        "  Press enter to continue",
    ];
    let new = [
        "  Folder access",
        "  /tmp/project",
        "",
        "  Trust this folder? Codex can read, edit, and run files here.",
        "",
        "› 1. Trust and continue",
        "  2. Back to Agent Command Center",
        "",
        "  enter continue · esc back · ⌃c quit",
    ];
    for (rows, alternate_screen) in [(&old[..], false), (&new[..], true), (&new[..], false)] {
        let observation = evaluate(
            Agent::Codex,
            &Screen::new(rows.iter().copied(), alternate_screen),
        )
        .expect("a trust dialog");
        assert_eq!(observation.rule_id, "codex.project_trust");
        assert_eq!(observation.rule_version, 2);
        assert_eq!(observation.kind, AttentionKind::WorkspaceTrust);
    }
    // The @1 wording stays primary-screen only, as before.
    assert_eq!(kind_of(Agent::Codex, &old, true), None);
}

/// A Codex exit screen: history, the exit tail, then the shell prompt.
fn codex_exit(history: &[&'static str], tail: &[&'static str]) -> Vec<&'static str> {
    let mut rows = vec![
        "╭──────────────────────────────╮",
        "│ >_ OpenAI Codex (v0.177.3)   │",
        "╰──────────────────────────────╯",
        "",
        "› run the tests",
        "",
    ];
    rows.extend_from_slice(history);
    rows.extend_from_slice(tail);
    rows.push("user@host:~/project$");
    rows
}

fn exit_class(rows: &[&str]) -> Option<ExitClass> {
    let screen = Screen::new(rows.iter().copied(), false);
    assert_eq!(evaluate(Agent::Codex, &screen), None, "not a live screen");
    assert_eq!(signature(Agent::Codex, &screen), None, "not a live screen");
    assert_eq!(exit_error(Agent::ClaudeCode, &screen), None);
    exit_error(Agent::Codex, &screen).map(|observation| observation.class.expect("a class"))
}

const SUMMARY: [&str; 3] = [
    "",
    "Token usage: total=12,345 input=10,000 (+ 8,000 cached) output=2,345",
    "To continue this session, run codex resume 0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
];

#[test]
fn the_error_codex_ended_on_is_read_as_its_class() {
    let gave_up = ["■ stream disconnected before completion: exceeded retry limit, last status: 503 Service Unavailable"];
    assert_eq!(
        exit_class(&codex_exit(&gave_up, &SUMMARY)),
        Some(ExitClass::RetryLimit)
    );
    assert_eq!(
        exit_class(&codex_exit(&gave_up, &[""])),
        Some(ExitClass::RetryLimit)
    );
    assert_eq!(
        exit_class(&codex_exit(&gave_up, &[])),
        Some(ExitClass::RetryLimit)
    );
    let limit = [
        "■ You've hit your usage limit. Upgrade to Pro (https://example.invalid/pricing), or try",
        "  again in 2 hours 5 minutes.",
    ];
    assert_eq!(
        exit_class(&codex_exit(&limit, &SUMMARY)),
        Some(ExitClass::RateLimit)
    );
    let unauthorized = [
        "■ unexpected status 401 Unauthorized: Missing bearer or basic authentication in header",
    ];
    assert_eq!(
        exit_class(&codex_exit(&unauthorized, &SUMMARY)),
        Some(ExitClass::Auth)
    );
    let too_many = ["■ unexpected status 429 Too Many Requests: slow down"];
    assert_eq!(
        exit_class(&codex_exit(&too_many, &SUMMARY)),
        Some(ExitClass::RateLimit)
    );
    let server = ["■ unexpected status 500 Internal Server Error: upstream failed"];
    assert_eq!(
        exit_class(&codex_exit(&server, &SUMMARY)),
        Some(ExitClass::ApiError)
    );
    let fatal = [
        "• Working on it.",
        "",
        "ERROR: Failed to start the session: connection refused",
    ];
    assert_eq!(exit_class(&codex_exit(&fatal, &[])), Some(ExitClass::Fatal));
}

#[test]
fn no_exit_error_without_the_structure_of_one() {
    // An interrupted turn is an error cell without an error class.
    let interrupted = ["■ Conversation interrupted - tell the model what to do differently."];
    assert_eq!(exit_class(&codex_exit(&interrupted, &SUMMARY)), None);
    // Quoted inside an assistant cell.
    let quoted = [
        "• It looks like this:",
        "    ■ stream disconnected: exceeded retry limit, last status: 503",
    ];
    assert_eq!(exit_class(&codex_exit(&quoted, &SUMMARY)), None);
    // Stale: a later turn succeeded before Codex ended.
    let stale = [
        "■ stream disconnected: exceeded retry limit, last status: 503",
        "",
        "› try again",
        "",
        "• Done: the tests pass.",
    ];
    assert_eq!(exit_class(&codex_exit(&stale, &SUMMARY)), None);
    // Printed by a command: no blank row between it and the command line.
    let cat = [
        "user@host:~/project$ cat log.txt",
        "■ stream disconnected: exceeded retry limit, last status: 503",
        "user@host:~/project$",
    ];
    assert_eq!(exit_class(&cat), None);
    let cat_fatal = [
        "user@host:~/project$ cat log.txt",
        "ERROR: Failed to start the session",
        "user@host:~/project$",
    ];
    assert_eq!(exit_class(&cat_fatal), None);
    // Output after the error that is not Codex's exit summary.
    let gave_up = ["■ stream disconnected: exceeded retry limit, last status: 503"];
    let mut later = codex_exit(&gave_up, &SUMMARY);
    later.insert(later.len() - 1, "user@host:~/project$ ls");
    assert_eq!(exit_class(&later), None);
    // The prompt not drawn yet: the last row is Codex's own.
    let mut unsettled = codex_exit(&gave_up, &SUMMARY);
    unsettled.pop();
    assert_eq!(exit_class(&unsettled), None);
    // The same screen on the alternate screen is not a shell.
    let rows = codex_exit(&gave_up, &SUMMARY);
    assert_eq!(
        exit_error(Agent::Codex, &Screen::new(rows.iter().copied(), true)),
        None
    );
}

fn held_screen(draft: &[&'static str]) -> Vec<&'static str> {
    const RULE: &str = "────────────────────────────────────────";
    let mut rows = vec![
        RULE,
        " Bash command",
        "",
        " Do you want to proceed?",
        "   1. Yes",
        "   2. No",
        "",
        " Send or clear your message to answer · ctrl+s to stash",
        "",
        RULE,
    ];
    rows.extend(draft);
    rows.extend([RULE, "  ⏸ manual mode on"]);
    rows
}

#[test]
fn a_dialog_held_by_a_draft_is_found_only_while_the_draft_is_there() {
    let kind = |rows: &[&str]| kind_of(Agent::ClaudeCode, rows, true);
    let permission = Some(AttentionKind::Permission);
    assert_eq!(kind(&held_screen(&["❯ a draft"])), permission);
    let long = held_screen(&["❯ a draft that", "  goes on", "", "  and on"]);
    assert_eq!(kind(&long), permission);
    assert_eq!(kind(&held_screen(&["❯ "])), None, "nothing holds it");

    // A pointer on an option is a live dialog, which has no composer below.
    let mut pointed = held_screen(&["❯ a draft"]);
    pointed[4] = " ❯ 1. Yes";
    assert_eq!(kind(&pointed), None);
    // Newer output between the dialog and the composer.
    let mut stale = held_screen(&["❯ a draft"]);
    stale[8] = "⏺ Done.";
    assert_eq!(kind(&stale), None);
}

#[test]
fn claude_status_rows_are_recognised_with_and_without_the_interrupt_hint() {
    for row in [
        "✻ Thinking… (1s · esc to interrupt)",
        "✽ Concocting… (4s · ↓ 82 tokens)",
        "✻ 401 Invalid bearer token · retrying in 4s · attempt 4/10",
        "✻ Connection refused (ECONNREFUSED) · retrying in 25s ·",
        "  attempt 8/10",
    ] {
        assert!(is_status_row(Agent::ClaudeCode, row), "{row}");
    }
    for row in [
        "⏺ Reading files… (3 so far)",
        "● Reading files",
        "  Second attempt 2/3",
        "∷ API Error: Connection refused",
    ] {
        assert!(!is_status_row(Agent::ClaudeCode, row), "{row}");
    }
}

#[test]
fn the_remote_control_question_is_found_numbered_or_not() {
    let screen = |heading: &'static str, yes: &'static str, no: &'static str| {
        vec![
            "────────────────────────────────",
            heading,
            "",
            yes,
            no,
            "",
            " enter to confirm · esc to cancel",
        ]
    };
    let found = |rows: Vec<&str>| {
        evaluate(Agent::ClaudeCode, &Screen::new(rows, true)).map(|found| found.rule_id)
    };
    let rule = Some("claude.remote_control");
    assert_eq!(
        found(screen(
            " Turn on remote control?",
            " ❯ 1. Yes",
            "   2. Never mind"
        )),
        rule
    );
    assert_eq!(
        found(screen(" Keep remote control on?", "   Yes", " ❯ Keep off")),
        rule
    );
    assert_eq!(
        found(screen(" About remote control", "   Yes", " ❯ Keep off")),
        None
    );
}

/// The 80-column rows of the live 2.1.353 dialog, where a description wraps.
#[test]
fn the_remote_control_connect_dialog_is_a_confirmation() {
    let rows = vec![
        "❯ /remote-control",
        "",
        "────────────────────────────────",
        "  Remote Control",
        "",
        "  The session keeps running on this machine. Use your other devices as a",
        "  remote control. Disconnect anytime with /remote-control.",
        "",
        "  ❯ 1. Enable Remote Control  Opens a secure connection to claude.ai.",
        "    2. Never mind             You can always enable it later with",
        "                              /remote-control.",
        "",
        "  enter to confirm · esc to cancel",
    ];
    let found = |rows: Vec<&str>| {
        evaluate(Agent::ClaudeCode, &Screen::new(rows, true))
            .map(|found| (found.rule_id, found.kind))
    };
    assert_eq!(
        found(rows.clone()),
        Some(("claude.remote_control", AttentionKind::Confirmation))
    );
    // Newer output below it: the dialog is history.
    let mut answered = rows;
    answered.push("● Remote Control is on.");
    assert_eq!(found(answered), None);
}
