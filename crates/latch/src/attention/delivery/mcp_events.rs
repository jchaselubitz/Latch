//! MCP Events delivery: what an `mcp_events` destination's subscription is
//! sent, and the callback check made before one is stored.
//!
//! An assistant connected to the Latch MCP server (for Dot: through OpenAI
//! Secure MCP Tunnel) calls `events/subscribe` with a webhook callback and a
//! `whsec_` signing secret. Latch then POSTs each matching attention event to
//! that callback, directly (not through the tunnel), with the same Standard
//! Webhooks signing as a `webhook` destination plus
//! `X-MCP-Subscription-Id`. The body is the MCP Events envelope:
//!
//! ```json
//! {"eventId":"evt_…","name":"attention.event","timestamp":"…","data":{…},"cursor":null}
//! ```
//!
//! `data` is the `latch.attention.event/1` document exactly as the journal
//! holds it (or, after a gap, the filtered `latch.attention.snapshot/1`
//! document): no session names, no screen text, no directories, no free
//! text and no instructions to the model. `cursor` is always `null`: events
//! cannot be replayed from the assistant's side.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::files::{SubscriptionArguments, WebhookConfig};
use super::webhook::{HttpTransport, Outgoing, SendFailure, SECRET_PREFIX};
use crate::attention::contract::{
    AttentionCategory, AttentionDestination, AttentionEventType, AttentionUrgency,
};

/// The one event this server offers.
pub const EVENT_NAME: &str = "attention.event";
/// Lifetime granted when the subscriber asks for none, and the longest one
/// granted: 24 hours, as W2 observed.
pub const DEFAULT_TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// Shortest lifetime granted.
pub const MIN_TTL_MS: u64 = 60 * 1000;
/// Bytes a `whsec_` key must decode to.
pub const SECRET_KEY_BYTES: std::ops::RangeInclusive<usize> = 24..=64;
/// The verification echo read back, at most.
const VERIFY_READ_LIMIT: usize = 4096;

/// What an `mcp_events` destination receives when it subscribes with no
/// filters of its own (every W11 MCP destination): every category, the
/// urgencies that ask something of a person, and an incident's opening and
/// resolution only. `updated` and `acknowledged` are left out so the
/// assistant is not woken for bookkeeping; a person can widen this.
pub const DEFAULT_CATEGORIES: [AttentionCategory; 6] = [
    AttentionCategory::NeedsInput,
    AttentionCategory::SignInRequired,
    AttentionCategory::ConnectionProblem,
    AttentionCategory::RateLimited,
    AttentionCategory::AgentStopped,
    AttentionCategory::PossiblyStalled,
];
/// See [`DEFAULT_CATEGORIES`].
pub const DEFAULT_URGENCIES: [AttentionUrgency; 2] =
    [AttentionUrgency::ActionRequired, AttentionUrgency::Advisory];
/// See [`DEFAULT_CATEGORIES`].
pub const DEFAULT_EVENT_TYPES: [AttentionEventType; 2] =
    [AttentionEventType::Opened, AttentionEventType::Resolved];

/// Fills each of a destination's empty event filter lists with its default
/// above. Returns whether anything changed. A list a person set (for
/// example with `--category` when the destination was created) is kept, and
/// the lists they left out get the defaults.
pub fn fill_default_filters(destination: &mut AttentionDestination) -> bool {
    let filters = &mut destination.filters;
    let mut changed = false;
    if filters.categories.is_empty() {
        filters.categories = DEFAULT_CATEGORIES.to_vec();
        changed = true;
    }
    if filters.urgencies.is_empty() {
        filters.urgencies = DEFAULT_URGENCIES.to_vec();
        changed = true;
    }
    if filters.event_types.is_empty() {
        filters.event_types = DEFAULT_EVENT_TYPES.to_vec();
        changed = true;
    }
    changed
}

/// The destination as one subscription sees it: its `session_ref`
/// argument narrows the destination's own session filter, never widens it.
pub fn narrow(
    destination: &AttentionDestination,
    arguments: &SubscriptionArguments,
) -> AttentionDestination {
    let mut narrowed = destination.clone();
    if let Some(session) = &arguments.session_ref {
        let allowed = destination.filters.all_sessions
            || destination
                .filters
                .sessions
                .iter()
                .any(|known| known == session);
        narrowed.filters.all_sessions = false;
        narrowed.filters.sessions = if allowed {
            vec![session.clone()]
        } else {
            Vec::new()
        };
    }
    narrowed
}

