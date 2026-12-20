//! The watchdog screen rules against the VT fixture corpus.
//!
//! Every case in `fixtures/vt/` carries a `watchdog` block in its meta.json
//! stating which agent's screen it is, which rule it exercises, whether it is
//! a captured or a synthetic (hand-authored) screen, and the observation the
//! rules must produce for it. The bytes are replayed through the real
//! emulator, `latch_term::Terminal`, exactly as latchd renders a session.
//!
//! Exit rules (`RulePurpose::ExitError`) read the shell screen an agent left
//! behind, and the runtime reads it with them only after an agent it
//! identified left the foreground. They are therefore checked against every
//! screen an agent drew and against their own fixture matrix (whose shell-cat
//! negative must not match either), but not against the other plain-shell
//! screens: a shell session no agent ran in is never read by them.
//!
//! This suite also generates `docs/WATCHDOG_COVERAGE.md`. To regenerate it
//! after changing a rule or a fixture:
//!
//! ```text
//! LATCH_UPDATE_WATCHDOG_COVERAGE=1 cargo test -p latch --test watchdog_rules
//! ```

#[path = "../../latch-term/tests/support/mod.rs"]
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use latch::watchdog::rules::{
    evaluate, evaluate_detailed, exit_error, exit_error_detailed, rule, rules, signature, Agent,
    Cursor, RulePurpose, Screen,
};
use latch_term::{Screen as _, ScreenModel};
use proptest::prelude::*;
use serde_json::Value;
use support::Case;

const SIZES: [(u16, u16); 3] = [(80, 24), (100, 30), (200, 50)];
const RULE_NEGATIVES: [&str; 3] = ["quoted", "shell-cat", "stale"];
const SHARED_NEGATIVES: [&str; 4] = ["idle-shell", "quiet-build", "spinner", "pager"];

struct Fixture {
    case: Case,
    /// The agent whose screen this is; `None` for a plain shell.
    agent: Option<Agent>,
    agent_version: Option<String>,
    synthetic: bool,
    rule: Option<String>,
    variant: String,
    expect: Value,
    signature: bool,
}

impl Fixture {
    /// Whether this fixture exercises an exit rule.
    fn of_exit_rule(&self) -> bool {
        self.rule
            .as_deref()
            .and_then(rule)
            .is_some_and(|rule| matches!(rule.purpose, RulePurpose::ExitError { .. }))
    }
}

fn vt_dir() -> PathBuf {
    support::repo_root().join("fixtures/vt")
}

fn fixtures() -> Vec<Fixture> {
    support::cases()
        .into_iter()
        .map(|case| {
            let meta: Value = serde_json::from_slice(
                &fs::read(vt_dir().join(&case.name).join("meta.json")).expect("meta.json"),
            )
            .expect("meta.json is JSON");
            let block = meta.get("watchdog").unwrap_or_else(|| {
                panic!(
                    "{}: meta.json has no watchdog block; every VT case states what the \
                     screen rules must make of it",
                    case.name
                )
            });
            let agent = block["agent"].as_str().map(|id| {
                Agent::from_id(id).unwrap_or_else(|| panic!("{}: unknown agent {id}", case.name))
            });
            let synthetic = block["synthetic"]
                .as_bool()
                .unwrap_or_else(|| panic!("{}: watchdog.synthetic must be stated", case.name));
            assert_eq!(
                meta.get("synthetic")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                synthetic,
                "{}: the top-level synthetic flag must match the watchdog block",
                case.name
            );
            assert!(
                block.get("agent_version").is_some(),
                "{}: watchdog.agent_version must be stated (null when unknown)",
                case.name
            );
            Fixture {
                agent,
                agent_version: block["agent_version"].as_str().map(str::to_owned),
                synthetic,
                rule: block["rule"].as_str().map(str::to_owned),
                variant: block["variant"]
                    .as_str()
                    .expect("watchdog.variant")
                    .to_owned(),
                expect: block["expect"].clone(),
                signature: block["signature"].as_bool().expect("watchdog.signature"),
                case,
            }
        })
        .collect()
}

struct Rendered {
    rows: Vec<String>,
    alternate_screen: bool,
    cursor: Cursor,
}

impl Rendered {
    fn of(model: &ScreenModel) -> Self {
        Self {
            rows: (0..model.size.rows)
                .map(|row| model.row_text(row))
                .collect(),
            alternate_screen: model.alternate_screen,
            cursor: Cursor {
                row: model.cursor.row,
                col: model.cursor.col,
                visible: model.cursor.visible,
            },
        }
    }

