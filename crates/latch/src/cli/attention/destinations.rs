//! Destination records for MCP clients, and `latch attention destinations`.
//!
//! Every MCP client is a destination of kind `mcp_events` (plan §3.4) that
//! the person creates explicitly. The record holds only filters, grants and
//! health; the client's bearer token is host-private configuration and is
//! kept apart from it, as a SHA-256 digest in
//! `~/.latch/attention/mcp/<destinationId>.sha256` (directory `0700`, file
//! `0600`). The token itself is printed once, when the destination is
//! created, and never stored.
//!
//! A destination created here delivers no events: its `eventTypes`,
//! `categories` and `urgencies` lists are empty. Event subscriptions and
//! delivery (objectives W12 and W13) fill them in; the MCP tools read only
//! `grants`, `filters.allSessions`, `filters.sessions` and `state`.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::client::Link;
use super::ipc::Request;
use super::service::{Service, ServiceError};
use super::{emit, say, Failure};
use crate::attention::contract::{
    AttentionDestination, AttentionDestinationFilters, AttentionDestinationKind,
    AttentionDestinationState, AttentionGrants, ATTENTION_SCHEMA_VERSION,
};
use crate::session::paths::{LatchHome, DIR_MODE, FILE_MODE};

/// The `schema` of `latch attention destinations add --json`.
pub const DESTINATION_CREATED_SCHEMA: &str = "latch.attention.destination-created/1";
/// The `schema` of `destinations show|pause|resume|revoke --json`.
pub const DESTINATION_REPORT_SCHEMA: &str = "latch.attention.destination/1";
/// The `schema` of `destinations list --json`.
pub const DESTINATIONS_REPORT_SCHEMA: &str = "latch.attention.destinations/1";

/// Prefix of an MCP bearer token, so a leaked one is recognizable.
pub const TOKEN_PREFIX: &str = "lmcp_";
/// Random bytes in a token.
const TOKEN_BYTES: usize = 32;
/// Directory under the attention store that holds token digests.
const TOKEN_DIR: &str = "mcp";
/// Most sessions one destination may name (the schema's `maxItems`).
const MAX_FILTER_SESSIONS: usize = 256;

/// A destination just created, with the token shown this once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationCreated {
    /// `latch.attention.destination-created/1`.
    pub schema: String,
    /// Attention contract major version.
    pub protocol_version: u64,
    /// The record.
    pub destination: AttentionDestination,
    /// Bearer token for the loopback HTTP endpoint. Printed only here.
    pub token: String,
}

/// One destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationReport {
    /// `latch.attention.destination/1`.
    pub schema: String,
    /// Attention contract major version.
    pub protocol_version: u64,
    /// The record.
    pub destination: AttentionDestination,
}

/// Every destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationsReport {
    /// `latch.attention.destinations/1`.
    pub schema: String,
    /// Attention contract major version.
    pub protocol_version: u64,
    /// The records.
    pub destinations: Vec<AttentionDestination>,
}

fn token_dir(store: &Path) -> PathBuf {
    store.join(TOKEN_DIR)
}

fn token_path(store: &Path, destination: &str) -> PathBuf {
    token_dir(store).join(format!("{destination}.sha256"))
}

fn digest(token: &str) -> String {
    crate::hex::encode(&Sha256::digest(token.as_bytes()))
}

fn random_hex(bytes: usize) -> Result<String, ServiceError> {
    let mut buffer = vec![0u8; bytes];
    OpenOptions::new()
        .read(true)
        .open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut buffer))
        .map_err(|error| ServiceError::Store(format!("cannot read /dev/urandom: {error}")))?;
    Ok(crate::hex::encode(&buffer))
}

fn write_digest(store: &Path, destination: &str, token: &str) -> std::io::Result<()> {
    let dir = token_dir(store);
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(DIR_MODE))?;
    let path = token_path(store, destination);
    let temporary = dir.join(format!(".{destination}.tmp"));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .open(&temporary)?;
    file.write_all(digest(token).as_bytes())?;
    file.sync_all()?;
    fs::rename(&temporary, &path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(FILE_MODE))
}

