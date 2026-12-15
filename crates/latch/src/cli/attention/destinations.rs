//! Destination records, and `latch attention destinations`.
//!
//! Three kinds are created here: `mcp_events` (an MCP client, below),
//! `webhook` and `local_stream` (subscriptions, delivered by
//! [`crate::attention::delivery`]). A webhook's URL and signing secret are
//! host-private configuration in `~/.latch/attention/delivery/` (directory
//! `0700`, files `0600`); the secret is printed once, at creation.
//!
//! Every MCP client is a destination of kind `mcp_events` (plan §3.4) that
//! the person creates explicitly. The record holds only filters, grants and
//! health; the client's bearer token is host-private configuration and is
//! kept apart from it, as a SHA-256 digest in
//! `~/.latch/attention/mcp/<destinationId>.sha256` (directory `0700`, file
//! `0600`). The token itself is printed once, when the destination is
//! created, and never stored.
//!
//! An MCP destination created here delivers no events: its `eventTypes`,
//! `categories` and `urgencies` lists are empty. The first MCP Events
//! subscription fills them with defaults
//! ([`crate::attention::delivery::mcp_events::fill_default_filters`]); the
//! MCP tools read only `grants`, `filters.allSessions`, `filters.sessions`
//! and `state`.
//!
//! **Stages.** A push destination's delivery has four stages: accepted by
//! the transport, shown in the intended context, a turn started without a
//! prompt, and a person notified. Latch can only ever confirm the first;
//! `destinations show` reports the others as not observable by Latch and
//! points to the guide for checking them by hand.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::client::Link;
use super::ipc::Request;
use super::service::{Service, ServiceError};
use super::{emit, say, Failure};
use crate::attention::contract::{
    AttentionCategory, AttentionDeliveryFailure, AttentionDeliveryOutcome, AttentionDeliveryStage,
    AttentionDestination, AttentionDestinationFilters, AttentionDestinationKind,
    AttentionDestinationState, AttentionEvent, AttentionEventType, AttentionEventsResponse,
    AttentionGrants, AttentionUrgency, ATTENTION_SCHEMA_VERSION,
};
use crate::attention::delivery::{self, files as delivery_files, webhook};
use crate::attention::Clock;
use crate::session::paths::{LatchHome, DIR_MODE, FILE_MODE};

/// The `schema` of `latch attention destinations add --json`.
pub const DESTINATION_CREATED_SCHEMA: &str = "latch.attention.destination-created/1";
/// The `schema` of `destinations show|pause|resume|revoke --json`.
pub const DESTINATION_REPORT_SCHEMA: &str = "latch.attention.destination/1";
/// The `schema` of `destinations list --json`.
pub const DESTINATIONS_REPORT_SCHEMA: &str = "latch.attention.destinations/1";
/// The `schema` of `destinations test --json`.
pub const DESTINATION_TEST_SCHEMA: &str = "latch.attention.destination-test/1";
/// The guide for the stages Latch cannot observe.
pub const STAGES_GUIDE: &str = "docs/ASSISTANT_DELIVERY.md#checking-the-stages-latch-cannot-see";

/// The delivery stages of a push destination, as far as Latch can know them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryStages {
    /// When the receiver last accepted a delivery (HTTP 2xx), and which.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_accepted_at: Option<String>,
    /// The event it accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_accepted_event: Option<String>,
    /// Stages only the receiver can see: `in_context`, `turn_initiated`,
    /// `human_notified`.
    pub not_observable: Vec<AttentionDeliveryStage>,
    /// Where checking them by hand is described.
    pub guide: String,
}

fn stages(destination: &AttentionDestination) -> Option<DeliveryStages> {
    if !matches!(
        destination.kind,
        AttentionDestinationKind::Webhook | AttentionDestinationKind::McpEvents
    ) {
        return None;
    }
    let accepted = destination
        .last_delivery
        .as_ref()
        .filter(|last| last.outcome == AttentionDeliveryOutcome::Accepted);
    Some(DeliveryStages {
        transport_accepted_at: accepted.map(|last| last.at.clone()),
        transport_accepted_event: accepted.map(|last| last.event_id.clone()),
        not_observable: vec![
            AttentionDeliveryStage::InContext,
            AttentionDeliveryStage::TurnInitiated,
            AttentionDeliveryStage::HumanNotified,
        ],
        guide: STAGES_GUIDE.to_owned(),
    })
}

