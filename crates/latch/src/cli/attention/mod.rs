//! `latch attention`: the shared attention inbox from a terminal.
//!
//! Every subcommand answers from the same [`service::Service`] the gateway
//! routes use. While an owner runs (`latch serve` or the headless owner) the
//! command asks it over its local socket ([`ipc`]); with none running it takes
//! the gateway lock for the length of the command ([`client`]).
//!
//! `--json` output always carries a `schema` name and `protocolVersion`. The
//! list, history, preferences and watch documents are the `schemas/attention/v1`
//! documents themselves; the three documents that contract does not define
//! (one incident, a clear's counts, an error) are in [`crate::cli::json`].

mod client;
pub mod destinations;
pub mod ipc;
pub mod mcp;
pub(crate) mod render;
pub mod service;
#[cfg(test)]
pub(crate) mod testing;

use std::io::{BufRead, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use self::client::Link;
use self::ipc::{ListQuery, Refusal, Request};
use crate::attention::contract::{
    AttentionCategory, AttentionEventsResponse, AttentionHistory, AttentionIncident, AttentionList,
    AttentionNoteCode, AttentionPreferences, AttentionStatus, AttentionUrgency,
    AttentionWatchAgent, ATTENTION_SCHEMA_VERSION,
};
use crate::cli::json::{
    AttentionClearReport, AttentionClearScope, AttentionError, AttentionErrorReport,
    AttentionIncidentReport, ATTENTION_ERROR_REPORT_SCHEMA, ATTENTION_INCIDENT_REPORT_SCHEMA,
};
use crate::session::paths::{LatchHome, SessionId};

/// The `capabilities` extension string of this command surface.
pub const EXTENSION: &str = "attention";

/// How long one `watch` poll waits for news.
const WATCH_POLL: Duration = Duration::from_secs(20);
/// How often `watch` looks again while no owner runs.
const WATCH_NO_OWNER_PAUSE: Duration = Duration::from_secs(1);
/// Events one `watch` poll takes.
const WATCH_BATCH: usize = 100;

/// A command that did not do what it was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// Stable code, the `error.code` of the JSON error document.
    pub code: String,
    /// Detail for a person.
    pub message: String,
}

impl Failure {
    pub(crate) fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub(crate) fn from_refusal(refusal: Refusal) -> Self {
        Self::new(refusal.code, refusal.message)
    }

    /// The process exit status: 2 for a command used wrongly, 1 otherwise.
    pub fn exit_code(&self) -> i32 {
        match self.code.as_str() {
            "usage" | "confirmation_required" => 2,
            _ => 1,
        }
    }
}

/// What `latch attention prefs set` changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrefsChange {
    /// Categories to stop notifying about.
    pub mute_categories: Vec<AttentionCategory>,
    /// Categories to notify about again.
    pub unmute_categories: Vec<AttentionCategory>,
    /// Turns the possibly-stalled advisory on or off.
    pub stall: Option<bool>,
    /// Seconds without progress before the advisory.
    pub stall_after: Option<u64>,
    /// Replaces every preference with this JSON document (a path, or `-`).
    pub file: Option<String>,
}

/// One subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// `list`.
    List {
        /// `open` (default) or `resolved`.
        status: Option<AttentionStatus>,
        /// Only these categories.
        categories: Vec<AttentionCategory>,
        /// Only these urgencies.
        urgencies: Vec<AttentionUrgency>,
        /// Only these sessions (ids or names).
        sessions: Vec<String>,
    },
    /// `show <id>`.
    Show {
        /// Incident id.
        id: String,
    },
    /// `history`.
    History {
        /// Page token.
        page: Option<String>,
        /// Page size.
        limit: Option<usize>,
    },
    /// `ack <id>`.
    Ack {
        /// Incident id.
        id: String,
        /// A note code.
        note: Option<AttentionNoteCode>,
    },
    /// `watch`.
    Watch {
        /// Cursor to resume after.
        after: Option<String>,
        /// Stop after this many seconds.
        timeout: Option<Duration>,
    },
    /// `watch --destination <id>`: read a `local_stream` destination.
    Stream {
        /// Destination id.
        id: String,
        /// Stop after this many seconds.
        timeout: Option<Duration>,
    },
    /// `mute <session>` and `unmute <session>`.
    Mute {
        /// Session id or name.
        session: String,
        /// Muted or not.
        muted: bool,
    },
    /// `prefs get`.
    PrefsGet,
    /// `prefs set`.
    PrefsSet(PrefsChange),
    /// `watch-session <session>`.
    WatchSession {
        /// Session id or name.
        session: String,
        /// The agent to read it as; `None` goes back to automatic.
        agent: Option<AttentionWatchAgent>,
    },
    /// `clear`.
    Clear {
        /// What to clear; `None` is a usage error that changes nothing.
        scope: Option<AttentionClearScope>,
        /// Skip the confirmation.
        yes: bool,
    },
    /// `destinations ...`.
    Destinations(destinations::DestinationsAction),
}

