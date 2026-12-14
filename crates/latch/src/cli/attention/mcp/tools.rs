//! The tools, their grants, their arguments and their answers.
//!
//! Every answer is built from attention contract records only
//! (`schemas/attention/v1`): incidents, lists, history, event pages and gap
//! snapshots, plus one small session document assembled from contract
//! definitions. Nothing here reads session metadata files, screens or
//! transcripts, so there is nothing else to leak. The destination's session
//! filter is applied to every record before it leaves.

use std::collections::{BTreeMap, HashSet};

use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};

use super::Backend;
use crate::attention::contract::{
    AttentionActorKind, AttentionCategory, AttentionDestination, AttentionEventsResponse,
    AttentionGrants, AttentionHistory, AttentionIncident, AttentionList, AttentionNoteCode,
    AttentionSessionSummary, AttentionStatus, AttentionUrgency, ATTENTION_SCHEMA_VERSION,
};
use crate::cli::attention::ipc::{ListQuery, Request};
use crate::cli::attention::Failure;

/// The `schema` of `list_sessions` answers.
pub const SESSIONS_SCHEMA: &str = "latch.mcp.sessions/1";
/// The `schema` of `acknowledge_attention` answers to a destination that
/// may not read incidents.
pub const ACKNOWLEDGED_SCHEMA: &str = "latch.mcp.acknowledged/1";
/// Most records one paged read returns.
pub const MAX_PAGE: usize = 100;
/// Most values one filter argument may list.
const MAX_FILTER_VALUES: usize = 64;

/// The grant a tool needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grant {
    Observe,
    Manage,
}

/// One tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    ListAttention,
    GetAttention,
    GetAttentionHistory,
    GetAttentionEvents,
    ListSessions,
    AcknowledgeAttention,
}

const ALL: [Tool; 6] = [
    Tool::ListAttention,
    Tool::GetAttention,
    Tool::GetAttentionHistory,
    Tool::GetAttentionEvents,
    Tool::ListSessions,
    Tool::AcknowledgeAttention,
];

fn bad(message: impl Into<String>) -> Failure {
    Failure::new("invalid_arguments", message)
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, Failure> {
    serde_json::from_value(value).map_err(|error| Failure::new("failed", error.to_string()))
}

fn value<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("attention records serialize")
}

/// What a destination's session filter lets through.
struct Scope {
    all: bool,
    sessions: HashSet<String>,
}

impl Scope {
    fn of(destination: &AttentionDestination) -> Self {
        Self {
            all: destination.filters.all_sessions,
            sessions: destination.filters.sessions.iter().cloned().collect(),
        }
    }

    fn allows(&self, session: &str) -> bool {
        self.all || self.sessions.contains(session)
    }

    fn list(&self, list: &mut AttentionList) {
        list.incidents
            .retain(|incident| self.allows(&incident.session_ref));
        list.coverage.retain(|row| self.allows(&row.session_ref));
    }
}

/// Reads the arguments a tool accepts and refuses any other.
struct Arguments<'a> {
    map: &'a Map<String, Value>,
}

impl<'a> Arguments<'a> {
    fn new(map: &'a Map<String, Value>, known: &[&str]) -> Result<Self, Failure> {
        if let Some(unknown) = map.keys().find(|key| !known.contains(&key.as_str())) {
            return Err(bad(format!("unknown argument {unknown}")));
        }
        Ok(Self { map })
    }

    fn string(&self, key: &str, max: usize) -> Result<Option<String>, Failure> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) if !text.is_empty() && text.len() <= max => {
                Ok(Some(text.clone()))
            }
            Some(_) => Err(bad(format!(
                "{key} must be a string of 1 to {max} characters"
            ))),
        }
    }

    fn id(&self, key: &str, prefix: &str) -> Result<String, Failure> {
        let text = self
            .string(key, 128)?
            .ok_or_else(|| bad(format!("{key} is required")))?;
        let plain = text.strip_prefix(prefix).is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        });
        if !plain {
            return Err(bad(format!("{key} must be an id starting with {prefix}")));
        }
        Ok(text)
    }

    fn limit(&self) -> Result<Option<usize>, Failure> {
        match self.map.get("limit") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(number)) => match number.as_u64() {
                Some(limit) if (1..=MAX_PAGE as u64).contains(&limit) => Ok(Some(limit as usize)),
                _ => Err(bad(format!("limit must be 1 to {MAX_PAGE}"))),
            },
            Some(_) => Err(bad(format!("limit must be 1 to {MAX_PAGE}"))),
        }
    }

    /// A list of codes, each one of `allowed` (or any string when `allowed`
    /// is empty). Readers of the contract tolerate unknown codes; a filter
    /// argument does not.
    fn codes<T: DeserializeOwned>(&self, key: &str, allowed: &[&str]) -> Result<Vec<T>, Failure> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) if items.len() <= MAX_FILTER_VALUES => items
                .iter()
                .map(|item| {
                    let known = item
                        .as_str()
                        .is_some_and(|text| allowed.is_empty() || allowed.contains(&text));
                    if !known {
                        return Err(bad(format!("{key}: unknown value {item}")));
                    }
                    serde_json::from_value(item.clone())
                        .map_err(|_| bad(format!("{key}: unknown value {item}")))
                })
                .collect(),
            Some(_) => Err(bad(format!(
                "{key} must be an array of at most {MAX_FILTER_VALUES} codes"
            ))),
        }
    }
}

