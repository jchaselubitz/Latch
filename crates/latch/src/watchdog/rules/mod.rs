//! Screen rules: pure functions from one rendered screen to at most one
//! observation.
//!
//! A rule reads the visible rows of a session (no scrollback), the cursor and
//! the alternate-screen flag, for one known agent, and answers "this screen
//! shows a live workspace-trust prompt" or nothing. Rules do no I/O and read
//! no clock: a retry time shown on screen is returned as it was shown
//! ([`RetryAt`]), and the caller turns it into an instant.
//!
//! **Structure, never text alone.** Every rule requires the shape of a live
//! prompt: a selection pointer on one of several numbered sibling options with
//! a confirm footer, or an agent status row attached to the active composer,
//! and the prompt being the last content on the screen. Prompt text quoted in
//! assistant output, printed by `cat`, left in stale rows above newer output or
//! shown in a pager therefore never matches. A spinner or a redraw is not
//! evidence of anything.
//!
//! Agent-specific text lives only in `claude.rs` and `codex.rs`; `layout.rs`
//! holds the agent-neutral structure readers. The published support matrix,
//! `docs/WATCHDOG_COVERAGE.md`, is generated from [`rules()`] and the fixture
//! corpus by the `watchdog_rules` test.
//!
//! The rules do not confirm anything over time. The runtime must still require
//! two identical observations at least 500 ms apart before it treats one as
//! real (`docs/DECISION_SESSION_WATCHDOG.md`).
//!
//! **Exit rules** ([`exit_error`]) are read differently: once, when an agent
//! the runtime identified leaves a shell session's foreground and the output
//! has settled. They read the shell screen the agent left behind and report
//! only a class ([`ExitClass`]) of the error the agent ended on. A shell
//! session whose foreground never held a known agent is never read by them.

mod claude;
mod codex;
mod layout;
#[cfg(test)]
mod tests;

use std::ops::Range;

use serde::Serialize;

use crate::attention::contract::{AttentionCategory, AttentionKind, AttentionWatchAgent};
use crate::session::manifest::AgentKind;

/// An agent whose screens the rules know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Agent {
    /// Claude Code.
    #[serde(rename = "claude")]
    ClaudeCode,
    /// OpenAI Codex CLI.
    Codex,
}

impl Agent {
    /// Every agent the rules cover.
    pub const ALL: [Agent; 2] = [Agent::ClaudeCode, Agent::Codex];

    /// The harness id Latch stores for this agent (`meta.harness`).
    pub fn id(self) -> &'static str {
        self.kind().harness()
    }

    /// The agent for a harness id, if the rules cover it.
    pub fn from_id(id: &str) -> Option<Self> {
        match AgentKind::from_harness(id)? {
            AgentKind::Claude => Some(Agent::ClaudeCode),
            AgentKind::Codex => Some(Agent::Codex),
            AgentKind::Cursor => None,
        }
    }

    /// The hosted agent this rule set describes.
    fn kind(self) -> AgentKind {
        match self {
            Agent::ClaudeCode => AgentKind::Claude,
            Agent::Codex => AgentKind::Codex,
        }
    }

    /// Human-facing product name.
    pub fn display_name(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "Claude Code",
            Agent::Codex => "Codex",
        }
    }
}

impl From<AttentionWatchAgent> for Agent {
    fn from(agent: AttentionWatchAgent) -> Self {
        match agent {
            AttentionWatchAgent::Claude => Agent::ClaudeCode,
            AttentionWatchAgent::Codex => Agent::Codex,
        }
    }
}

/// Cursor state of the rendered screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// Zero-based row.
    pub row: u16,
    /// Zero-based column.
    pub col: u16,
    /// Whether the cursor is shown.
    pub visible: bool,
}

/// One rendered screen, as latchd's text snapshot gives it: the visible rows
/// top to bottom, with no scrollback.
#[derive(Debug, Clone)]
pub struct Screen<'a> {
    rows: Vec<&'a str>,
    cursor: Option<Cursor>,
    alternate_screen: bool,
    last_content: Option<usize>,
}

impl<'a> Screen<'a> {
    /// A screen from its visible rows. Trailing blanks on each row are
    /// ignored.
    pub fn new(rows: impl IntoIterator<Item = &'a str>, alternate_screen: bool) -> Self {
        let rows: Vec<&'a str> = rows.into_iter().map(str::trim_end).collect();
        let last_content = rows.iter().rposition(|row| !layout::is_blank(row));
        Self {
            rows,
            cursor: None,
            alternate_screen,
            last_content,
        }
    }

    /// A screen from a text snapshot (one line per row).
    pub fn from_text(text: &'a str, alternate_screen: bool) -> Self {
        Self::new(text.lines(), alternate_screen)
    }

