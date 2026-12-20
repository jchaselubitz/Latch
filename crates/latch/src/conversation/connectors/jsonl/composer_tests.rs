//! Claude's composer as 2.1.353 really paints it, recorded by
//! `scripts/capture-vt.py claude-composer-*` and replayed through the same
//! emulator and structured snapshot the kernel serves.
use super::screen::clear_claude_suggestion;
use super::*;
use crate::engine::ConversationScreen;
use latch_term::{Screen as _, Size, Terminal};

fn snapshot(bytes: &[u8], cols: u16, rows: u16) -> ConversationScreen {
    let mut terminal = Terminal::with_size(Size::new(cols, rows));
    terminal.advance(bytes);
    ConversationScreen::from_kernel(&latchd::render::json(&terminal.model())).unwrap()
}

fn recorded(case: &str) -> ConversationScreen {
    // scripts/qualify-agent.py points this at a new release's recordings.
    let root = std::env::var_os("LATCH_FIXTURE_ROOT").map_or_else(
        || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        std::path::PathBuf::from,
    );
    let dir = root
        .join("fixtures/conversation/claude/composer")
        .join(case);
    let meta: Value = serde_json::from_slice(&fs::read(dir.join("meta.json")).unwrap()).unwrap();
    let size = |axis: &str| u16::try_from(meta["size"][axis].as_u64().unwrap()).unwrap();
    snapshot(
        &fs::read(dir.join("input.bin")).unwrap(),
        size("cols"),
        size("rows"),
    )
}

/// The composer row's text, and whether the connector would type into it.
fn read(mut screen: ConversationScreen) -> (String, bool) {
    let painted = screen
        .lines
        .iter()
        .rfind(|line| line.starts_with('❯'))
        .cloned()
        .unwrap_or_default();
    clear_claude_suggestion(&mut screen);
    let is_empty = has_empty_composer("claude", &screen.lines.join("\n"));
    (painted, is_empty)
}

#[test]
fn a_recorded_suggestion_is_an_empty_composer() {
    for case in [
        "claude-composer-suggestion",
        "claude-composer-suggestion-native-cursor",
        "claude-composer-suggestion-narrow",
    ] {
        let (painted, is_empty) = read(recorded(case));
        assert!(painted.contains("Try \""), "{case}: {painted:?}");
        assert!(is_empty, "{case}: {painted:?}");
    }
}

#[test]
fn a_recorded_draft_of_the_same_words_is_not_empty() {
    for case in [
        "claude-composer-draft",
        // The cursor is where the suggestion leaves it; only the style differs.
        "claude-composer-draft-home",
        "claude-composer-draft-home-native-cursor",
    ] {
        let (painted, is_empty) = read(recorded(case));
        assert!(painted.contains("Try \""), "{case}: {painted:?}");
        assert!(!is_empty, "{case}: {painted:?}");
    }
}

#[test]
fn a_recorded_draft_that_starts_with_a_blank_line_is_not_empty() {
    let (painted, is_empty) = read(recorded("claude-composer-draft-blank-first-line"));
    assert_eq!(painted.trim_end(), "❯");
    assert!(!is_empty);
}

/// A 40-column screen with `composer` between its borders, then `park`.
fn painted(composer: &str, park: &str) -> ConversationScreen {
    let border = "─".repeat(40);
    let bytes = format!("{border}\r\n{composer}\r\n{border}\r\n  manual mode on{park}");
    snapshot(bytes.as_bytes(), 40, 8)
}

#[test]
fn an_ambiguous_composer_is_a_draft() {
    const HOME: &str = "\x1b[2;3H";
    let suggestion = "❯\u{a0}\x1b[7mT\x1b[27m\x1b[2mry \"fix lint errors\"\x1b[22m";
    assert!(read(painted(suggestion, HOME)).1);

    for (why, composer, park) in [
        (
            "the cursor has moved past typed text",
            suggestion,
            "\x1b[2;4H",
        ),
        ("the cursor is on another row", suggestion, "\x1b[4;3H"),
        (
            "only the first character is marked",
            "❯\u{a0}\x1b[7mT\x1b[27m",
            HOME,
        ),
        (
            "the first character is plain",
            "❯\u{a0}T\x1b[2mry this\x1b[22m",
            HOME,
        ),
        (
            "plain text follows the dim text",
            "❯\u{a0}\x1b[2mTry this\x1b[22m now",
            HOME,
        ),
        (
            "a second row follows",
            "❯\u{a0}\x1b[2mTry this\x1b[22m\r\n  now",
            HOME,
        ),
    ] {
        assert!(!read(painted(composer, park)).1, "{why}");
    }
}

#[test]
fn an_empty_prompt_in_scrollback_does_not_empty_a_draft() {
    assert!(!has_empty_composer("claude", "❯\nold output\n❯ draft"));
    assert!(has_empty_composer("claude", "❯ sent\nreply\n❯"));
}