fn session_pattern() -> Value {
    json!({ "type": "string", "pattern": "^ses_[A-Za-z0-9]{1,64}$" })
}

fn enum_of(values: &[&str]) -> Value {
    json!({ "type": "string", "enum": values })
}

const CATEGORIES: &[&str] = &[
    "needs_input",
    "sign_in_required",
    "connection_problem",
    "rate_limited",
    "agent_stopped",
    "possibly_stalled",
];
const URGENCIES: &[&str] = &["action_required", "waiting", "advisory"];

impl Tool {
    /// The tool called `name`.
    pub fn named(name: &str) -> Option<Self> {
        ALL.into_iter().find(|tool| tool.name() == name)
    }

    /// Its MCP name.
    pub fn name(self) -> &'static str {
        match self {
            Self::ListAttention => "list_attention",
            Self::GetAttention => "get_attention",
            Self::GetAttentionHistory => "get_attention_history",
            Self::GetAttentionEvents => "get_attention_events",
            Self::ListSessions => "list_sessions",
            Self::AcknowledgeAttention => "acknowledge_attention",
        }
    }

    fn grant(self) -> Grant {
        match self {
            Self::AcknowledgeAttention => Grant::Manage,
            _ => Grant::Observe,
        }
    }

    /// `Err(grant name)` when `grants` lack the one this tool needs.
    pub fn permitted(self, grants: &AttentionGrants) -> Result<(), &'static str> {
        match self.grant() {
            Grant::Observe if grants.observe_incidents => Ok(()),
            Grant::Observe => Err("observeIncidents"),
            Grant::Manage if grants.manage_incidents => Ok(()),
            Grant::Manage => Err("manageIncidents"),
        }
    }

    fn definition(self) -> Value {
        let read_only = json!({
            "readOnlyHint": true,
            "openWorldHint": false,
        });
        let (title, description, input, annotations) = match self {
            Self::ListAttention => (
                "List attention incidents",
                "Blockers in the user's Latch sessions that need a person, such as a \
                 directory-trust or permission prompt. Open incidents unless status is resolved. Returns a \
                 latch.attention.list/1 document: incidents with category, urgency, summary code \
                 and timestamps, per-session coverage, and an asOf cursor to pass to \
                 get_attention_events. Metadata only.",
                json!({
                    "type": "object",
                    "properties": {
                        "status": enum_of(&["open", "resolved"]),
                        "categories": { "type": "array", "items": enum_of(CATEGORIES), "maxItems": MAX_FILTER_VALUES },
                        "urgencies": { "type": "array", "items": enum_of(URGENCIES), "maxItems": MAX_FILTER_VALUES },
                        "sessions": { "type": "array", "items": session_pattern(), "maxItems": MAX_FILTER_VALUES },
                    },
                    "additionalProperties": false,
                }),
                read_only.clone(),
            ),
            Self::GetAttention => (
                "Get one attention incident",
                "One incident, open or resolved, as a latch.attention.incident document: \
                 category, kind, urgency, summary code, suggested action, acknowledgements, \
                 timestamps. Metadata only.",
                json!({
                    "type": "object",
                    "properties": { "incidentId": { "type": "string", "pattern": "^inc_[A-Za-z0-9_-]{1,96}$" } },
                    "required": ["incidentId"],
                    "additionalProperties": false,
                }),
                read_only.clone(),
            ),
            Self::GetAttentionHistory => (
                "Attention history",
                "Resolved incidents, newest first, as a latch.attention.history/1 page. Pass \
                 nextPage back as page for older ones.",
                json!({
                    "type": "object",
                    "properties": {
                        "page": { "type": "string", "maxLength": 128 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": MAX_PAGE },
                    },
                    "additionalProperties": false,
                }),
                read_only.clone(),
            ),
            Self::GetAttentionEvents => (
                "Attention changes since a cursor",
                "What changed after a cursor (an asOf from list_attention, or the cursor of the \
                 previous answer): opened, updated, acknowledged and resolved events with the \
                 cursor to resume after. When the cursor is too old or from another store \
                 epoch the answer has gap: true and a snapshot of the open incidents; replace \
                 what you know with it and resume after snapshot.asOf. Without after, starts \
                 from the oldest event kept.",
                json!({
                    "type": "object",
                    "properties": {
                        "after": { "type": "string", "maxLength": 128 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": MAX_PAGE },
                    },
                    "additionalProperties": false,
                }),
                read_only.clone(),
            ),
            Self::ListSessions => (
                "List watched sessions",
                "The Latch sessions the watchdog covers or that have open incidents, by session \
                 id: coverage (full, limited or unavailable), the number of open incidents and \
                 the most urgent one. Never names, directories or commands.",
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
                read_only,
            ),
            Self::AcknowledgeAttention => (
                "Acknowledge an attention incident",
                "Records that you are investigating an open incident. Every inbox shows it. It \
                 never resolves the incident, never answers or approves the prompt, and never \
                 silences the person's own alerts. Acknowledging again only refreshes the time.",
                json!({
                    "type": "object",
                    "properties": { "incidentId": { "type": "string", "pattern": "^inc_[A-Za-z0-9_-]{1,96}$" } },
                    "required": ["incidentId"],
                    "additionalProperties": false,
                }),
                json!({
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false,
                }),
            ),
        };
        json!({
            "name": self.name(),
            "title": title,
            "description": description,
            "inputSchema": input,
            "annotations": annotations,
        })
    }

    /// Runs the tool for `destination`, whose grants were already checked.
    pub fn run(
        self,
        backend: &dyn Backend,
        destination: &AttentionDestination,
        arguments: &Map<String, Value>,
    ) -> Result<Value, Failure> {
        let scope = Scope::of(destination);
        match self {
            Self::ListAttention => {
                let args = Arguments::new(
                    arguments,
                    &["status", "categories", "urgencies", "sessions"],
                )?;
                let status = match args.string("status", 16)?.as_deref() {
                    None => None,
                    Some("open") => Some(AttentionStatus::Open),
                    Some("resolved") => Some(AttentionStatus::Resolved),
                    Some(other) => return Err(bad(format!("status: unknown value {other}"))),
                };
                let categories: Vec<AttentionCategory> = args.codes("categories", CATEGORIES)?;
                let urgencies: Vec<AttentionUrgency> = args.codes("urgencies", URGENCIES)?;
                let sessions: Vec<String> = args.codes("sessions", &[])?;
                if let Some(bad_session) = sessions.iter().find(|session| {
                    !session.strip_prefix("ses_").is_some_and(|rest| {
                        !rest.is_empty()
                            && rest.len() <= 64
                            && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())
                    })
                }) {
                    return Err(bad(format!("sessions: not a session id: {bad_session}")));
                }
                let mut list: AttentionList = decode(backend.call(&Request::List {
                    query: ListQuery {
                        status,
                        categories,
                        urgencies,
                        sessions: sessions.clone(),
                    },
                })?)?;
                scope.list(&mut list);
                if !sessions.is_empty() {
                    list.incidents
                        .retain(|incident| sessions.contains(&incident.session_ref));
                }
                Ok(value(&list))
            }
            Self::GetAttention => {
                let args = Arguments::new(arguments, &["incidentId"])?;
                let id = args.id("incidentId", "inc_")?;
                let incident = visible_incident(backend, &scope, &id)?;
                Ok(value(&incident))
            }
            Self::GetAttentionHistory => {
                let args = Arguments::new(arguments, &["page", "limit"])?;
                let mut history: AttentionHistory = decode(backend.call(&Request::History {
                    page: args.string("page", 128)?,
                    limit: Some(args.limit()?.unwrap_or(MAX_PAGE)),
                })?)?;
                history
                    .incidents
                    .retain(|incident| scope.allows(&incident.session_ref));
                Ok(value(&history))
            }
            Self::GetAttentionEvents => {
                let args = Arguments::new(arguments, &["after", "limit"])?;
                let response: AttentionEventsResponse =
                    decode(backend.call(&Request::Events {
                        after: args.string("after", 128)?,
                        limit: Some(args.limit()?.unwrap_or(MAX_PAGE)),
                        wait_ms: 0,
                    })?)?;
                Ok(match response {
                    AttentionEventsResponse::EventsPage(mut page) => {
                        page.events.retain(|event| scope.allows(&event.session_ref));
                        value(&page)
                    }
                    AttentionEventsResponse::GapSnapshot(mut gap) => {
                        scope.list(&mut gap.snapshot);
                        value(&gap)
                    }
                })
            }
            Self::ListSessions => {
                Arguments::new(arguments, &[])?;
                let mut list: AttentionList = decode(backend.call(&Request::List {
                    query: ListQuery::default(),
                })?)?;
                scope.list(&mut list);
                Ok(sessions_document(&list))
            }
            Self::AcknowledgeAttention => {
                let args = Arguments::new(arguments, &["incidentId"])?;
                let id = args.id("incidentId", "inc_")?;
                // Out of scope reads exactly like absent.
                visible_incident(backend, &scope, &id)?;
                let incident: AttentionIncident = decode(backend.call(&Request::Ack {
                    id: id.clone(),
                    note: Some(AttentionNoteCode::Investigating),
                    actor_ref: Some(destination.destination_id.clone()),
                    actor_kind: Some(AttentionActorKind::Agent),
                })?)?;
                if destination.grants.observe_incidents {
                    Ok(value(&incident))
                } else {
                    Ok(json!({
                        "schema": ACKNOWLEDGED_SCHEMA,
                        "protocolVersion": ATTENTION_SCHEMA_VERSION,
                        "incidentId": incident.incident_id,
                        "acknowledged": true,
                    }))
                }
            }
        }
    }
}