/// How long `destinations test` waits for a webhook to answer.
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// `mcp_events`: bearer token for the loopback HTTP endpoint. Printed
    /// only here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// `webhook`: the signing secret (`whsec_…`). Printed only here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// `webhook`: where it is sent, without query or user information.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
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
    /// `webhook`: where it is sent, without query or user information.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// `webhook`: whether plain HTTP and local addresses are allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_testing: Option<bool>,
    /// `webhook` and `mcp_events`: when the next retry is due, while one
    /// is scheduled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<String>,
    /// `mcp_events`: the MCP Events subscription, if it ever had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<super::mcp::events::SubscriptionReport>,
    /// `webhook` and `mcp_events`: what Latch knows of each stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stages: Option<DeliveryStages>,
}

/// What `destinations test` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationTestReport {
    /// `latch.attention.destination-test/1`.
    pub schema: String,
    /// Attention contract major version.
    pub protocol_version: u64,
    /// The destination.
    pub destination_id: String,
    /// The synthetic event (`synthetic: true`).
    pub event: AttentionEvent,
    /// `accepted` or `failed` for a webhook; `queued` for a local stream,
    /// whose next read returns it.
    pub outcome: String,
    /// Furthest stage confirmed: only `transport_accepted` is ever known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<AttentionDeliveryStage>,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<AttentionDeliveryFailure>,
    /// The HTTP status the webhook answered with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
}

/// A `webhook` or `local_stream` destination to create.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewDestination {
    /// `webhook` or `local_stream`.
    pub kind: AttentionDestinationKind,
    /// `webhook`: the HTTPS URL.
    #[serde(default)]
    pub url: Option<String>,
    /// `webhook`: allow plain HTTP and loopback or private addresses.
    #[serde(default)]
    pub allow_local_testing: bool,
    /// `observeIncidents`. Nothing is delivered without it.
    pub observe: bool,
    /// Every session, present and future.
    pub all_sessions: bool,
    /// Only these sessions.
    #[serde(default)]
    pub sessions: Vec<String>,
    /// Only these categories.
    pub categories: Vec<AttentionCategory>,
    /// Only these urgencies.
    pub urgencies: Vec<AttentionUrgency>,
    /// Only these event types.
    pub event_types: Vec<AttentionEventType>,
}

/// One read of a `local_stream` destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamPage {
    /// A synthetic event `destinations test` queued, first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<AttentionEvent>,
    /// The events (filtered) or a gap with a filtered snapshot.
    pub response: AttentionEventsResponse,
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