fn remove_digest(store: &Path, destination: &str) -> std::io::Result<()> {
    match fs::remove_file(token_path(store, destination)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Constant-time comparison of two equal-length ASCII digests.
fn same(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

fn valid_session_ref(session: &str) -> bool {
    session.strip_prefix("ses_").is_some_and(|rest| {
        !rest.is_empty() && rest.len() <= 64 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

impl Service {
    fn store_dir(&self) -> PathBuf {
        self.attention().with(|engine| engine.dir().to_owned())
    }

    /// Every destination record.
    pub fn destinations(&self) -> Vec<AttentionDestination> {
        self.attention().destinations()
    }

    /// Creates an MCP client destination with the grants given and no
    /// others, and returns it with its bearer token. The reserved grants
    /// (`inspectTerminal`, `controlSession`) are always off.
    pub fn add_mcp_destination(
        &self,
        observe: bool,
        manage: bool,
        all_sessions: bool,
        sessions: &[String],
    ) -> Result<DestinationCreated, ServiceError> {
        if sessions.len() > MAX_FILTER_SESSIONS {
            return Err(ServiceError::Invalid(format!(
                "sessions: at most {MAX_FILTER_SESSIONS}"
            )));
        }
        if let Some(bad) = sessions.iter().find(|session| !valid_session_ref(session)) {
            return Err(ServiceError::Invalid(format!("session {bad}")));
        }
        let mut unique = sessions.to_vec();
        unique.sort();
        unique.dedup();
        let destination = AttentionDestination {
            destination_id: format!("dst_{}", random_hex(12)?),
            kind: AttentionDestinationKind::McpEvents,
            filters: AttentionDestinationFilters {
                all_sessions,
                sessions: if all_sessions { Vec::new() } else { unique },
                categories: Vec::new(),
                urgencies: Vec::new(),
                event_types: Vec::new(),
            },
            grants: AttentionGrants {
                observe_incidents: observe,
                inspect_terminal: false,
                manage_incidents: manage,
                control_session: false,
            },
            state: AttentionDestinationState::Active,
            last_delivery: None,
            failure_count: 0,
        };
        let token = format!("{TOKEN_PREFIX}{}", random_hex(TOKEN_BYTES)?);
        let store = self.store_dir();
        write_digest(&store, &destination.destination_id, &token)
            .map_err(|error| ServiceError::Store(format!("cannot store the token: {error}")))?;
        if let Err(error) = self.attention().put_destination(destination.clone()) {
            let _ = remove_digest(&store, &destination.destination_id);
            return Err(error.into());
        }
        Ok(DestinationCreated {
            schema: DESTINATION_CREATED_SCHEMA.to_owned(),
            protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
            destination,
            token,
        })
    }

    /// Pauses, resumes or revokes a destination. Revoking deletes its
    /// token and outbox at once and is final.
    pub fn set_destination_state(
        &self,
        id: &str,
        state: AttentionDestinationState,
    ) -> Result<DestinationReport, ServiceError> {
        if state == AttentionDestinationState::Failing {
            return Err(ServiceError::Invalid(
                "state: failing is set by delivery, not by a person".to_owned(),
            ));
        }
        let store = self.store_dir();
        let destination = self.attention().with(|engine| {
            let mut destination = engine
                .destinations()
                .into_iter()
                .find(|known| known.destination_id == id)
                .ok_or_else(|| ServiceError::NoDestination(id.to_owned()))?;
            if destination.state == AttentionDestinationState::Revoked {
                return Err(ServiceError::DestinationRevoked(id.to_owned()));
            }
            if state == AttentionDestinationState::Revoked {
                // The token goes first: from here on no request authenticates.
                remove_digest(&store, id).map_err(|error| {
                    ServiceError::Store(format!("cannot delete the token: {error}"))
                })?;
            }
            destination.state = state;
            engine.put_destination(destination.clone())?;
            Ok(destination)
        })?;
        Ok(DestinationReport {
            schema: DESTINATION_REPORT_SCHEMA.to_owned(),
            protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
            destination,
        })
    }

    /// The MCP destination a bearer token belongs to, unless it was
    /// revoked. Paused destinations still authenticate, so the client is
    /// told it is paused instead of being refused as a stranger.
    pub fn authenticate_mcp(&self, token: &str) -> Option<String> {
        if !token.starts_with(TOKEN_PREFIX) || token.len() > 128 {
            return None;
        }
        let presented = digest(token);
        let store = self.store_dir();
        let mut found = None;
        for destination in self.destinations() {
            if destination.kind != AttentionDestinationKind::McpEvents
                || destination.state == AttentionDestinationState::Revoked
            {
                continue;
            }
            let Ok(stored) = fs::read_to_string(token_path(&store, &destination.destination_id))
            else {
                continue;
            };
            // Compare against every record, so timing does not say which.
            if same(stored.trim(), &presented) && found.is_none() {
                found = Some(destination.destination_id);
            }
        }
        found
    }
}

/// One `latch attention destinations` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestinationsAction {
    /// `list`.
    List,
    /// `show <id>`.
    Show {
        /// Destination id.
        id: String,
    },
    /// `add --kind mcp`.
    AddMcp {
        /// `--observe`: read incidents and sessions.
        observe: bool,
        /// `--manage`: acknowledge incidents.
        manage: bool,
        /// `--all-sessions`.
        all_sessions: bool,
        /// `--session`, ids or names.
        sessions: Vec<String>,
    },
    /// `pause`, `resume` or `revoke`.
    SetState {
        /// Destination id.
        id: String,
        /// The new state.
        state: AttentionDestinationState,
    },
}

fn grants_line(grants: &AttentionGrants) -> String {
    let mut names = Vec::new();
    if grants.observe_incidents {
        names.push("observe");
    }
    if grants.manage_incidents {
        names.push("manage");
    }
    if names.is_empty() {
        "no grants".to_owned()
    } else {
        names.join(" + ")
    }
}

fn describe(destination: &AttentionDestination) -> String {
    let kind = serde_json::to_value(destination.kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    let state = serde_json::to_value(destination.state)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    let sessions = if destination.filters.all_sessions {
        "all sessions".to_owned()
    } else if destination.filters.sessions.is_empty() {
        "no sessions".to_owned()
    } else {
        destination.filters.sessions.join(", ")
    };
    format!(
        "{}  {kind}  {state}  {}  {sessions}",
        destination.destination_id,
        grants_line(&destination.grants)
    )
}

fn report(destination: AttentionDestination) -> DestinationReport {
    DestinationReport {
        schema: DESTINATION_REPORT_SCHEMA.to_owned(),
        protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
        destination,
    }
}

/// Runs one `latch attention destinations` subcommand.
pub(super) fn run(
    home: &LatchHome,
    json: bool,
    action: DestinationsAction,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    match action {
        DestinationsAction::List => {
            let destinations: Vec<AttentionDestination> =
                Link::open(home)?.call(&Request::Destinations)?;
            if json {
                return emit(
                    out,
                    &DestinationsReport {
                        schema: DESTINATIONS_REPORT_SCHEMA.to_owned(),
                        protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
                        destinations,
                    },
                );
            }
            if destinations.is_empty() {
                return say(out, "No destinations.");
            }
            for destination in &destinations {
                say(out, &describe(destination))?;
            }
            Ok(())
        }
        DestinationsAction::Show { id } => {
            let destinations: Vec<AttentionDestination> =
                Link::open(home)?.call(&Request::Destinations)?;
            let destination = destinations
                .into_iter()
                .find(|known| known.destination_id == id)
                .ok_or_else(|| {
                    Failure::new("destination_not_found", format!("no destination {id}"))
                })?;
            if json {
                return emit(out, &report(destination));
            }
            say(out, &describe(&destination))
        }
        DestinationsAction::AddMcp {
            observe,
            manage,
            all_sessions,
            sessions,
        } => {
            if all_sessions == !sessions.is_empty() {
                return Err(Failure::new(
                    "usage",
                    "exactly one of --all-sessions or --session <id> (repeatable) is required\n\
                     usage: latch attention destinations add --kind mcp [--observe] [--manage] \
                     (--all-sessions | --session <id>...) [--json]",
                ));
            }
            let sessions = sessions
                .iter()
                .map(|session| super::session_ref(home, session))
                .collect::<Result<Vec<_>, _>>()?;
            let created: DestinationCreated =
                Link::open(home)?.call(&Request::AddMcpDestination {
                    observe,
                    manage,
                    all_sessions,
                    sessions,
                })?;
            if json {
                return emit(out, &created);
            }
            say(out, &describe(&created.destination))?;
            say(
                out,
                &format!(
                    "token: {}\nThis token is shown once. The loopback HTTP endpoint needs it as \
                     `Authorization: Bearer <token>`; `latch mcp --destination {}` (stdio) does not.",
                    created.token, created.destination.destination_id
                ),
            )
        }
        DestinationsAction::SetState { id, state } => {
            let changed: DestinationReport =
                Link::open(home)?.call(&Request::SetDestinationState { id, state })?;
            if json {
                return emit(out, &changed);
            }
            say(out, &describe(&changed.destination))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attention::WatchdogMode;
    use crate::cli::attention::testing::service;

    #[test]
    fn a_new_destination_has_only_the_grants_asked_for_and_a_private_token() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(dir.path(), WatchdogMode::Shadow);
        let created = service
            .add_mcp_destination(true, false, false, &["ses_a1".to_owned()])
            .unwrap();
        let destination = &created.destination;
        assert_eq!(destination.kind, AttentionDestinationKind::McpEvents);
        assert!(destination.grants.observe_incidents);
        assert!(!destination.grants.manage_incidents);
        assert!(!destination.grants.inspect_terminal);
        assert!(!destination.grants.control_session);
        assert!(
            destination.filters.event_types.is_empty(),
            "delivers nothing"
        );
        assert!(created.token.starts_with(TOKEN_PREFIX));

        let path = token_path(dir.path(), &destination.destination_id);
        let stored = fs::read_to_string(&path).unwrap();
        assert!(!stored.contains(&created.token), "only a digest is stored");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(token_dir(dir.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let state = fs::read_to_string(dir.path().join("state.json")).unwrap();
        assert!(!state.contains(&created.token));
        assert!(!state.contains(&stored));

        assert_eq!(
            service.authenticate_mcp(&created.token).as_deref(),
            Some(destination.destination_id.as_str())
        );
        assert_eq!(service.authenticate_mcp("lmcp_wrong"), None);
        assert_eq!(service.authenticate_mcp(""), None);
    }

    #[test]
    fn pause_keeps_the_token_and_revoke_removes_it_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(dir.path(), WatchdogMode::Shadow);
        let created = service.add_mcp_destination(true, true, true, &[]).unwrap();
        let id = created.destination.destination_id.clone();

        service
            .set_destination_state(&id, AttentionDestinationState::Paused)
            .unwrap();
        assert_eq!(service.authenticate_mcp(&created.token), Some(id.clone()));
        service
            .set_destination_state(&id, AttentionDestinationState::Active)
            .unwrap();

        let revoked = service
            .set_destination_state(&id, AttentionDestinationState::Revoked)
            .unwrap();
        assert_eq!(
            revoked.destination.state,
            AttentionDestinationState::Revoked
        );
        assert_eq!(service.authenticate_mcp(&created.token), None);
        assert!(!token_path(dir.path(), &id).exists());
        let again = service
            .set_destination_state(&id, AttentionDestinationState::Active)
            .unwrap_err();
        assert_eq!(again.code(), "destination_revoked");
        assert_eq!(
            service
                .set_destination_state("dst_missing", AttentionDestinationState::Paused)
                .unwrap_err()
                .code(),
            "destination_not_found"
        );
        assert_eq!(
            service
                .set_destination_state(&id, AttentionDestinationState::Failing)
                .unwrap_err()
                .code(),
            "invalid_request"
        );
    }

    #[test]
    fn bad_session_filters_are_refused_and_create_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(dir.path(), WatchdogMode::Shadow);
        for bad in ["/tmp/project", "my session", "ses_", "ses_a/b"] {
            let error = service
                .add_mcp_destination(true, false, false, &[bad.to_owned()])
                .unwrap_err();
            assert_eq!(error.code(), "invalid_request", "{bad}");
        }
        assert!(service.destinations().is_empty());
    }
}