/// The deterministic subscription id: the same destination, callback, event
/// and arguments always get the same id, so a refresh is recognized.
pub fn subscription_id(
    destination_id: &str,
    url: &str,
    name: &str,
    arguments: &SubscriptionArguments,
) -> String {
    let arguments = serde_json::to_string(arguments).expect("arguments serialize");
    let mut hash = Sha256::new();
    for part in [destination_id, url, name, arguments.as_str()] {
        hash.update(part.as_bytes());
        hash.update([0x1f]);
    }
    let digest = crate::hex::encode(&hash.finalize());
    format!("sub_{}", &digest[..32])
}

/// Checks a subscriber's signing secret: `whsec_` and the base64 of 24 to
/// 64 bytes.
pub fn valid_secret(secret: &str) -> bool {
    secret
        .strip_prefix(SECRET_PREFIX)
        .and_then(|key| BASE64.decode(key).ok())
        .is_some_and(|key| SECRET_KEY_BYTES.contains(&key.len()))
}

/// The MCP Events envelope around one `data` document.
pub fn envelope(event_id: &str, timestamp: &str, data: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "eventId": event_id,
        "name": EVENT_NAME,
        "timestamp": timestamp,
        "data": data,
        "cursor": Value::Null,
    }))
    .expect("envelopes serialize")
}

/// The entry `events/list` returns. The payload schema names the fields of
/// `latch.attention.event/1`; a gap snapshot is sent in its place after a
/// gap.
pub fn event_definition() -> Value {
    json!({
        "name": EVENT_NAME,
        "title": "Latch attention",
        "description": "A blocker in one of the user's Latch terminal sessions opened or \
            resolved (for example: a session is waiting for the user to answer a prompt). \
            Metadata only: category, urgency, a summary code and an opaque session id. \
            Only the person can answer a prompt in the terminal.",
        "delivery": ["webhook"],
        "inputSchema": {
            "type": "object",
            "properties": {
                "session_ref": {
                    "type": "string",
                    "description": "Only incidents of this Latch session id (ses_...). \
                        Omit for every session this connection may see.",
                }
            },
            "additionalProperties": false,
        },
        "payloadSchema": {
            "type": "object",
            "properties": {
                "schema": { "type": "string" },
                "eventId": { "type": "string" },
                "type": { "type": "string", "enum": ["opened", "updated", "acknowledged", "resolved"] },
                "incidentId": { "type": "string" },
                "sessionRef": { "type": "string" },
                "revision": { "type": "integer" },
                "occurredAt": { "type": "string" },
                "emittedAt": { "type": "string" },
                "category": { "type": "string" },
                "urgency": { "type": "string" },
                "humanAction": { "type": "boolean" },
                "summary": { "type": "string" },
                "cursor": { "type": "string" },
                "synthetic": { "type": "boolean" },
                "gap": { "type": "boolean" },
                "gapReason": { "type": "string" },
                "snapshot": { "type": "object" },
            },
            "required": ["schema"],
        },
    })
}

/// Why a callback was not accepted at subscribe time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    /// The request failed (address rules, connection, status).
    Send(SendFailure),
    /// It answered 2xx without echoing the challenge.
    NotEchoed,
}

impl VerifyError {
    /// A short reason, safe to log and to return to the client.
    pub fn reason(&self) -> String {
        match self {
            Self::Send(failure) => failure.reason.clone(),
            Self::NotEchoed => "challenge not echoed".to_owned(),
        }
    }
}