pub(crate) fn valid_session_ref(session: &str) -> bool {
    session.strip_prefix("ses_").is_some_and(|rest| {
        !rest.is_empty() && rest.len() <= 64 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// Event filters an MCP destination is created with. An empty list means
/// "not chosen": the first `events/subscribe` fills it with the default.
#[derive(Debug, Clone, Copy, Default)]
pub struct McpFilters<'a> {
    /// `--category`.
    pub categories: &'a [AttentionCategory],
    /// `--urgency`.
    pub urgencies: &'a [AttentionUrgency],
    /// `--event-type`.
    pub event_types: &'a [AttentionEventType],
}

/// The values once each, in the order given.
fn unique_in_order<T: PartialEq + Copy>(values: &[T]) -> Vec<T> {
    let mut kept: Vec<T> = Vec::new();
    for value in values {
        if !kept.contains(value) {
            kept.push(*value);
        }
    }
    kept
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
        self.add_mcp_destination_filtered(
            observe,
            manage,
            all_sessions,
            sessions,
            McpFilters::default(),
        )
    }

    /// [`Self::add_mcp_destination`] with event filters a person chose.
    /// Lists left empty get the defaults at the first `events/subscribe`;
    /// lists given are kept as they are.
    pub fn add_mcp_destination_filtered(
        &self,
        observe: bool,
        manage: bool,
        all_sessions: bool,
        sessions: &[String],
        filters: McpFilters<'_>,
    ) -> Result<DestinationCreated, ServiceError> {
        if filters.categories.contains(&AttentionCategory::Unknown) {
            return Err(ServiceError::Invalid("categories".to_owned()));
        }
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
                categories: unique_in_order(filters.categories),
                urgencies: unique_in_order(filters.urgencies),
                event_types: unique_in_order(filters.event_types),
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
            token: Some(token),
            secret: None,
            endpoint: None,
        })
    }

    fn notify_delivery(&self) {
        if let Some(delivery) = self.delivery() {
            delivery.changed();
        }
    }

    /// Creates a `webhook` or `local_stream` destination with exactly the
    /// filters given. It starts at the journal's current end: nothing
    /// recorded before it existed is sent. A webhook's signing secret is
    /// returned this once.
    pub fn add_destination(
        &self,
        new: &NewDestination,
    ) -> Result<DestinationCreated, ServiceError> {
        let (url, secret) = match new.kind {
            AttentionDestinationKind::Webhook => {
                let url = new.url.as_deref().ok_or_else(|| {
                    ServiceError::Invalid("url: a webhook needs --url".to_owned())
                })?;
                webhook::parse_target(url, new.allow_local_testing)
                    .map_err(|error| ServiceError::Invalid(format!("url: {error}")))?;
                let secret = webhook::new_secret().map_err(|error| {
                    ServiceError::Store(format!("cannot make a secret: {error}"))
                })?;
                (Some(url.to_owned()), Some(secret))
            }
            AttentionDestinationKind::LocalStream => {
                if new.url.is_some() || new.allow_local_testing {
                    return Err(ServiceError::Invalid(
                        "url: a local stream has no URL".to_owned(),
                    ));
                }
                (None, None)
            }
            _ => {
                return Err(ServiceError::Invalid(
                    "kind: this request creates webhook and local_stream destinations".to_owned(),
                ))
            }
        };
        if !new.observe {
            return Err(ServiceError::Invalid(
                "grants: a subscription receives incident metadata only with --observe".to_owned(),
            ));
        }
        if new.all_sessions == !new.sessions.is_empty() {
            return Err(ServiceError::Invalid(
                "sessions: exactly one of allSessions or sessions".to_owned(),
            ));
        }
        if new.sessions.len() > MAX_FILTER_SESSIONS {
            return Err(ServiceError::Invalid(format!(
                "sessions: at most {MAX_FILTER_SESSIONS}"
            )));
        }
        if let Some(bad) = new
            .sessions
            .iter()
            .find(|session| !valid_session_ref(session))
        {
            return Err(ServiceError::Invalid(format!("session {bad}")));
        }
        if new.categories.contains(&AttentionCategory::Unknown) {
            return Err(ServiceError::Invalid("categories".to_owned()));
        }
        let unique = |mut values: Vec<String>| {
            values.sort();
            values.dedup();
            values
        };
        let mut categories = new.categories.clone();
        categories.dedup();
        let mut urgencies = new.urgencies.clone();
        urgencies.dedup();
        let mut event_types = new.event_types.clone();
        event_types.dedup();
        let destination = AttentionDestination {
            destination_id: format!("dst_{}", random_hex(12)?),
            kind: new.kind,
            filters: AttentionDestinationFilters {
                all_sessions: new.all_sessions,
                sessions: unique(new.sessions.clone()),
                categories,
                urgencies,
                event_types,
            },
            grants: AttentionGrants {
                observe_incidents: true,
                inspect_terminal: false,
                manage_incidents: false,
                control_session: false,
            },
            state: AttentionDestinationState::Active,
            last_delivery: None,
            failure_count: 0,
        };
        let id = destination.destination_id.clone();
        let store = self.store_dir();
        if let (Some(url), Some(secret)) = (&url, &secret) {
            delivery_files::write_webhook(
                &store,
                &id,
                &delivery_files::WebhookConfig {
                    url: url.clone(),
                    secret: secret.clone(),
                    allow_local_testing: new.allow_local_testing,
                },
            )
            .map_err(|error| ServiceError::Store(format!("cannot store the secret: {error}")))?;
        }
        let created = self.attention().with(|engine| {
            engine.put_destination(destination.clone())?;
            // Start at the end of the journal: no history is replayed.
            let as_of = engine.stats().as_of;
            engine.set_outbox_cursor(&id, &as_of)
        });
        if let Err(error) = created {
            let _ = self.attention().remove_destination(&id);
            let _ = delivery_files::remove_all(&store, &id);
            return Err(error.into());
        }
        self.notify_delivery();
        Ok(DestinationCreated {
            schema: DESTINATION_CREATED_SCHEMA.to_owned(),
            protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
            destination,
            token: None,
            endpoint: url.as_deref().map(webhook::redact_url),
            secret,
        })
    }

    fn destination(&self, id: &str) -> Result<AttentionDestination, ServiceError> {
        self.destinations()
            .into_iter()
            .find(|known| known.destination_id == id)
            .ok_or_else(|| ServiceError::NoDestination(id.to_owned()))
    }

    /// One destination, with the host-private facts that are safe to show:
    /// a webhook's endpoint without query or credentials, and its next
    /// retry. Never the secret.
    pub fn show_destination(&self, id: &str) -> Result<DestinationReport, ServiceError> {
        let destination = self.destination(id)?;
        let mut report = report(destination);
        if report.destination.kind == AttentionDestinationKind::Webhook {
            let store = self.store_dir();
            if let Ok(Some(config)) = delivery_files::read_webhook(&store, id) {
                report.endpoint = Some(webhook::redact_url(&config.url));
                report.local_testing = Some(config.allow_local_testing);
            }
            report.next_attempt_at = delivery_files::read_progress(&store, id)
                .next_attempt_ms
                .map(crate::attention::clock::rfc3339);
        }
        if report.destination.kind == AttentionDestinationKind::McpEvents {
            report.subscription = self.subscription_report(id);
            if report.subscription.is_some() {
                report.next_attempt_at = delivery_files::read_progress(&self.store_dir(), id)
                    .next_attempt_ms
                    .map(crate::attention::clock::rfc3339);
            }
        }
        Ok(report)
    }

    /// Sends a synthetic event (`synthetic: true`) to a webhook now, outside
    /// its outbox and retry schedule, or queues one for a local stream's
    /// next read. Changes nothing in the destination's record.
    pub async fn test_destination(&self, id: &str) -> Result<DestinationTestReport, ServiceError> {
        let destination = self.destination(id)?;
        if destination.state == AttentionDestinationState::Revoked {
            return Err(ServiceError::DestinationRevoked(id.to_owned()));
        }
        let clock = crate::attention::SystemClock;
        let as_of = self.attention().stats().as_of;
        let event = delivery::synthetic_event(&destination, &as_of, clock.now_ms())
            .map_err(|error| ServiceError::Store(error.to_string()))?;
        let store = self.store_dir();
        if destination.kind == AttentionDestinationKind::McpEvents {
            let now = self.attention().with(|engine| engine.now_ms());
            let live = delivery_files::read_subscription(&store, id)
                .ok()
                .flatten()
                .is_some_and(|subscription| subscription.live(now));
            if !live {
                return Err(ServiceError::Invalid(format!(
                    "destination {id} has no live MCP Events subscription; ask the assistant \
                     to subscribe to attention.event first"
                )));
            }
        }
        let mut report = DestinationTestReport {
            schema: DESTINATION_TEST_SCHEMA.to_owned(),
            protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
            destination_id: id.to_owned(),
            event: event.clone(),
            outcome: "queued".to_owned(),
            stage: None,
            failure: None,
            http_status: None,
        };
        match destination.kind {
            AttentionDestinationKind::Webhook | AttentionDestinationKind::McpEvents => {
                let sent = delivery::send_once(
                    &store,
                    id,
                    &event,
                    &clock,
                    TEST_TIMEOUT,
                    Arc::new(webhook::SystemResolver),
                )
                .await;
                match sent {
                    Ok(status) => {
                        report.outcome = serde_name(AttentionDeliveryOutcome::Accepted);
                        report.stage = Some(AttentionDeliveryStage::TransportAccepted);
                        report.http_status = Some(status);
                    }
                    Err(failure) => {
                        report.outcome = serde_name(AttentionDeliveryOutcome::Failed);
                        report.failure = Some(failure.class);
                        report.http_status = failure
                            .reason
                            .strip_prefix("HTTP ")
                            .and_then(|status| status.parse().ok());
                    }
                }
            }
            AttentionDestinationKind::LocalStream => {
                delivery_files::write_test_event(&store, id, &event)
                    .map_err(|error| ServiceError::Store(error.to_string()))?;
            }
            _ => {
                return Err(ServiceError::Invalid(
                    "kind: test sends to webhook, mcp_events and local_stream destinations"
                        .to_owned(),
                ))
            }
        }
        Ok(report)
    }

    /// One read of a `local_stream` destination: see
    /// [`delivery::stream_read`]. Paused and revoked destinations are
    /// refused at once.
    pub fn stream_read(
        &self,
        id: &str,
        ack: Option<&str>,
        limit: Option<usize>,
    ) -> Result<StreamPage, ServiceError> {
        let destination = self.destination(id)?;
        if destination.kind != AttentionDestinationKind::LocalStream {
            return Err(ServiceError::Invalid(format!(
                "destination {id} is not a local stream"
            )));
        }
        match destination.state {
            AttentionDestinationState::Revoked => {
                return Err(ServiceError::DestinationRevoked(id.to_owned()))
            }
            AttentionDestinationState::Paused => {
                return Err(ServiceError::DestinationPaused(id.to_owned()))
            }
            _ => {}
        }
        let limit = limit
            .unwrap_or(super::service::DEFAULT_EVENTS_LIMIT)
            .clamp(1, super::service::MAX_EVENTS_LIMIT);
        let (test, response) = delivery::stream_read(self.attention(), &destination, ack, limit)?;
        Ok(StreamPage { test, response })
    }

    /// Like [`Self::stream_read`], waiting up to `wait` for news.
    pub async fn stream(
        &self,
        id: &str,
        ack: Option<&str>,
        limit: Option<usize>,
        wait: Duration,
    ) -> Result<StreamPage, ServiceError> {
        let wait = wait.min(super::service::MAX_EVENTS_WAIT);
        let mut live = self.attention().subscribe_events();
        let deadline = Instant::now() + wait;
        let mut ack = ack.map(str::to_owned);
        loop {
            let page = self.stream_read(id, ack.as_deref(), limit)?;
            // The acknowledgement is stored; do not repeat it.
            ack = None;
            let quiet = page.test.is_none()
                && matches!(&page.response, AttentionEventsResponse::EventsPage(events) if events.events.is_empty());
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !quiet || remaining.is_zero() {
                return Ok(page);
            }
            let _ =
                tokio::time::timeout(remaining.min(Duration::from_millis(250)), live.recv()).await;
        }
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
                // The token and the secret go first: from here on no request
                // authenticates and nothing can be signed.
                remove_digest(&store, id).map_err(|error| {
                    ServiceError::Store(format!("cannot delete the token: {error}"))
                })?;
                delivery_files::remove_all(&store, id).map_err(|error| {
                    ServiceError::Store(format!("cannot delete the secret: {error}"))
                })?;
            }
            if state == AttentionDestinationState::Active
                && destination.state != AttentionDestinationState::Active
            {
                // Resuming retries now instead of at the end of a backoff.
                let mut progress = delivery_files::read_progress(&store, id);
                if progress.next_attempt_ms.take().is_some() {
                    let _ = delivery_files::write_progress(&store, id, &progress);
                }
            }
            destination.state = state;
            engine.put_destination(destination.clone())?;
            Ok(destination)
        })?;
        // Tasks of paused or revoked destinations end now, in-flight
        // requests included.
        self.notify_delivery();
        Ok(report(destination))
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
        /// `--url`: refused, an MCP destination has no URL of its own.
        url: Option<String>,
        /// `--allow-local-testing`: refused for the same reason.
        allow_local_testing: bool,
        /// `--category`; empty means the default at subscribe.
        categories: Vec<AttentionCategory>,
        /// `--urgency`; empty means the default at subscribe.
        urgencies: Vec<AttentionUrgency>,
        /// `--event-type`; empty means the default at subscribe.
        event_types: Vec<AttentionEventType>,
    },
    /// `add --kind webhook` or `add --kind local_stream`. Empty category,
    /// urgency and event type lists mean the defaults: every category,
    /// `action_required` and `advisory`, every event type.
    AddSubscription {
        /// The destination, with the sessions as given (ids or names).
        new: NewDestination,
        /// `--manage`, which a subscription cannot hold: refused.
        manage: bool,
    },
    /// `test <id>`.
    Test {
        /// Destination id.
        id: String,
    },
    /// `pause`, `resume` or `revoke`.
    SetState {
        /// Destination id.
        id: String,
        /// The new state.
        state: AttentionDestinationState,
    },
}