    fn screen(&self) -> Screen<'_> {
        Screen::new(self.rows.iter().map(String::as_str), self.alternate_screen)
            .with_cursor(self.cursor)
    }
}

fn render(case: &Case, chunk: usize) -> Rendered {
    Rendered::of(&case.play_chunked(chunk).model())
}

/// What the rules say about one screen, for one agent.
#[derive(Debug, PartialEq)]
struct Verdict {
    agent: Agent,
    /// The blocker rules' observation.
    live: Value,
    /// The exit rule's observation.
    exit: Value,
    signed: bool,
}

/// Everything the rules say about one screen, for every agent.
fn verdicts(rendered: &Rendered) -> Vec<Verdict> {
    let screen = rendered.screen();
    Agent::ALL
        .into_iter()
        .map(|agent| Verdict {
            agent,
            live: serde_json::to_value(evaluate(agent, &screen)).unwrap(),
            exit: serde_json::to_value(exit_error(agent, &screen)).unwrap(),
            signed: signature(agent, &screen).is_some(),
        })
        .collect()
}

#[test]
fn every_fixture_gets_the_observation_it_states() {
    let mut failures = Vec::new();
    for fixture in fixtures() {
        let rendered = render(&fixture.case, usize::MAX);
        let exit_fixture = fixture.of_exit_rule();
        for Verdict {
            agent,
            live,
            exit,
            signed,
        } in verdicts(&rendered)
        {
            let own = fixture.agent == Some(agent);
            let want = |exit_rule: bool| {
                if own && exit_rule == exit_fixture {
                    fixture.expect.clone()
                } else {
                    Value::Null
                }
            };
            let mut checks = vec![("blocker", live, want(false))];
            // An exit rule reads only a screen an agent left behind.
            if fixture.agent.is_some() || exit_fixture {
                checks.push(("exit", exit, want(true)));
            }
            for (which, observation, want) in checks {
                if observation != want {
                    failures.push(format!(
                        "{} as {agent:?} ({which} rules): expected {want}, got {observation}\n{}",
                        fixture.case.name,
                        rendered.rows.join("\n")
                    ));
                }
            }
            if signed != (own && fixture.signature) {
                failures.push(format!(
                    "{} as {agent:?}: signature expected {}, got {signed}",
                    fixture.case.name,
                    own && fixture.signature
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// Writes every screen as text, with what its own agent's rules say about it,
/// to the file `LATCH_SCREEN_REPORT` names. `scripts/qualify-agent.py` compares
/// two of these to show how a new agent release draws a prompt differently.
#[test]
fn screens_are_reported_on_request() {
    let Some(path) = std::env::var_os("LATCH_SCREEN_REPORT") else {
        return;
    };
    let mut report = serde_json::Map::new();
    for fixture in fixtures() {
        let rendered = render(&fixture.case, usize::MAX);
        let own = verdicts(&rendered)
            .into_iter()
            .find(|verdict| fixture.agent == Some(verdict.agent));
        let exit = fixture.of_exit_rule();
        report.insert(
            fixture.case.name.clone(),
            serde_json::json!({
                "rows": rendered.rows,
                "expected": fixture.expect,
                "observed": own.as_ref().map(|v| if exit { &v.exit } else { &v.live }),
                "signature_expected": fixture.signature,
                "signature_observed": own.as_ref().is_some_and(|v| v.signed),
            }),
        );
    }
    let composer = support::repo_root().join("fixtures/conversation/claude/composer");
    for entry in fs::read_dir(composer).expect("composer fixtures") {
        let case = support::load_case(&entry.expect("readable dir entry").path());
        let rows = render(&case, usize::MAX).rows;
        report.insert(case.name, serde_json::json!({ "rows": rows }));
    }
    fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).expect("write screen report");
}

#[test]
fn verdicts_do_not_depend_on_chunk_boundaries() {
    for fixture in fixtures() {
        let whole = verdicts(&render(&fixture.case, usize::MAX));
        for chunk in [1, 7, 64] {
            assert_eq!(
                verdicts(&render(&fixture.case, chunk)),
                whole,
                "{}: fed in {chunk}-byte chunks",
                fixture.case.name
            );
        }
    }
}

#[test]
fn every_rule_has_its_fixture_matrix() {
    let fixtures = fixtures();
    let mut missing = Vec::new();
    for rule in rules() {
        let mine: Vec<&Fixture> = fixtures
            .iter()
            .filter(|fixture| fixture.rule.as_deref() == Some(rule.id))
            .collect();
        match rule.purpose {
            RulePurpose::Signature => {
                let signed = fixtures
                    .iter()
                    .any(|f| f.agent == Some(rule.agent) && f.signature && !f.synthetic);
                if !signed {
                    missing.push(format!("{}: no captured screen confirms it", rule.id));
                }
            }
            RulePurpose::Blocker { .. } | RulePurpose::ExitError { .. } => {
                for (cols, rows) in SIZES {
                    let found = mine.iter().any(|f| {
                        f.variant == "positive"
                            && f.case.size.cols == cols
                            && f.case.size.rows == rows
                    });
                    if !found {
                        missing.push(format!("{}: no positive at {cols}x{rows}", rule.id));
                    }
                }
                for variant in RULE_NEGATIVES {
                    if !mine.iter().any(|f| f.variant == variant) {
                        missing.push(format!("{}: no {variant} negative", rule.id));
                    }
                }
                for variant in SHARED_NEGATIVES {
                    let found = fixtures.iter().any(|f| {
                        f.variant == variant && f.agent.is_none_or(|agent| agent == rule.agent)
                    });
                    if !found {
                        missing.push(format!("{}: no shared {variant} negative", rule.id));
                    }
                }
            }
        }
        for fixture in &mine {
            let positive = fixture.variant == "positive";
            assert_eq!(
                fixture.expect.is_null(),
                !positive,
                "{}: only a positive states an observation",
                fixture.case.name
            );
            if positive {
                assert_eq!(fixture.expect["rule_id"], rule.id, "{}", fixture.case.name);
            }
        }
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}

/// A positive, rendered: name, agent, rows, alternate screen, the row where
/// its prompt ends, and whether it is an exit rule's.
type Positive = (String, Agent, Vec<String>, bool, usize, bool);

fn evaluate_as(agent: Agent, screen: &Screen<'_>, exit: bool) -> Option<serde_json::Value> {
    let observation = if exit {
        exit_error(agent, screen)
    } else {
        evaluate(agent, screen)
    };
    observation.map(|observation| serde_json::to_value(observation).unwrap())
}

/// The positives, rendered, with where each prompt ends.
fn positives() -> Vec<Positive> {
    fixtures()
        .into_iter()
        .filter(|fixture| fixture.variant == "positive")
        .map(|fixture| {
            let agent = fixture.agent.expect("a positive names its agent");
            let rendered = render(&fixture.case, usize::MAX);
            let exit = fixture.of_exit_rule();
            let finding = if exit {
                exit_error_detailed(agent, &rendered.screen())
            } else {
                evaluate_detailed(agent, &rendered.screen())
            }
            .unwrap_or_else(|| panic!("{}: positive does not match", fixture.case.name));
            (
                fixture.case.name,
                agent,
                rendered.rows,
                rendered.alternate_screen,
                finding.dialog_rows.end,
                exit,
            )
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// No rule matches once anything follows the prompt's own rows: a prompt
    /// is only live while it is the last thing the agent drew.
    #[test]
    fn no_rule_matches_when_the_prompt_is_followed_by_content(
        pick in any::<prop::sample::Index>(),
        row in "[ -~─│●❯›■⎿✻•·…]{0,24}[!-~─│●❯›■⎿✻•·…][ -~─│●❯›■⎿✻•·…]{0,60}",
    ) {
        let positives = positives_cached();
        let (name, agent, rows, alternate_screen, end, exit) =
            &positives[pick.index(positives.len())];
        let mut rows = rows.clone();
        rows.insert(*end, row.clone());
        // Keep the screen size: drop a blank bottom row, else scroll the top.
        if rows.last().is_some_and(|last| last.trim().is_empty()) {
            rows.pop();
        } else {
            rows.remove(0);
        }
        let screen = Screen::new(rows.iter().map(String::as_str), *alternate_screen);
        prop_assert_eq!(
            evaluate_as(*agent, &screen, *exit),
            None,
            "{} followed by {:?}",
            name,
            row
        );
    }
}

fn positives_cached() -> &'static [Positive] {
    static CACHE: std::sync::OnceLock<Vec<Positive>> = std::sync::OnceLock::new();
    CACHE.get_or_init(positives)
}

/// One evaluation of every rule (both agents' blocker rules and signatures)
/// on a 200x50 screen stays under a millisecond. The median of many runs is
/// measured so a scheduler hiccup cannot fail it, in debug builds too.
#[test]
fn a_full_evaluation_of_a_200x50_screen_takes_under_a_millisecond() {
    let screens: Vec<Rendered> = fixtures()
        .iter()
        .filter(|fixture| fixture.case.size.cols == 200 && fixture.case.size.rows == 50)
        .map(|fixture| render(&fixture.case, usize::MAX))
        .collect();
    assert!(!screens.is_empty(), "no 200x50 fixtures");
    for rendered in &screens {
        let mut samples = Vec::with_capacity(201);
        for _ in 0..201 {
            let started = Instant::now();
            let screen = rendered.screen();
            for agent in Agent::ALL {
                std::hint::black_box(evaluate(agent, &screen));
                std::hint::black_box(signature(agent, &screen));
            }
            samples.push(started.elapsed());
        }
        samples.sort();
        let median = samples[samples.len() / 2];
        assert!(
            median < Duration::from_millis(1),
            "full evaluation took {median:?} (median of 201)"
        );
    }
}

// --- Coverage document ---------------------------------------------------------

fn fixture_line(fixture: &Fixture) -> String {
    let source = if fixture.synthetic {
        "synthetic".to_owned()
    } else if fixture.agent.is_none() {
        "captured".to_owned()
    } else {
        format!(
            "captured, {}",
            fixture
                .agent_version
                .as_deref()
                .map_or("version not recorded".to_owned(), |v| format!("v{v}"))
        )
    };
    format!(
        "`{}` ({}x{}, {})",
        fixture.case.name, fixture.case.size.cols, fixture.case.size.rows, source
    )
}

fn snake(value: impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn coverage_markdown(fixtures: &[Fixture]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Watchdog screen-rule coverage\n");
    let _ = writeln!(
        out,
        "Generated from the rule metadata in `crates/latch/src/watchdog/rules/` and the \
         `watchdog` blocks of `fixtures/vt/*/meta.json` by `crates/latch/tests/watchdog_rules.rs`. \
         Do not edit by hand; regenerate with\n\n\
         ```sh\nLATCH_UPDATE_WATCHDOG_COVERAGE=1 cargo test -p latch --test watchdog_rules\n```\n"
    );
    let _ = writeln!(
        out,
        "**Languages: English only** (decision D10). A rule matches only the English UI of its \
         agent; a session whose agent runs in another language, or at a version no captured \
         fixture covers, must be reported with `limited` coverage.\n\n\
         A **captured** fixture is raw PTY output recorded from the live agent \
         (`scripts/capture-vt.py`). A **synthetic** fixture is a hand-authored screen \
         (`scripts/synth-watchdog-vt.py`) modeled on recorded layouts; it proves the rule's \
         logic, not that the agent still draws that prompt that way. Only captured fixtures \
         count as covered versions.\n"
    );

    let _ = writeln!(out, "## Summary\n");
    let _ = writeln!(
        out,
        "| Rule | Agent | Category | Kinds | Versions covered by captured fixtures | Positives (captured / synthetic) | Negatives |"
    );
    let _ = writeln!(out, "| --- | --- | --- | --- | --- | --- | --- |");
    let mut uncaptured = Vec::new();
    for rule in rules() {
        let mine: Vec<&Fixture> = fixtures
            .iter()
            .filter(|f| f.rule.as_deref() == Some(rule.id))
            .collect();
        let (category, kinds) = match rule.purpose {
            RulePurpose::Blocker { category, kinds } => (
                format!("`{}`", snake(category)),
                kinds
                    .iter()
                    .map(|kind| format!("`{}`", snake(kind)))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            RulePurpose::Signature => ("signature".to_owned(), "—".to_owned()),
            RulePurpose::ExitError { outcomes } => {
                let mut categories: Vec<String> = Vec::new();
                for (category, _) in outcomes {
                    let category = format!("`{}`", snake(category));
                    if !categories.contains(&category) {
                        categories.push(category);
                    }
                }
                (
                    format!("exit: {}", categories.join(", ")),
                    outcomes
                        .iter()
                        .map(|(_, kind)| format!("`{}`", snake(kind)))
                        .collect::<Vec<_>>()
                        .join(", "),
                )
            }
        };
        let positives: Vec<&&Fixture> = mine.iter().filter(|f| f.variant == "positive").collect();
        let captured: Vec<&&&Fixture> = positives.iter().filter(|f| !f.synthetic).collect();
        let versions: BTreeSet<String> = if matches!(rule.purpose, RulePurpose::Signature) {
            fixtures
                .iter()
                .filter(|f| f.agent == Some(rule.agent) && f.signature && !f.synthetic)
                .map(|f| {
                    f.agent_version
                        .clone()
                        .unwrap_or_else(|| "unrecorded".into())
                })
                .collect()
        } else {
            captured
                .iter()
                .map(|f| {
                    f.agent_version
                        .clone()
                        .unwrap_or_else(|| "unrecorded".into())
                })
                .collect()
        };
        let versions = if versions.is_empty() {
            "none (synthetic only)".to_owned()
        } else {
            versions.into_iter().collect::<Vec<_>>().join(", ")
        };
        if captured.is_empty() && !matches!(rule.purpose, RulePurpose::Signature) {
            uncaptured.push(rule);
        }
        let _ = writeln!(
            out,
            "| `{}@{}` | {} | {} | {} | {} | {} / {} | {} |",
            rule.id,
            rule.version,
            rule.agent.display_name(),
            category,
            kinds,
            versions,
            captured.len(),
            positives.len() - captured.len(),
            mine.len() - positives.len()
        );
    }

    let _ = writeln!(out, "\n## Rules\n");
    for rule in rules() {
        let _ = writeln!(out, "### `{}@{}`\n", rule.id, rule.version);
        let _ = writeln!(out, "- **Agent:** {}", rule.agent.display_name());
        let _ = writeln!(out, "- **Prompt:** {}", rule.prompt);
        let _ = writeln!(out, "- **Required evidence:** {}", rule.evidence);
        let _ = writeln!(out, "- **Languages:** {}", rule.languages.join(", "));
        let mine: Vec<&Fixture> = fixtures
            .iter()
            .filter(|f| f.rule.as_deref() == Some(rule.id))
            .collect();
        let mut by_variant: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for fixture in &mine {
            by_variant
                .entry(fixture.variant.as_str())
                .or_default()
                .push(fixture_line(fixture));
        }
        if let Some(positives) = by_variant.remove("positive") {
            let _ = writeln!(out, "- **Positive fixtures:** {}", positives.join("; "));
        }
        for (variant, lines) in by_variant {
            let _ = writeln!(out, "- **Negative ({variant}):** {}", lines.join("; "));
        }
        if matches!(rule.purpose, RulePurpose::Signature) {
            let signed: Vec<String> = fixtures
                .iter()
                .filter(|f| f.agent == Some(rule.agent) && f.signature)
                .map(fixture_line)
                .collect();
            let _ = writeln!(
                out,
                "- **Screens it must recognise:** {}",
                signed.join("; ")
            );
        }
        if rule.known_gaps.is_empty() {
            let _ = writeln!(out, "- **Known gaps:** none recorded");
        } else {
            let _ = writeln!(out, "- **Known gaps:**");
            for gap in rule.known_gaps {
                let _ = writeln!(out, "  - {gap}");
            }
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "## Shared negatives\n");
    let _ = writeln!(
        out,
        "Evaluated against every rule of both agents; no rule may match.\n"
    );
    for fixture in fixtures.iter().filter(|f| f.rule.is_none()) {
        let _ = writeln!(
            out,
            "- {} — {}{}",
            fixture_line(fixture),
            fixture.variant,
            fixture.agent.map_or(String::new(), |agent| format!(
                ", {} screen",
                agent.display_name()
            ))
        );
    }

    let _ = writeln!(out, "\n## Live captures still needed\n");
    let _ = writeln!(
        out,
        "These prompts have no positive fixture recorded from a live agent. Record each on a \
         machine where the agent is installed (`scripts/capture-vt.py <case>`), record the agent \
         version in its meta.json, and replace the synthetic positives' expectations only if \
         the live screen differs.\n"
    );
    for rule in &uncaptured {
        let _ = writeln!(
            out,
            "- `{}` — {}: {}",
            rule.id,
            rule.agent.display_name(),
            rule.prompt
        );
    }
    let unversioned: Vec<String> = fixtures
        .iter()
        .filter(|f| !f.synthetic && f.agent.is_some() && f.agent_version.is_none())
        .map(|f| format!("`{}`", f.case.name))
        .collect();
    if !unversioned.is_empty() {
        let _ = writeln!(
            out,
            "- Re-record with the agent version: {}",
            unversioned.join(", ")
        );
    }
    out
}

#[test]
fn the_coverage_document_is_current() {
    let path = support::repo_root().join("docs/WATCHDOG_COVERAGE.md");
    let generated = coverage_markdown(&fixtures());
    if std::env::var_os("LATCH_UPDATE_WATCHDOG_COVERAGE").is_some() {
        fs::write(&path, &generated).expect("write coverage document");
        return;
    }
    let current = fs::read_to_string(&path).unwrap_or_default();
    assert!(
        current == generated,
        "docs/WATCHDOG_COVERAGE.md is out of date; regenerate it with \
         LATCH_UPDATE_WATCHDOG_COVERAGE=1 cargo test -p latch --test watchdog_rules"
    );
}