/// One incident, or `not_found` when it is absent or outside the scope.
fn visible_incident(
    backend: &dyn Backend,
    scope: &Scope,
    id: &str,
) -> Result<AttentionIncident, Failure> {
    let missing = || Failure::new("not_found", format!("no incident {id}"));
    let incident: AttentionIncident = match backend.call(&Request::Show { id: id.to_owned() }) {
        Ok(found) => decode(found)?,
        Err(failure) if failure.code == "not_found" => return Err(missing()),
        Err(failure) => return Err(failure),
    };
    if !scope.allows(&incident.session_ref) {
        return Err(missing());
    }
    Ok(incident)
}

fn urgency_rank(urgency: AttentionUrgency) -> u8 {
    match urgency {
        AttentionUrgency::ActionRequired => 0,
        AttentionUrgency::Waiting => 1,
        AttentionUrgency::Advisory => 2,
    }
}

/// Coverage, its reason, open incidents and the most urgent one.
type SessionRow<'a> = (Value, Option<Value>, u64, Option<&'a AttentionIncident>);

/// `latch.mcp.sessions/1`: one row per session the watchdog covers or that
/// has an open incident, built only from the list's contract records.
fn sessions_document(list: &AttentionList) -> Value {
    let mut rows: BTreeMap<&str, SessionRow<'_>> = BTreeMap::new();
    for row in &list.coverage {
        rows.insert(
            &row.session_ref,
            (
                value(&row.coverage),
                row.reason.as_ref().map(value),
                0,
                None,
            ),
        );
    }
    for incident in &list.incidents {
        let entry =
            rows.entry(&incident.session_ref)
                .or_insert((json!("unavailable"), None, 0, None));
        entry.2 += 1;
        let better = entry.3.is_none_or(|best| {
            (urgency_rank(incident.urgency), &incident.opened_at)
                < (urgency_rank(best.urgency), &best.opened_at)
        });
        if better {
            entry.3 = Some(incident);
        }
    }
    let sessions: Vec<Value> = rows
        .into_iter()
        .map(|(session, (coverage, reason, open, best))| {
            let mut row = json!({
                "sessionRef": session,
                "coverage": coverage,
                "openIncidents": open,
            });
            if let Some(reason) = reason {
                row["reason"] = reason;
            }
            if let Some(best) = best {
                row["attention"] = value(&AttentionSessionSummary {
                    incident_id: best.incident_id.clone(),
                    category: best.category,
                    summary_code: best.summary_code,
                    since: best.opened_at.clone(),
                });
            }
            row
        })
        .collect();
    json!({
        "schema": SESSIONS_SCHEMA,
        "protocolVersion": ATTENTION_SCHEMA_VERSION,
        "asOf": list.as_of,
        "sessions": sessions,
    })
}

/// The tools `grants` allow, in a fixed order. A tool whose grant is
/// missing is not listed (and is refused if called anyway).
pub fn definitions(grants: &AttentionGrants) -> Vec<Value> {
    ALL.into_iter()
        .filter(|tool| tool.permitted(grants).is_ok())
        .map(Tool::definition)
        .collect()
}