/// Every category a subscription takes by default.
pub const DEFAULT_CATEGORIES: [AttentionCategory; 6] = [
    AttentionCategory::NeedsInput,
    AttentionCategory::SignInRequired,
    AttentionCategory::ConnectionProblem,
    AttentionCategory::RateLimited,
    AttentionCategory::AgentStopped,
    AttentionCategory::PossiblyStalled,
];
/// The urgencies a subscription takes by default: `waiting` is status only.
pub const DEFAULT_URGENCIES: [AttentionUrgency; 2] =
    [AttentionUrgency::ActionRequired, AttentionUrgency::Advisory];
/// Every event type.
pub const DEFAULT_EVENT_TYPES: [AttentionEventType; 4] = [
    AttentionEventType::Opened,
    AttentionEventType::Updated,
    AttentionEventType::Acknowledged,
    AttentionEventType::Resolved,
];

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
    let mut line = format!(
        "{}  {kind}  {state}  {}  {sessions}",
        destination.destination_id,
        grants_line(&destination.grants)
    );
    if let Some(last) = &destination.last_delivery {
        let outcome = match (last.outcome, last.failure) {
            (AttentionDeliveryOutcome::Failed, Some(failure)) => {
                format!("failed ({})", serde_name(failure).replace('_', " "))
            }
            (outcome, _) => serde_name(outcome),
        };
        line.push_str(&format!("  last delivery {outcome} at {}", last.at));
    }
    if destination.failure_count > 0 {
        line.push_str(&format!(
            "  {} failed attempt(s)",
            destination.failure_count
        ));
    }
    line
}