/// Sends the signed single-use challenge to a callback and requires it
/// echoed back as `{"challenge": "<same>"}`.
pub async fn verify(
    transport: &HttpTransport,
    config: &WebhookConfig,
    subscription_id: &str,
    now_ms: u64,
) -> Result<(), VerifyError> {
    let challenge = super::random_bytes(24)
        .map(|bytes| BASE64.encode(bytes))
        .map_err(|_| {
            VerifyError::Send(SendFailure {
                class: crate::attention::contract::AttentionDeliveryFailure::ConnectionFailed,
                reason: "no randomness".to_owned(),
            })
        })?;
    let nonce = super::random_bytes(8)
        .map(|bytes| crate::hex::encode(&bytes))
        .unwrap_or_default();
    let outgoing = Outgoing {
        id: format!("msg_verification_{nonce}"),
        timestamp: now_ms / 1000,
        body: serde_json::to_vec(&json!({ "type": "verification", "challenge": challenge }))
            .expect("challenge serializes"),
        subscription_id: Some(subscription_id.to_owned()),
    };
    let (_, body) = transport
        .send_reading(config, &outgoing, VERIFY_READ_LIMIT)
        .await
        .map_err(VerifyError::Send)?;
    let echoed = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| {
            value
                .get("challenge")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let same = echoed.len() == challenge.len()
        && echoed
            .bytes()
            .zip(challenge.bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0;
    if same {
        Ok(())
    } else {
        Err(VerifyError::NotEchoed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_fill_only_the_lists_a_person_left_empty() {
        use crate::attention::contract::{
            AttentionCategory, AttentionDestinationFilters, AttentionDestinationKind,
            AttentionDestinationState, AttentionGrants,
        };
        let mut destination = AttentionDestination {
            destination_id: "dst_a".to_owned(),
            kind: AttentionDestinationKind::McpEvents,
            filters: AttentionDestinationFilters {
                all_sessions: true,
                sessions: Vec::new(),
                categories: vec![AttentionCategory::NeedsInput],
                urgencies: Vec::new(),
                event_types: Vec::new(),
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
        assert!(fill_default_filters(&mut destination));
        assert_eq!(
            destination.filters.categories,
            vec![AttentionCategory::NeedsInput],
            "a list a person set is kept"
        );
        assert_eq!(destination.filters.urgencies, DEFAULT_URGENCIES.to_vec());
        assert_eq!(
            destination.filters.event_types,
            DEFAULT_EVENT_TYPES.to_vec()
        );
        assert!(!fill_default_filters(&mut destination), "nothing left");
    }

    #[test]
    fn ids_are_deterministic_and_secrets_are_checked() {
        let arguments = SubscriptionArguments::default();
        let a = subscription_id("dst_a", "https://x.example/cb", EVENT_NAME, &arguments);
        assert_eq!(
            a,
            subscription_id("dst_a", "https://x.example/cb", EVENT_NAME, &arguments)
        );
        assert!(a.starts_with("sub_") && a.len() == 36);
        assert_ne!(
            a,
            subscription_id("dst_b", "https://x.example/cb", EVENT_NAME, &arguments)
        );
        let narrowed = SubscriptionArguments {
            session_ref: Some("ses_a".to_owned()),
        };
        assert_ne!(
            a,
            subscription_id("dst_a", "https://x.example/cb", EVENT_NAME, &narrowed)
        );
        assert!(valid_secret(&format!("whsec_{}", BASE64.encode([7u8; 32]))));
        assert!(valid_secret(&format!("whsec_{}", BASE64.encode([7u8; 24]))));
        assert!(!valid_secret(&format!(
            "whsec_{}",
            BASE64.encode([7u8; 23])
        )));
        assert!(!valid_secret(&format!(
            "whsec_{}",
            BASE64.encode([7u8; 65])
        )));
        assert!(!valid_secret("whsec_not base64"));
        assert!(!valid_secret(&BASE64.encode([7u8; 32])));
    }

    #[test]
    fn a_delivery_signature_matches_an_independent_vector() {
        // Computed outside Rust (Python hmac) over the W2 wire shape, with
        // the Standard Webhooks example key.
        let secret = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
        assert!(valid_secret(secret), "24 bytes");
        let body = br#"{"cursor":null,"data":{"type":"opened"},"eventId":"evt_synthetic_1","name":"attention.event","timestamp":"2026-12-14T16:59:52.778Z"}"#;
        assert_eq!(
            super::super::webhook::sign(secret, "evt_synthetic_1", 1_797_267_592, body).as_deref(),
            Some("v1,f+7xs3z3y1IWqpWH+GFP9lZyheHjNVf8B3G1YhSQmS0=")
        );
        // The envelope is that same document.
        let built: Value = serde_json::from_slice(&envelope(
            "evt_synthetic_1",
            "2026-12-14T16:59:52.778Z",
            &json!({ "type": "opened" }),
        ))
        .unwrap();
        assert_eq!(built, serde_json::from_slice::<Value>(body).unwrap());
    }

    #[test]
    fn the_envelope_carries_the_document_in_data_and_no_cursor() {
        let body = envelope(
            "evt_1",
            "2026-12-14T16:00:00.000Z",
            &json!({ "type": "opened" }),
        );
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["eventId"], "evt_1");
        assert_eq!(value["name"], EVENT_NAME);
        assert_eq!(value["data"]["type"], "opened");
        assert_eq!(value["cursor"], Value::Null);
        assert!(
            value.get("type").is_none(),
            "top-level type is for control messages"
        );
    }
}