    /// The same screen with its cursor state. No v1 rule depends on it; it is
    /// part of the input so that a later rule version can use it without an
    /// API change.
    pub fn with_cursor(mut self, cursor: Cursor) -> Self {
        self.cursor = Some(cursor);
        self
    }

    /// The rows, top to bottom.
    pub fn rows(&self) -> &[&'a str] {
        &self.rows
    }

    /// The cursor, if the caller supplied it.
    pub fn cursor(&self) -> Option<Cursor> {
        self.cursor
    }

    /// Whether the alternate screen is active.
    pub fn alternate_screen(&self) -> bool {
        self.alternate_screen
    }

    /// The index of the last row with any visible content.
    pub(crate) fn last_content(&self) -> Option<usize> {
        self.last_content
    }
}

/// A retry time as the agent showed it. Rules read no clock, so the caller
/// converts this to an instant at the moment it took the snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RetryAt {
    /// A relative wait shown on screen ("Retrying in 4 seconds", "try again
    /// in 2 hours 5 minutes").
    After {
        /// Seconds from the moment the screen was read.
        seconds: u64,
    },
    /// A wall-clock time shown on screen ("resets 3pm (Europe/Berlin)").
    ClockTime {
        /// Hour, 0–23.
        hour: u8,
        /// Minute, 0–59.
        minute: u8,
        /// The IANA zone the agent named, if any; otherwise the host's local
        /// zone is meant. Not part of any incident: the caller resolves it.
        #[serde(skip_serializing_if = "Option::is_none")]
        zone: Option<String>,
    },
}

/// What a rule saw: zero or one of these per evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Observation {
    /// Stable rule id, `<agent>.<prompt>`.
    pub rule_id: &'static str,
    /// Rule version; bumped whenever what the rule accepts changes.
    pub rule_version: u32,
    /// Attention category (`schemas/attention/v1`).
    pub category: AttentionCategory,
    /// Attention kind (`schemas/attention/v1`).
    pub kind: AttentionKind,
    /// When the agent said it will retry or the limit resets, if shown and
    /// understood.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<RetryAt>,
    /// The class of the error an agent ended on (exit rules only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class: Option<ExitClass>,
}

/// The class of the error an agent's last output before the shell prompt
/// shows: a code, never the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitClass {
    /// A usage or rate limit (HTTP 429 or the agent's usage-limit error).
    RateLimit,
    /// The agent gave up after its last retry.
    RetryLimit,
    /// The service refused the credentials (HTTP 401).
    Auth,
    /// Any other HTTP error status.
    ApiError,
    /// The agent's own fatal error line at exit.
    Fatal,
}

impl ExitClass {
    /// The class as reported in evidence (`request_kind`).
    pub fn code(self) -> &'static str {
        match self {
            ExitClass::RateLimit => "rate_limit",
            ExitClass::RetryLimit => "retry_limit",
            ExitClass::Auth => "auth",
            ExitClass::ApiError => "api_error",
            ExitClass::Fatal => "fatal",
        }
    }

    /// Category and kind, as for a Hub turn error: a limit is a rate limit
    /// with no known reset, a refused credential is a sign-in, and anything
    /// else means the agent stopped trying.
    pub fn attention(self) -> (AttentionCategory, AttentionKind) {
        match self {
            ExitClass::RateLimit => (AttentionCategory::RateLimited, AttentionKind::RateLimit),
            ExitClass::Auth => (AttentionCategory::SignInRequired, AttentionKind::SignIn),
            ExitClass::RetryLimit | ExitClass::ApiError | ExitClass::Fatal => (
                AttentionCategory::ConnectionProblem,
                AttentionKind::RetriesExhausted,
            ),
        }
    }
}

/// An observation and where on the screen the prompt that produced it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The observation.
    pub observation: Observation,
    /// The rows of the prompt itself (dialog, status rows or result row),
    /// excluding the agent chrome that legitimately follows it (composer,
    /// footer). Anything inserted right after these rows defeats the match.
    pub dialog_rows: Range<usize>,
}

/// A screen that structurally belongs to an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Signature {
    /// The signature rule's id.
    pub rule_id: &'static str,
    /// The signature rule's version.
    pub rule_version: u32,
    /// The agent the screen belongs to.
    pub agent: Agent,
    /// The agent version, when the screen shows it (startup banner).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
}

/// What a rule is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulePurpose {
    /// Finds a blocker of one category, reported with one of these kinds.
    Blocker {
        /// The category every observation of this rule carries.
        category: AttentionCategory,
        /// The kinds the rule can report.
        kinds: &'static [AttentionKind],
    },
    /// Confirms that a screen belongs to the agent; never opens an incident.
    Signature,
    /// Reads, once, the shell screen an agent left behind when it ended
    /// ([`exit_error`]), and reports the class of the error it ended on with
    /// one of these category and kind pairs.
    ExitError {
        /// The category and kind each class maps to.
        outcomes: &'static [(AttentionCategory, AttentionKind)],
    },
}