fn describe_report(report: &DestinationReport) -> String {
    let destination = &report.destination;
    let mut lines = vec![describe(destination)];
    if destination.kind != AttentionDestinationKind::McpEvents
        || !destination.filters.categories.is_empty()
        || !destination.filters.urgencies.is_empty()
        || !destination.filters.event_types.is_empty()
    {
        let filters = &destination.filters;
        let names = |values: Vec<String>| {
            if values.is_empty() {
                "nothing".to_owned()
            } else {
                values.join(", ")
            }
        };
        lines.push(format!(
            "  categories: {}\n  urgencies: {}\n  events: {}",
            names(
                filters
                    .categories
                    .iter()
                    .map(|value| serde_name(*value))
                    .collect()
            ),
            names(
                filters
                    .urgencies
                    .iter()
                    .map(|value| serde_name(*value))
                    .collect()
            ),
            names(
                filters
                    .event_types
                    .iter()
                    .map(|value| serde_name(*value))
                    .collect()
            ),
        ));
    }
    if let Some(endpoint) = &report.endpoint {
        let testing = if report.local_testing == Some(true) {
            " (local testing: plain HTTP and local addresses allowed)"
        } else {
            ""
        };
        lines.push(format!("  endpoint: {endpoint}{testing}"));
    }
    if let Some(subscription) = &report.subscription {
        let status = serde_name(subscription.status);
        let mut line = format!("  subscription: {} {status}", subscription.id);
        match subscription.status {
            delivery_files::SubscriptionStatus::Active => {
                line.push_str(&format!(
                    ", refresh due before {}",
                    subscription.refresh_before
                ));
                if let Some(host) = &subscription.callback_host {
                    line.push_str(&format!(", callback host {host}"));
                }
            }
            delivery_files::SubscriptionStatus::Lapsed => line.push_str(&format!(
                " (not refreshed before {}): nothing is sent until the assistant \
                 subscribes again; what it missed is sent then, minus what has resolved",
                subscription.refresh_before
            )),
            delivery_files::SubscriptionStatus::Gone => line.push_str(
                ": the assistant answered 410 Gone; nothing is sent until it subscribes again",
            ),
            delivery_files::SubscriptionStatus::Unsubscribed => {
                line.push_str(": the assistant unsubscribed")
            }
        }
        if let Some(session) = &subscription.session_ref {
            line.push_str(&format!(", only {session}"));
        }
        lines.push(line);
    } else if destination.kind == AttentionDestinationKind::McpEvents {
        lines.push(
            "  subscription: none; the assistant has not subscribed to attention.event".to_owned(),
        );
    }
    if let Some(at) = &report.next_attempt_at {
        lines.push(format!("  next retry: {at}"));
    }
    if let Some(stages) = &report.stages {
        let accepted = match (
            &stages.transport_accepted_at,
            &stages.transport_accepted_event,
        ) {
            (Some(at), Some(event)) => format!("yes, last at {at} ({event})"),
            _ => "nothing accepted yet".to_owned(),
        };
        lines.push(format!(
            "  stages:\n    accepted by transport: {accepted}\n    \
             in the intended chat: not observable by Latch\n    \
             turn started without a prompt: not observable by Latch\n    \
             person notified: not observable by Latch\n    \
             (check those by hand: {})",
            stages.guide
        ));
    }
    if destination.state == AttentionDestinationState::Failing {
        lines.push(
            "  failing: deliveries keep failing; retried every 10 minutes. \
             Check the receiver, then `destinations test`."
                .to_owned(),
        );
    }
    lines.join("\n")
}

