//! Host-private delivery files under `~/.latch/attention/delivery/`.
//!
//! The destination record (`state.json`) holds only what the contract
//! allows: filters, grants, state and health. Everything else a destination
//! needs is host-private and lives here, in a directory `0700` with files
//! `0600`:
//!
//! - `<destinationId>.webhook.json`: the webhook URL, its signing secret and
//!   the local-testing flag. Written once at creation, read by the delivery
//!   task, deleted on revocation. Never printed after creation.
//! - `<destinationId>.progress.json`: the retry schedule (attempts, first
//!   failure, next attempt) and, per incident, the last revision delivered,
//!   so an owner restart resumes where it stopped.
//! - `<destinationId>.test.json`: a synthetic event `destinations test`
//!   queued for a `local_stream` reader.
//! - `<destinationId>.mcp-events.json`: an `mcp_events` destination's
//!   MCP Events subscription ([`McpSubscription`]): the callback URL and
//!   signing secret the assistant gave at `events/subscribe`, its refresh
//!   deadline and its status. The URL and secret are wiped as soon as the
//!   subscription ends (unsubscribed, lapsed or gone); the record stays so
//!   `destinations show` can say what happened.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::attention::contract::AttentionEvent;
use crate::attention::store::{valid_destination_id, write_atomic};
use crate::session::paths::DIR_MODE;

/// The directory under the attention store.
pub const DELIVERY_DIR: &str = "delivery";

/// How a webhook destination is reached. Host-private: never part of the
/// destination record, never printed after creation.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookConfig {
    /// `https://host[:port]/path[?query]`. Never carries user information.
    pub url: String,
    /// `whsec_` followed by the base64 of the signing key.
    pub secret: String,
    /// Allows plain HTTP and loopback or private addresses, for local
    /// testing only. Link-local and metadata addresses stay refused.
    #[serde(default)]
    pub allow_local_testing: bool,
}

impl std::fmt::Debug for WebhookConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhookConfig")
            .field("url", &super::webhook::redact_url(&self.url))
            .field("secret", &"<redacted>")
            .field("allow_local_testing", &self.allow_local_testing)
            .finish()
    }
}

/// Retry schedule and per-incident delivery memory of one destination.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// Store epoch `sent` refers to. A different epoch resets it.
    #[serde(default)]
    pub epoch: String,
    /// Failed attempts in a row for the item at the head of the outbox.
    #[serde(default)]
    pub attempts: u32,
    /// When the first of those failed attempts happened, Unix ms.
    #[serde(default)]
    pub first_failure_ms: Option<u64>,
    /// Not before this instant, Unix ms.
    #[serde(default)]
    pub next_attempt_ms: Option<u64>,
    /// Incident id to the highest revision this destination was sent. An
    /// incident here was told to the destination.
    #[serde(default)]
    pub sent: BTreeMap<String, u64>,
}

/// Where an MCP Events subscription stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionStatus {
    /// Live until its refresh deadline.
    Active,
    /// Its refresh deadline passed without a refresh.
    Lapsed,
    /// The callback answered `410 Gone`: the assistant dropped it.
    Gone,
    /// The assistant called `events/unsubscribe`.
    Unsubscribed,
}

/// The arguments of `events/subscribe` this server accepts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionArguments {
    /// Only this session (`ses_…`), narrowing the destination's own filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_ref: Option<String>,
}

/// The MCP Events subscription of one `mcp_events` destination.
/// Host-private: the URL and secret are never printed or logged.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSubscription {
    /// `sub_…`, derived from the destination, the callback URL, the event
    /// name and the arguments, so the same subscribe gets the same id.
    pub id: String,
    /// The event name (`attention.event`).
    pub name: String,
    /// The subscribe arguments.
    #[serde(default)]
    pub arguments: SubscriptionArguments,
    /// The callback URL. Empty once the subscription ended.
    #[serde(default)]
    pub url: String,
    /// `whsec_…`. Empty once the subscription ended.
    #[serde(default)]
    pub secret: String,
    /// Allows plain HTTP and loopback or private callbacks. Only code can
    /// set it (tests); no setting or MCP request reaches it.
    #[serde(default)]
    pub allow_local_testing: bool,
    /// Where it stands.
    pub status: SubscriptionStatus,
    /// When it was first created, Unix ms.
    pub subscribed_at_ms: u64,
    /// When it was last created or refreshed, Unix ms.
    pub refreshed_at_ms: u64,
    /// Deliveries stop at this instant unless it is refreshed, Unix ms.
    pub refresh_before_ms: u64,
    /// When it ended, Unix ms.
    #[serde(default)]
    pub ended_at_ms: Option<u64>,
}

impl McpSubscription {
    /// Whether events may be sent to it at `now_ms`.
    pub fn live(&self, now_ms: u64) -> bool {
        self.status == SubscriptionStatus::Active
            && now_ms < self.refresh_before_ms
            && !self.url.is_empty()
            && !self.secret.is_empty()
    }

    /// Ends it with `status` at `now_ms`, wiping the URL and secret.
    pub fn end(&mut self, status: SubscriptionStatus, now_ms: u64) {
        self.status = status;
        self.ended_at_ms = Some(now_ms);
        self.url.clear();
        self.secret.clear();
    }