/// Published metadata of one rule. The coverage document is generated from
/// these and from the fixture corpus.
#[derive(Debug, Clone, Copy)]
pub struct RuleMeta {
    /// Stable rule id.
    pub id: &'static str,
    /// Rule version.
    pub version: u32,
    /// The agent the rule reads.
    pub agent: Agent,
    /// Blocker or signature.
    pub purpose: RulePurpose,
    /// The prompt or state the rule finds, in plain words.
    pub prompt: &'static str,
    /// The structural evidence the rule requires.
    pub evidence: &'static str,
    /// UI languages the rule understands (BCP 47).
    pub languages: &'static [&'static str],
    /// What the rule is known not to cover.
    pub known_gaps: &'static [&'static str],
}

impl RuleMeta {
    pub(crate) fn finding(
        &'static self,
        kind: AttentionKind,
        dialog_rows: Range<usize>,
        retry_at: Option<RetryAt>,
    ) -> Finding {
        let RulePurpose::Blocker { category, kinds } = self.purpose else {
            unreachable!("a signature rule reports no finding");
        };
        debug_assert!(kinds.contains(&kind), "{} cannot report {kind:?}", self.id);
        Finding {
            observation: Observation {
                rule_id: self.id,
                rule_version: self.version,
                category,
                kind,
                retry_at,
                class: None,
            },
            dialog_rows,
        }
    }

    pub(crate) fn exit_finding(
        &'static self,
        class: ExitClass,
        dialog_rows: Range<usize>,
    ) -> Finding {
        let RulePurpose::ExitError { outcomes } = self.purpose else {
            unreachable!("only an exit rule reports an exit class");
        };
        let (category, kind) = class.attention();
        debug_assert!(
            outcomes.contains(&(category, kind)),
            "{} cannot report {class:?}",
            self.id
        );
        Finding {
            observation: Observation {
                rule_id: self.id,
                rule_version: self.version,
                category,
                kind,
                retry_at: None,
                class: Some(class),
            },
            dialog_rows,
        }
    }

    pub(crate) fn signature(&'static self, agent_version: Option<String>) -> Signature {
        Signature {
            rule_id: self.id,
            rule_version: self.version,
            agent: self.agent,
            agent_version,
        }
    }
}

/// Every rule, Claude Code first, in evaluation order per agent.
pub fn rules() -> impl Iterator<Item = &'static RuleMeta> {
    claude::RULES.iter().chain(codex::RULES.iter()).copied()
}

/// The rule with this id.
pub fn rule(id: &str) -> Option<&'static RuleMeta> {
    rules().find(|rule| rule.id == id)
}

/// Evaluates every blocker rule of `agent` against `screen`, most specific
/// first, and returns the first observation.
pub fn evaluate(agent: Agent, screen: &Screen<'_>) -> Option<Observation> {
    evaluate_detailed(agent, screen).map(|finding| finding.observation)
}

/// [`evaluate`], with where the prompt is on the screen.
pub fn evaluate_detailed(agent: Agent, screen: &Screen<'_>) -> Option<Finding> {
    match agent {
        Agent::ClaudeCode => claude::evaluate(screen),
        Agent::Codex => codex::evaluate(screen),
    }
}

/// Evaluates `agent`'s exit rule against the screen it left behind when it
/// left a shell session's foreground: the class of the error it ended on, if
/// its last output before the shell prompt is one. Never part of
/// [`evaluate`]: a live agent's screen is not an exit.
pub fn exit_error(agent: Agent, screen: &Screen<'_>) -> Option<Observation> {
    exit_error_detailed(agent, screen).map(|finding| finding.observation)
}

/// [`exit_error`], with where the error and the shell prompt are.
pub fn exit_error_detailed(agent: Agent, screen: &Screen<'_>) -> Option<Finding> {
    match agent {
        Agent::ClaudeCode => None,
        Agent::Codex => codex::exit_error(screen),
    }
}

/// Whether `row` is the agent's own live status row: the spinner and
/// elapsed-time row of a running turn, or a retry countdown. The agent redraws
/// it while nothing else happens, so a change confined to such rows is not
/// progress. Used only to name rows to leave out of a progress hash; it never
/// produces evidence.
pub fn is_status_row(agent: Agent, row: &str) -> bool {
    match agent {
        Agent::ClaudeCode => claude::is_status_row(row),
        Agent::Codex => codex::is_status_row(row),
    }
}

/// Whether `screen` structurally belongs to `agent`: a live composer or one of
/// the agent's own prompts. Banner or prompt text alone never counts. Used to
/// confirm that a shell session's foreground process really is that agent.
pub fn signature(agent: Agent, screen: &Screen<'_>) -> Option<Signature> {
    match agent {
        Agent::ClaudeCode => claude::signature(screen),
        Agent::Codex => codex::signature(screen),
    }
}
