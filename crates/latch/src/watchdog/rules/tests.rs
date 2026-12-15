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
    ];
    for agent in Agent::ALL {
        let screen = Screen::new(rows, false);
        assert_eq!(evaluate(agent, &screen), None, "{agent:?}");
        assert_eq!(signature(agent, &screen), None, "{agent:?}");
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
