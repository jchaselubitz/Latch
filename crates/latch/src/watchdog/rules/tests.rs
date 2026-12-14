//! Unit tests for the structure readers and time parsers. The fixture-driven
//! suite is `crates/latch/tests/watchdog_rules.rs`.

use super::layout::{clock_time, duration_words, option_list_ending_at};
use super::*;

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