    /// How the delivery transport reaches it.
    pub fn webhook(&self) -> WebhookConfig {
        WebhookConfig {
            url: self.url.clone(),
            secret: self.secret.clone(),
            allow_local_testing: self.allow_local_testing,
        }
    }
}

impl std::fmt::Debug for McpSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpSubscription")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("arguments", &self.arguments)
            .field("url", &super::webhook::redact_url(&self.url))
            .field("secret", &"<redacted>")
            .field("allow_local_testing", &self.allow_local_testing)
            .field("status", &self.status)
            .field("refresh_before_ms", &self.refresh_before_ms)
            .finish()
    }
}

fn dir(store: &Path) -> PathBuf {
    store.join(DELIVERY_DIR)
}

fn ensure_dir(store: &Path) -> io::Result<PathBuf> {
    let dir = dir(store);
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(DIR_MODE))?;
    Ok(dir)
}

fn checked(id: &str) -> io::Result<()> {
    if valid_destination_id(id) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid destination id",
        ))
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let mut bytes = Vec::new();
    match fs::File::open(path) {
        Ok(file) => {
            file.take(1024 * 1024).read_to_end(&mut bytes)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))
}

fn write_json<T: Serialize>(store: &Path, name: &str, value: &T) -> io::Result<()> {
    let dir = ensure_dir(store)?;
    let bytes = serde_json::to_vec(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    write_atomic(&dir, name, &bytes)
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Stores a webhook's configuration (owner-only).
pub fn write_webhook(store: &Path, id: &str, config: &WebhookConfig) -> io::Result<()> {
    checked(id)?;
    write_json(store, &format!("{id}.webhook.json"), config)
}

/// A webhook's configuration, if it still has one.
pub fn read_webhook(store: &Path, id: &str) -> io::Result<Option<WebhookConfig>> {
    checked(id)?;
    read_json(&dir(store).join(format!("{id}.webhook.json")))
}

/// A destination's progress; the default when none was written.
pub fn read_progress(store: &Path, id: &str) -> Progress {
    checked(id)
        .and_then(|()| read_json(&dir(store).join(format!("{id}.progress.json"))))
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Stores a destination's progress.
pub fn write_progress(store: &Path, id: &str, progress: &Progress) -> io::Result<()> {
    checked(id)?;
    write_json(store, &format!("{id}.progress.json"), progress)
}

/// Queues a synthetic event for a `local_stream` reader, replacing any
/// queued before.
pub fn write_test_event(store: &Path, id: &str, event: &AttentionEvent) -> io::Result<()> {
    checked(id)?;
    write_json(store, &format!("{id}.test.json"), event)
}

/// Takes the queued synthetic event, if any.
pub fn take_test_event(store: &Path, id: &str) -> io::Result<Option<AttentionEvent>> {
    checked(id)?;
    let path = dir(store).join(format!("{id}.test.json"));
    let event = read_json(&path)?;
    remove(&path)?;
    Ok(event)
}

/// Stores an MCP Events subscription (owner-only).
pub fn write_subscription(
    store: &Path,
    id: &str,
    subscription: &McpSubscription,
) -> io::Result<()> {
    checked(id)?;
    write_json(store, &format!("{id}.mcp-events.json"), subscription)
}

/// An `mcp_events` destination's subscription record, if it ever had one.
pub fn read_subscription(store: &Path, id: &str) -> io::Result<Option<McpSubscription>> {
    checked(id)?;
    read_json(&dir(store).join(format!("{id}.mcp-events.json")))
}

/// Deletes every delivery file of a destination: its secret, its progress,
/// any queued test event and any MCP Events subscription.
pub fn remove_all(store: &Path, id: &str) -> io::Result<()> {
    if !valid_destination_id(id) {
        return Ok(());
    }
    let dir = dir(store);
    for suffix in ["webhook", "progress", "test", "mcp-events"] {
        remove(&dir.join(format!("{id}.{suffix}.json")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_owner_only_and_removed_with_the_destination() {
        let root = tempfile::tempdir().unwrap();
        let config = WebhookConfig {
            url: "https://hooks.example.com/latch".to_owned(),
            secret: "whsec_c2VjcmV0".to_owned(),
            allow_local_testing: false,
        };
        write_webhook(root.path(), "dst_a", &config).unwrap();
        let path = root.path().join("delivery/dst_a.webhook.json");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(root.path().join("delivery"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(read_webhook(root.path(), "dst_a").unwrap(), Some(config));
        assert!(!format!("{:?}", read_webhook(root.path(), "dst_a").unwrap()).contains("c2Vj"));
        write_progress(root.path(), "dst_a", &Progress::default()).unwrap();
        remove_all(root.path(), "dst_a").unwrap();
        assert_eq!(read_webhook(root.path(), "dst_a").unwrap(), None);
        assert!(!root.path().join("delivery/dst_a.progress.json").exists());
        assert!(write_webhook(root.path(), "../x", &read_back()).is_err());
    }

    fn read_back() -> WebhookConfig {
        WebhookConfig {
            url: String::new(),
            secret: String::new(),
            allow_local_testing: false,
        }
    }
}