fn report(destination: AttentionDestination) -> DestinationReport {
    DestinationReport {
        schema: DESTINATION_REPORT_SCHEMA.to_owned(),
        protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
        stages: stages(&destination),
        destination,
        endpoint: None,
        local_testing: None,
        next_attempt_at: None,
        subscription: None,
    }
}

fn serde_name<T: Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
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
            let link = Link::open(home)?;
            let shown: DestinationReport = link.call(&Request::ShowDestination { id })?;
            if json {
                return emit(out, &shown);
            }
            say(out, &describe_report(&shown))?;
            if shown.destination.kind == AttentionDestinationKind::Webhook {
                let stats: super::service::StatsReport = link.call(&Request::Stats)?;
                if stats.mode != "on" {
                    say(
                        out,
                        &format!(
                            "  delivery waits: the watchdog is in {} mode, which notifies nobody \
                             (`latch config attention.watchdog on`)",
                            stats.mode
                        ),
                    )?;
                }
            }
            Ok(())
        }
        DestinationsAction::AddSubscription { mut new, manage } => {
            if manage {
                return Err(Failure::new(
                    "usage",
                    "--manage is for MCP clients; a webhook or local stream only receives events",
                ));
            }
            if new.all_sessions == !new.sessions.is_empty() {
                return Err(Failure::new(
                    "usage",
                    "exactly one of --all-sessions or --session <id> (repeatable) is required\n\
                     usage: latch attention destinations add --kind webhook|local_stream --observe \
                     (--all-sessions | --session <id>...) [--url URL] [--json]",
                ));
            }
            if !new.observe {
                return Err(Failure::new(
                    "usage",
                    "a subscription is sent incident metadata only with --observe; \
                     nothing is shared by default",
                ));
            }
            new.sessions = new
                .sessions
                .iter()
                .map(|session| super::session_ref(home, session))
                .collect::<Result<Vec<_>, _>>()?;
            if new.categories.is_empty() {
                new.categories = DEFAULT_CATEGORIES.to_vec();
            }
            if new.urgencies.is_empty() {
                new.urgencies = DEFAULT_URGENCIES.to_vec();
            }
            if new.event_types.is_empty() {
                new.event_types = DEFAULT_EVENT_TYPES.to_vec();
            }
            let created: DestinationCreated =
                Link::open(home)?.call(&Request::AddDestination { new })?;
            if json {
                return emit(out, &created);
            }
            say(out, &describe(&created.destination))?;
            if let Some(endpoint) = &created.endpoint {
                say(out, &format!("endpoint: {endpoint}"))?;
            }
            match &created.secret {
                Some(secret) => say(
                    out,
                    &format!(
                        "secret: {secret}\nThis signing secret is shown once. Verify each request's \
                         webhook-signature with it (Standard Webhooks); see docs/INTEGRATIONS.md."
                    ),
                ),
                None => say(
                    out,
                    &format!(
                        "Read it with `latch attention watch --destination {} --json`.",
                        created.destination.destination_id
                    ),
                ),
            }
        }
        DestinationsAction::Test { id } => {
            let tested: DestinationTestReport =
                Link::open(home)?.call(&Request::TestDestination { id })?;
            let detail = match (&tested.failure, tested.http_status) {
                (Some(failure), Some(status)) => {
                    format!(
                        " ({}, HTTP {status})",
                        serde_name(*failure).replace('_', " ")
                    )
                }
                (Some(failure), None) => format!(" ({})", serde_name(*failure).replace('_', " ")),
                (None, Some(status)) => format!(" (HTTP {status})"),
                (None, None) => String::new(),
            };
            if tested.outcome == "failed" {
                // Under --json the error document says it; the exit status
                // is 1 either way.
                if !json {
                    say(
                        out,
                        &format!("test event {} failed{detail}", tested.event.event_id),
                    )?;
                }
                return Err(Failure::new(
                    "delivery_failed",
                    format!(
                        "the test event to {} was not accepted{detail}",
                        tested.destination_id
                    ),
                ));
            }
            if json {
                return emit(out, &tested);
            }
            say(
                out,
                &format!(
                    "test event {} {}{detail}",
                    tested.event.event_id, tested.outcome
                ),
            )?;
            if tested.stage == Some(AttentionDeliveryStage::TransportAccepted) {
                say(
                    out,
                    &format!(
                        "Latch can confirm only that the transport accepted it. Whether it \
                         reached the intended chat, started a turn and notified you is not \
                         observable by Latch: {STAGES_GUIDE}"
                    ),
                )?;
            }
            Ok(())
        }
        DestinationsAction::AddMcp {
            observe,
            manage,
            all_sessions,
            sessions,
            url,
            allow_local_testing,
            categories,
            urgencies,
            event_types,
        } => {
            if url.is_some() || allow_local_testing {
                return Err(Failure::new(
                    "invalid_request",
                    "an MCP destination has no URL of its own: --url and --allow-local-testing \
                     apply to webhook destinations only",
                ));
            }
            if all_sessions == !sessions.is_empty() {
                return Err(Failure::new(
                    "usage",
                    "exactly one of --all-sessions or --session <id> (repeatable) is required\n\
                     usage: latch attention destinations add --kind mcp [--observe] [--manage] \
                     (--all-sessions | --session <id>...) [--category <c>...] [--urgency <u>...] \
                     [--event-type <e>...] [--json]",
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
                    categories,
                    urgencies,
                    event_types,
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
                    created.token.as_deref().unwrap_or_default(),
                    created.destination.destination_id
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
        let token = created.token.clone().unwrap();
        assert_eq!(destination.kind, AttentionDestinationKind::McpEvents);
        assert!(destination.grants.observe_incidents);
        assert!(!destination.grants.manage_incidents);
        assert!(!destination.grants.inspect_terminal);
        assert!(!destination.grants.control_session);
        assert!(
            destination.filters.event_types.is_empty(),
            "delivers nothing"
        );
        assert!(token.starts_with(TOKEN_PREFIX));

        let path = token_path(dir.path(), &destination.destination_id);
        let stored = fs::read_to_string(&path).unwrap();
        assert!(!stored.contains(&token), "only a digest is stored");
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
        assert!(!state.contains(&token));
        assert!(!state.contains(&stored));

        assert_eq!(
            service.authenticate_mcp(&token).as_deref(),
            Some(destination.destination_id.as_str())
        );
        assert_eq!(service.authenticate_mcp("lmcp_wrong"), None);
        assert_eq!(service.authenticate_mcp(""), None);
    }

    #[test]
    fn the_view_reports_each_stage_and_the_subscription_separately() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(dir.path(), WatchdogMode::On);
        let id = service
            .add_mcp_destination(true, false, true, &[])
            .unwrap()
            .destination
            .destination_id;
        let shown = service.show_destination(&id).unwrap();
        let text = describe_report(&shown);
        assert!(text.contains("subscription: none"), "{text}");
        assert!(
            text.contains("accepted by transport: nothing accepted yet"),
            "{text}"
        );
        for stage in [
            "in the intended chat: not observable by Latch",
            "turn started without a prompt: not observable by Latch",
            "person notified: not observable by Latch",
            STAGES_GUIDE,
        ] {
            assert!(text.contains(stage), "{stage} in {text}");
        }
        let now = service.attention().with(|engine| engine.now_ms());
        delivery_files::write_subscription(
            dir.path(),
            &id,
            &delivery_files::McpSubscription {
                id: "sub_0123".to_owned(),
                name: "attention.event".to_owned(),
                arguments: Default::default(),
                url: "https://connectors.api.openai.com/opaque/path?x=1".to_owned(),
                secret: "whsec_c2VjcmV0c2VjcmV0c2VjcmV0c2VjcmV0".to_owned(),
                allow_local_testing: false,
                status: delivery_files::SubscriptionStatus::Active,
                subscribed_at_ms: now,
                refreshed_at_ms: now,
                refresh_before_ms: now + 3_600_000,
                ended_at_ms: None,
            },
        )
        .unwrap();
        let mut shown = service.show_destination(&id).unwrap();
        shown.stages = stages(&AttentionDestination {
            last_delivery: Some(crate::attention::contract::AttentionLastDelivery {
                event_id: "evt_1".to_owned(),
                at: "2026-12-14T16:00:00.000Z".to_owned(),
                outcome: AttentionDeliveryOutcome::Accepted,
                stage: Some(AttentionDeliveryStage::TransportAccepted),
                failure: None,
            }),
            ..shown.destination.clone()
        });
        let text = describe_report(&shown);
        assert!(text.contains("subscription: sub_0123 active"), "{text}");
        assert!(
            text.contains("callback host connectors.api.openai.com"),
            "{text}"
        );
        assert!(
            !text.contains("opaque") && !text.contains("whsec_"),
            "{text}"
        );
        assert!(
            text.contains("accepted by transport: yes, last at 2026-12-14T16:00:00.000Z (evt_1)"),
            "{text}"
        );
        let json = serde_json::to_string(&shown).unwrap();
        assert!(
            json.contains(
                "\"notObservable\":[\"in_context\",\"turn_initiated\",\"human_notified\"]"
            ),
            "{json}"
        );
        assert!(
            !json.contains("whsec_") && !json.contains("opaque"),
            "{json}"
        );
    }

    #[test]
    fn pause_keeps_the_token_and_revoke_removes_it_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(dir.path(), WatchdogMode::Shadow);
        let created = service.add_mcp_destination(true, true, true, &[]).unwrap();
        let id = created.destination.destination_id.clone();
        let token = created.token.clone().unwrap();

        service
            .set_destination_state(&id, AttentionDestinationState::Paused)
            .unwrap();
        assert_eq!(service.authenticate_mcp(&token), Some(id.clone()));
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
        assert_eq!(service.authenticate_mcp(&token), None);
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