/// The person at the terminal, for confirmations.
pub trait Console {
    /// Whether a person can answer a question.
    fn interactive(&self) -> bool;
    /// Asks a yes-or-no question; anything but yes is no.
    fn confirm(&mut self, question: &str) -> bool;
}

/// Standard input and error.
pub struct StdConsole;

impl Console for StdConsole {
    fn interactive(&self) -> bool {
        // SAFETY: isatty only inspects a descriptor.
        unsafe { libc::isatty(libc::STDIN_FILENO) == 1 }
    }

    fn confirm(&mut self, question: &str) -> bool {
        let mut stderr = std::io::stderr();
        let _ = write!(stderr, "{question} [y/N] ");
        let _ = stderr.flush();
        let mut answer = String::new();
        if std::io::stdin().lock().read_line(&mut answer).is_err() {
            return false;
        }
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    }
}

fn emit<T: Serialize>(out: &mut dyn Write, value: &T) -> Result<(), Failure> {
    let mut line = serde_json::to_vec(value).expect("attention documents serialize");
    line.push(b'\n');
    out.write_all(&line)
        .and_then(|()| out.flush())
        .map_err(|error| Failure::new("failed", error.to_string()))
}

fn say(out: &mut dyn Write, text: &str) -> Result<(), Failure> {
    writeln!(out, "{text}")
        .and_then(|()| out.flush())
        .map_err(|error| Failure::new("failed", error.to_string()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn incident_report(incident: AttentionIncident) -> AttentionIncidentReport {
    AttentionIncidentReport {
        schema: ATTENTION_INCIDENT_REPORT_SCHEMA.to_owned(),
        protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
        incident,
    }
}

/// Resolves a session id or display name to the id incidents carry.
fn session_ref(home: &LatchHome, session: &str) -> Result<String, Failure> {
    crate::cli::attach::resolve_session(home, session)
        .map(|id| id.as_str().to_owned())
        .map_err(|error| Failure::new("not_found", error.to_string()))
}

fn session_name(home: &LatchHome, session: &str) -> Option<String> {
    let id = SessionId::parse(session).ok()?;
    crate::session::meta::read(&home.session(&id))
        .ok()
        .map(|meta| meta.name)
}

fn print_incidents(
    home: &LatchHome,
    out: &mut dyn Write,
    incidents: &[AttentionIncident],
) -> Result<(), Failure> {
    let now = now_ms();
    for incident in incidents {
        let name = session_name(home, &incident.session_ref);
        say(out, &render::incident(incident, now, name.as_deref()))?;
    }
    Ok(())
}

/// Runs one subcommand, writing its output to `out`.
pub fn run(
    home: &LatchHome,
    json: bool,
    action: Action,
    out: &mut dyn Write,
    console: &mut dyn Console,
) -> Result<(), Failure> {
    match action {
        Action::Clear { scope, yes } => clear(home, json, scope, yes, out, console),
        Action::Destinations(action) => destinations::run(home, json, action, out),
        Action::List {
            status,
            categories,
            urgencies,
            sessions,
        } => {
            let sessions = sessions
                .iter()
                .map(|session| session_ref(home, session))
                .collect::<Result<Vec<_>, _>>()?;
            let link = Link::open(home)?;
            let list: AttentionList = link.call(&Request::List {
                query: ListQuery {
                    status,
                    categories,
                    urgencies,
                    sessions,
                },
            })?;
            if json {
                return emit(out, &list);
            }
            let resolved = status == Some(AttentionStatus::Resolved);
            if list.incidents.is_empty() {
                say(
                    out,
                    if resolved {
                        "No resolved incidents."
                    } else {
                        "Nothing needs attention."
                    },
                )?;
            } else {
                print_incidents(home, out, &list.incidents)?;
            }
            let stats = link.call(&Request::Stats).ok();
            for line in render::warnings(&list, stats.as_ref(), link.has_owner()) {
                say(out, &line)?;
            }
            if let Some(line) = render::push_warning(home) {
                say(out, &line)?;
            }
            Ok(())
        }
        Action::Show { id } => {
            let link = Link::open(home)?;
            let incident: AttentionIncident = link.call(&Request::Show { id })?;
            if json {
                return emit(out, &incident_report(incident));
            }
            print_incidents(home, out, std::slice::from_ref(&incident))?;
            say(
                out,
                &format!(
                    "    revision {}, opened {}, updated {}",
                    incident.revision, incident.opened_at, incident.updated_at
                ),
            )?;
            for ack in &incident.acknowledgements {
                say(
                    out,
                    &format!("    acknowledged by {} at {}", ack.actor_ref, ack.at),
                )?;
            }
            Ok(())
        }
        Action::History { page, limit } => {
            let link = Link::open(home)?;
            let history: AttentionHistory = link.call(&Request::History { page, limit })?;
            if json {
                return emit(out, &history);
            }
            if history.incidents.is_empty() {
                say(out, "No resolved incidents.")?;
            } else {
                print_incidents(home, out, &history.incidents)?;
            }
            if let Some(next) = &history.next_page {
                say(out, &format!("more: latch attention history --page {next}"))?;
            }
            Ok(())
        }
        Action::Ack { id, note } => {
            let link = Link::open(home)?;
            let incident: AttentionIncident = link.call(&Request::Ack {
                id,
                note,
                actor_ref: None,
                actor_kind: None,
            })?;
            if json {
                return emit(out, &incident_report(incident));
            }
            say(
                out,
                &format!(
                    "Acknowledged {}. It is still open; acknowledging records that someone is looking and resolves nothing.",
                    incident.incident_id
                ),
            )
        }
        Action::Watch { after, timeout } => watch(home, json, after, timeout, out),
        Action::Stream { id, timeout } => stream(home, json, &id, timeout, out),
        Action::Mute { session, muted } => {
            let session = session_ref(home, &session)?;
            let link = Link::open(home)?;
            let preferences: AttentionPreferences = link.call(&Request::Mute {
                session: session.clone(),
                muted,
            })?;
            if json {
                return emit(out, &preferences);
            }
            say(
                out,
                &if muted {
                    format!("Muted {session}. Its incidents stay listed; only notifications stop.")
                } else {
                    format!("Unmuted {session}.")
                },
            )
        }
        Action::PrefsGet => {
            let link = Link::open(home)?;
            let preferences: AttentionPreferences = link.call(&Request::Prefs)?;
            if json {
                return emit(out, &preferences);
            }
            say(out, &render::preferences(&preferences))
        }
        Action::PrefsSet(change) => {
            let link = Link::open(home)?;
            let next = match &change.file {
                Some(path) => read_preferences(path)?,
                None => {
                    let mut preferences: AttentionPreferences = link.call(&Request::Prefs)?;
                    for category in &change.mute_categories {
                        if !preferences.muted_categories.contains(category) {
                            preferences.muted_categories.push(*category);
                        }
                    }
                    preferences
                        .muted_categories
                        .retain(|category| !change.unmute_categories.contains(category));
                    if let Some(enabled) = change.stall {
                        preferences.stall.enabled = enabled;
                    }
                    if let Some(seconds) = change.stall_after {
                        preferences.stall.after_seconds = seconds;
                    }
                    preferences
                }
            };
            let stored: AttentionPreferences =
                link.call(&Request::SetPrefs { preferences: next })?;
            if json {
                return emit(out, &stored);
            }
            say(out, &render::preferences(&stored))
        }
        Action::WatchSession { session, agent } => {
            let session = session_ref(home, &session)?;
            let link = Link::open(home)?;
            let preferences: AttentionPreferences = link.call(&Request::Watch {
                session: session.clone(),
                agent,
            })?;
            if json {
                return emit(out, &preferences);
            }
            say(
                out,
                &match agent {
                    Some(agent) => format!(
                        "{session} is read as {}.",
                        serde_json::to_value(agent)
                            .ok()
                            .and_then(|value| value.as_str().map(str::to_owned))
                            .unwrap_or_default()
                    ),
                    None => format!("{session} goes back to automatic detection."),
                },
            )
        }
    }
}

fn read_preferences(path: &str) -> Result<AttentionPreferences, Failure> {
    let text = if path == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
            .map_err(|error| Failure::new("invalid_request", error.to_string()))?;
        text
    } else {
        std::fs::read_to_string(path)
            .map_err(|error| Failure::new("invalid_request", format!("{path}: {error}")))?
    };
    serde_json::from_str(&text).map_err(|error| {
        Failure::new(
            "invalid_request",
            format!("not a latch.attention.preferences/1 document: {error}"),
        )
    })
}

fn clear(
    home: &LatchHome,
    json: bool,
    scope: Option<AttentionClearScope>,
    yes: bool,
    out: &mut dyn Write,
    console: &mut dyn Console,
) -> Result<(), Failure> {
    let Some(scope) = scope else {
        return Err(Failure::new(
            "usage",
            "one of --history or --all is required\n\
             usage: latch attention clear (--history | --all) [--yes] [--json]\n  \
             --history  remove resolved incidents and their events; open incidents stay\n  \
             --all      also remove open incidents, outboxes and destination cursors, and start a new store epoch",
        ));
    };
    if !yes {
        if json {
            return Err(Failure::new(
                "confirmation_required",
                "--json needs --yes: a machine-readable clear never asks",
            ));
        }
        if !console.interactive() {
            return Err(Failure::new(
                "confirmation_required",
                "refusing to clear without a terminal to confirm on; pass --yes to confirm",
            ));
        }
        let question = match scope {
            AttentionClearScope::History => {
                "Remove resolved incidents and their events? Open incidents stay."
            }
            AttentionClearScope::All => {
                "Remove ALL incidents, open ones included, and start a new store epoch? \
                 A blocker that is still present will appear again as a new incident."
            }
        };
        if !console.confirm(question) {
            return Err(Failure::new("confirmation_required", "not cleared"));
        }
    }
    let link = Link::open(home)?;
    let report: AttentionClearReport = link.call(&Request::Clear { scope })?;
    if json {
        return emit(out, &report);
    }
    let removed = &report.removed;
    match scope {
        AttentionClearScope::History => say(
            out,
            &format!(
                "Removed {} resolved incident(s) and {} event(s). {} open incident(s) kept.",
                removed.resolved_incidents, removed.events, report.open_remaining
            ),
        ),
        AttentionClearScope::All => say(
            out,
            &format!(
                "Removed {} open and {} resolved incident(s), {} event(s) and {} outbox cursor(s); \
                 started a new store epoch. A blocker that is still present appears again as a new incident.",
                removed.open_incidents,
                removed.resolved_incidents,
                removed.events,
                removed.outbox_cursors
            ),
        ),
    }
}

/// Follows the journal. Prints each event as it is appended, resumes from
/// `after`, and, when the cursor can no longer be served (an older epoch, or
/// events pruned or cleared), prints the gap with its snapshot and carries on
/// from the snapshot's position.
fn watch(
    home: &LatchHome,
    json: bool,
    after: Option<String>,
    timeout: Option<Duration>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let started = Instant::now();
    let mut link = Link::open(home)?;
    let mut cursor = match after {
        Some(cursor) => cursor,
        None => {
            let list: AttentionList = link.call(&Request::List {
                query: ListQuery::default(),
            })?;
            if !json {
                say(
                    out,
                    &format!(
                        "Watching from {}. `latch attention list` shows what is open now.",
                        list.as_of
                    ),
                )?;
            }
            list.as_of
        }
    };
    loop {
        let remaining = timeout.map(|limit| limit.saturating_sub(started.elapsed()));
        if remaining == Some(Duration::ZERO) {
            return Ok(());
        }
        let wait = if link.has_owner() {
            WATCH_POLL.min(remaining.unwrap_or(WATCH_POLL))
        } else {
            Duration::ZERO
        };
        let response: Result<AttentionEventsResponse, Failure> = link.call(&Request::Events {
            after: Some(cursor.clone()),
            limit: Some(WATCH_BATCH),
            wait_ms: wait.as_millis() as u64,
        });
        match response {
            Ok(AttentionEventsResponse::EventsPage(page)) => {
                for event in &page.events {
                    if broken_pipe(if json {
                        emit(out, event)
                    } else {
                        say(out, &render::event(event))
                    }) {
                        return Ok(());
                    }
                }
                cursor = page.cursor;
                if page.events.len() == WATCH_BATCH {
                    continue;
                }
            }
            Ok(AttentionEventsResponse::GapSnapshot(gap)) => {
                let next = gap.snapshot.as_of.clone();
                let printed = if json {
                    emit(out, &gap)
                } else {
                    let reason = serde_json::to_value(gap.gap_reason)
                        .ok()
                        .and_then(|value| value.as_str().map(|s| s.replace('_', " ")))
                        .unwrap_or_default();
                    say(
                        out,
                        &format!(
                            "gap ({reason}): {} open incident(s) now",
                            gap.snapshot.incidents.len()
                        ),
                    )
                    .and_then(|()| print_incidents(home, out, &gap.snapshot.incidents))
                };
                if broken_pipe(printed) {
                    return Ok(());
                }
                cursor = next;
                continue;
            }
            Err(failure) if failure.code == "owner_unavailable" => {}
            Err(failure) => return Err(failure),
        }
        // Never pause holding the gateway lock: let go first. Nothing writes
        // the store without an owner, so look again slowly; reopening also
        // notices an owner that has since started.
        let had_owner = link.has_owner();
        drop(link);
        if !had_owner {
            std::thread::sleep(WATCH_NO_OWNER_PAUSE);
        }
        link = Link::open(home)?;
    }
}

/// Reads a `local_stream` destination: the events `watch` prints, cut to
/// the destination's filters, resumed from the cursor the destination last
/// acknowledged. Each page is acknowledged once it has been printed, so a
/// reader that stops and starts again repeats at most the page it was
/// printing (readers deduplicate by `eventId`).
fn stream(
    home: &LatchHome,
    json: bool,
    id: &str,
    timeout: Option<Duration>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let started = Instant::now();
    let mut link = Link::open(home)?;
    let mut ack: Option<String> = None;
    loop {
        let remaining = timeout.map(|limit| limit.saturating_sub(started.elapsed()));
        if remaining == Some(Duration::ZERO) {
            if let Some(cursor) = ack.take() {
                // Store what was printed before leaving.
                let _: Result<destinations::StreamPage, _> = link.call(&Request::StreamRead {
                    id: id.to_owned(),
                    ack: Some(cursor),
                    limit: Some(1),
                    wait_ms: 0,
                });
            }
            return Ok(());
        }
        let wait = if link.has_owner() {
            WATCH_POLL.min(remaining.unwrap_or(WATCH_POLL))
        } else {
            Duration::ZERO
        };
        let page: Result<destinations::StreamPage, Failure> = link.call(&Request::StreamRead {
            id: id.to_owned(),
            ack: ack.take(),
            limit: Some(WATCH_BATCH),
            wait_ms: wait.as_millis() as u64,
        });
        let page = match page {
            Ok(page) => page,
            Err(failure) if failure.code == "owner_unavailable" => {
                drop(link);
                link = Link::open(home)?;
                continue;
            }
            Err(failure) => return Err(failure),
        };
        if let Some(test) = &page.test {
            let printed = if json {
                emit(out, test)
            } else {
                say(out, &format!("test: {}", render::event(test)))
            };
            if broken_pipe(printed) {
                return Ok(());
            }
        }
        let full = match page.response {
            AttentionEventsResponse::EventsPage(events) => {
                for event in &events.events {
                    if broken_pipe(if json {
                        emit(out, event)
                    } else {
                        say(out, &render::event(event))
                    }) {
                        return Ok(());
                    }
                }
                ack = Some(events.cursor);
                events.events.len() == WATCH_BATCH
            }
            AttentionEventsResponse::GapSnapshot(gap) => {
                let printed = if json {
                    emit(out, &gap)
                } else {
                    say(
                        out,
                        &format!("gap: {} open incident(s) now", gap.snapshot.incidents.len()),
                    )
                    .and_then(|()| print_incidents(home, out, &gap.snapshot.incidents))
                };
                if broken_pipe(printed) {
                    return Ok(());
                }
                ack = Some(gap.snapshot.as_of.clone());
                true
            }
        };
        if full {
            continue;
        }
        let had_owner = link.has_owner();
        if !had_owner {
            // Never pause holding the gateway lock.
            if let Some(cursor) = ack.take() {
                let _: destinations::StreamPage = link.call(&Request::StreamRead {
                    id: id.to_owned(),
                    ack: Some(cursor),
                    limit: Some(1),
                    wait_ms: 0,
                })?;
            }
            drop(link);
            std::thread::sleep(WATCH_NO_OWNER_PAUSE);
            link = Link::open(home)?;
        }
    }
}

/// Reading `watch` through a closed pipe is the reader leaving, not an error.
fn broken_pipe(result: Result<(), Failure>) -> bool {
    result.is_err()
}

/// Runs a subcommand as the binary does: prints a failure (a JSON error
/// document on standard output under `--json`, a line on standard error
/// otherwise) and returns the process exit status.
pub fn main(home: &LatchHome, json: bool, action: Action) -> i32 {
    let mut stdout = std::io::stdout();
    let result = run(home, json, action, &mut stdout, &mut StdConsole);
    let _ = stdout.flush();
    match result {
        Ok(()) => 0,
        Err(failure) => {
            if json {
                let _ = emit(
                    &mut stdout,
                    &AttentionErrorReport {
                        schema: ATTENTION_ERROR_REPORT_SCHEMA.to_owned(),
                        protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
                        error: AttentionError {
                            code: failure.code.clone(),
                            message: failure.message.clone(),
                        },
                    },
                );
            }
            let _ = writeln!(std::io::stderr(), "latch: {}", failure.message);
            failure.exit_code()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{observe, service, trust};
    use super::*;
    use crate::attention::{attention_dir, WatchdogMode};

    struct Scripted {
        interactive: bool,
        answer: bool,
        asked: Vec<String>,
    }

    impl Console for Scripted {
        fn interactive(&self) -> bool {
            self.interactive
        }
        fn confirm(&mut self, question: &str) -> bool {
            self.asked.push(question.to_owned());
            self.answer
        }
    }

    fn home_with_one_open_incident() -> (tempfile::TempDir, LatchHome) {
        let dir = tempfile::tempdir().unwrap();
        let home = LatchHome::new(dir.path());
        home.ensure().unwrap();
        // Shadow mode records without a config file; no owner runs here.
        let service = service(&attention_dir(&home), WatchdogMode::Shadow);
        observe(&service, "ses_a1", 1, trust());
        drop(service);
        (dir, home)
    }

    fn clear_action(scope: Option<AttentionClearScope>, yes: bool) -> Action {
        Action::Clear { scope, yes }
    }

    fn open_count(home: &LatchHome) -> usize {
        let mut out = Vec::new();
        let mut console = Scripted {
            interactive: false,
            answer: false,
            asked: Vec::new(),
        };
        run(
            home,
            true,
            Action::List {
                status: None,
                categories: Vec::new(),
                urgencies: Vec::new(),
                sessions: Vec::new(),
            },
            &mut out,
            &mut console,
        )
        .unwrap();
        let list: serde_json::Value = serde_json::from_slice(&out).unwrap();
        list["incidents"].as_array().unwrap().len()
    }

    /// `list --json` says what the human output warns about: that no owner
    /// is running (the incidents are as last recorded) and how many
    /// incidents the open limit refused, so an inbox can warn too.
    #[test]
    fn list_json_reports_a_missing_owner_and_incidents_refused_at_the_open_limit() {
        let dir = tempfile::tempdir().unwrap();
        let home = LatchHome::new(dir.path());
        home.ensure().unwrap();
        let engine = crate::attention::Engine::open(
            &attention_dir(&home),
            crate::attention::EngineConfig {
                mode: WatchdogMode::Shadow,
                bounds: crate::attention::config::Bounds {
                    max_open: 1,
                    ..crate::attention::config::Bounds::default()
                },
                ..crate::attention::EngineConfig::default()
            },
            std::sync::Arc::new(crate::attention::SystemClock),
            None,
        )
        .unwrap();
        let limited = super::service::Service::new(crate::attention::Attention::new(engine), None);
        observe(&limited, "ses_a1", 1, trust());
        observe(&limited, "ses_b2", 1, trust());
        drop(limited);

        let mut out = Vec::new();
        let mut console = Scripted {
            interactive: false,
            answer: false,
            asked: Vec::new(),
        };
        run(
            &home,
            true,
            Action::List {
                status: None,
                categories: Vec::new(),
                urgencies: Vec::new(),
                sessions: Vec::new(),
            },
            &mut out,
            &mut console,
        )
        .unwrap();
        let list: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(list["incidents"].as_array().unwrap().len(), 1);
        assert_eq!(
            list["health"],
            serde_json::json!({"ownerRunning": false, "refusedOpen": 1, "openLimit": 200})
        );
    }

    #[test]
    fn clear_needs_a_flag_and_a_confirmation_and_changes_nothing_without_them() {
        let (_dir, home) = home_with_one_open_incident();
        let cases = [
            // (json, scope, yes, interactive, answer, expected code)
            (false, None, true, true, true, "usage"),
            (
                true,
                Some(AttentionClearScope::All),
                false,
                true,
                true,
                "confirmation_required",
            ),
            (
                false,
                Some(AttentionClearScope::All),
                false,
                false,
                true,
                "confirmation_required",
            ),
            (
                false,
                Some(AttentionClearScope::All),
                false,
                true,
                false,
                "confirmation_required",
            ),
        ];
        for (json, scope, yes, interactive, answer, code) in cases {
            let mut console = Scripted {
                interactive,
                answer,
                asked: Vec::new(),
            };
            let mut out = Vec::new();
            let failure = run(
                &home,
                json,
                clear_action(scope, yes),
                &mut out,
                &mut console,
            )
            .expect_err("must refuse");
            assert_eq!(failure.code, code, "{failure:?}");
            assert!(out.is_empty());
            assert_eq!(open_count(&home), 1, "nothing was cleared");
        }
    }

    #[test]
    fn a_confirmed_or_yes_clear_reports_what_it_removed() {
        let (_dir, home) = home_with_one_open_incident();
        let mut console = Scripted {
            interactive: true,
            answer: true,
            asked: Vec::new(),
        };
        let mut out = Vec::new();
        run(
            &home,
            false,
            clear_action(Some(AttentionClearScope::History), false),
            &mut out,
            &mut console,
        )
        .unwrap();
        assert_eq!(console.asked.len(), 1);
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("1 open incident(s) kept"));
        assert_eq!(open_count(&home), 1);

        let mut out = Vec::new();
        run(
            &home,
            true,
            clear_action(Some(AttentionClearScope::All), true),
            &mut out,
            &mut console,
        )
        .unwrap();
        assert_eq!(console.asked.len(), 1, "--yes never asks");
        let report: AttentionClearReport = serde_json::from_slice(&out).unwrap();
        assert_eq!(report.removed.open_incidents, 1);
        assert!(report.epoch_changed);
        assert_eq!(open_count(&home), 0);
    }
}
