//! `events/subscribe` and `events/unsubscribe` on the owner's side: the
//! checks, the callback verification and the stored subscription of an
//! `mcp_events` destination (see [`crate::attention::delivery::mcp_events`]).
//!
//! One destination holds at most one subscription. A subscribe with the
//! same callback, secret and arguments as the live one is a refresh: it
//! moves the refresh deadline and is not verified again. Any other
//! subscribe is verified with a signed single-use challenge first and, once
//! verified, replaces what was there. Nothing is stored when the
//! verification fails.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::attention::clock::rfc3339;
use crate::attention::contract::{
    AttentionDestination, AttentionDestinationKind, AttentionDestinationState,
};
use crate::attention::delivery::files::{
    self as delivery_files, McpSubscription, SubscriptionArguments, SubscriptionStatus,
};
use crate::attention::delivery::mcp_events::{self, EVENT_NAME};
use crate::attention::delivery::webhook::{self, HttpTransport, SystemResolver};
use crate::attention::valid_session_ref;
use crate::cli::attention::service::{Service, ServiceError};

/// How long the callback has to answer the verification challenge.
const VERIFY_TIMEOUT: Duration = Duration::from_secs(10);
/// Host suffix a callback must have when the request came in without a
/// bearer token (the tunnel principal): OpenAI's MCP Events callbacks.
pub const TUNNEL_CALLBACK_SUFFIX: &str = ".openai.com";

/// A signing secret on its way to the owner. Never shown by `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// One `events/subscribe`, checked for shape by the MCP layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subscribe {
    /// The destination the client authenticated as.
    pub destination_id: String,
    /// The event name.
    pub name: String,
    /// The subscribe arguments.
    #[serde(default)]
    pub arguments: SubscriptionArguments,
    /// The callback URL.
    pub url: String,
    /// The `whsec_` signing secret.
    pub secret: Secret,
    /// The lifetime asked for.
    #[serde(default)]
    pub ttl_ms: Option<u64>,
    /// The request came without a bearer token: the callback must be an
    /// OpenAI host.
    #[serde(default)]
    pub tunnel_principal: bool,
}

/// One `events/unsubscribe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Unsubscribe {
    /// The destination the client authenticated as.
    pub destination_id: String,
    /// The subscription id, given or derived from the callback.
    pub subscription_id: String,
}

/// What a subscribe answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subscribed {
    /// `sub_…`.
    pub id: String,
    /// RFC 3339: deliveries stop at this instant unless refreshed.
    pub refresh_before: String,
    /// Whether this was a refresh of the live subscription.
    pub refreshed: bool,
}

/// Safe facts about a destination's subscription, for `destinations show`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionReport {
    /// `sub_…`.
    pub id: String,
    /// `active`, `lapsed`, `gone` or `unsubscribed`; `lapsed` too when its
    /// deadline passed and delivery has not noticed yet.
    pub status: SubscriptionStatus,
    /// The callback host, while it is live (never the path or query).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_host: Option<String>,
    /// Only this session, if the subscriber asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_ref: Option<String>,
    /// When it was last created or refreshed.
    pub refreshed_at: String,
    /// Deadline for the next refresh.
    pub refresh_before: String,
    /// When it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
}

/// The report of a subscription as of `now_ms`.
pub fn report(subscription: &McpSubscription, now_ms: u64) -> SubscriptionReport {
    let live = subscription.live(now_ms);
    let status = if subscription.status == SubscriptionStatus::Active && !live {
        SubscriptionStatus::Lapsed
    } else {
        subscription.status
    };
    SubscriptionReport {
        id: subscription.id.clone(),
        status,
        callback_host: live
            .then(|| {
                reqwest::Url::parse(&subscription.url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_owned))
            })
            .flatten(),
        session_ref: subscription.arguments.session_ref.clone(),
        refreshed_at: rfc3339(subscription.refreshed_at_ms),
        refresh_before: rfc3339(subscription.refresh_before_ms),
        ended_at: subscription.ended_at_ms.map(rfc3339),
    }
}

fn usable(destination: &AttentionDestination, id: &str) -> Result<(), ServiceError> {
    if destination.kind != AttentionDestinationKind::McpEvents {
        return Err(ServiceError::Invalid(format!(
            "destination {id} is not an MCP destination"
        )));
    }
    match destination.state {
        AttentionDestinationState::Revoked => Err(ServiceError::DestinationRevoked(id.to_owned())),
        AttentionDestinationState::Paused => Err(ServiceError::DestinationPaused(id.to_owned())),
        _ if !destination.grants.observe_incidents => Err(ServiceError::Invalid(
            "grant: events need the observeIncidents grant".to_owned(),
        )),
        _ => Ok(()),
    }
}

impl Service {
    fn destination_record(&self, id: &str) -> Result<AttentionDestination, ServiceError> {
        self.destinations()
            .into_iter()
            .find(|known| known.destination_id == id)
            .ok_or_else(|| ServiceError::NoDestination(id.to_owned()))
    }

    /// Checks, verifies and stores an MCP Events subscription.
    pub async fn subscribe_events(&self, request: &Subscribe) -> Result<Subscribed, ServiceError> {
        let id = &request.destination_id;
        usable(&self.destination_record(id)?, id)?;
        if request.name != EVENT_NAME {
            return Err(ServiceError::Invalid(format!(
                "name: unknown event {:?}",
                request.name
            )));
        }
        if let Some(session) = &request.arguments.session_ref {
            if !valid_session_ref(session) {
                return Err(ServiceError::Invalid(
                    "arguments.session_ref: not a session id".to_owned(),
                ));
            }
        }
        if !mcp_events::valid_secret(&request.secret.0) {
            return Err(ServiceError::Invalid(
                "delivery.secret: whsec_ and the base64 of 24 to 64 bytes".to_owned(),
            ));
        }
        let local = self.mcp_local_callbacks();
        let url = webhook::parse_target(&request.url, local)
            .map_err(|error| ServiceError::Invalid(format!("delivery.url: {error}")))?;
        if request.tunnel_principal {
            let host = url.host_str().unwrap_or("").to_ascii_lowercase();
            if url.scheme() != "https" || !host.ends_with(TUNNEL_CALLBACK_SUFFIX) {
                return Err(ServiceError::Invalid(format!(
                    "delivery.url: without a bearer token the callback must be an https \
                     host under {TUNNEL_CALLBACK_SUFFIX}"
                )));
            }
        }
        let subscription_id =
            mcp_events::subscription_id(id, &request.url, &request.name, &request.arguments);
        let store = self.attention().with(|engine| engine.dir().to_owned());
        let now = self.attention().with(|engine| engine.now_ms());
        let ttl = request
            .ttl_ms
            .unwrap_or(mcp_events::DEFAULT_TTL_MS)
            .clamp(mcp_events::MIN_TTL_MS, mcp_events::DEFAULT_TTL_MS);
        let previous = delivery_files::read_subscription(&store, id)
            .map_err(|error| ServiceError::Store(error.to_string()))?;
        let refresh = previous.as_ref().is_some_and(|known| {
            known.id == subscription_id
                && known.live(now)
                && known.url == request.url
                && known.secret == request.secret.0
        });
        let mut subscription = McpSubscription {
            id: subscription_id.clone(),
            name: request.name.clone(),
            arguments: request.arguments.clone(),
            url: request.url.clone(),
            secret: request.secret.0.clone(),
            allow_local_testing: local,
            status: SubscriptionStatus::Active,
            subscribed_at_ms: now,
            refreshed_at_ms: now,
            refresh_before_ms: now + ttl,
            ended_at_ms: None,
        };
        if refresh {
            if let Some(known) = &previous {
                subscription.subscribed_at_ms = known.subscribed_at_ms;
            }
        } else {
            let transport = HttpTransport::new(VERIFY_TIMEOUT, Arc::new(SystemResolver));
            mcp_events::verify(&transport, &subscription.webhook(), &subscription_id, now)
                .await
                .map_err(|error| ServiceError::Callback(error.reason()))?;
        }
        // Stored under the engine lock, after the destination is checked
        // again: a revoke or pause during the verification wins.
        let fresh_start = previous
            .as_ref()
            .is_none_or(|known| known.status == SubscriptionStatus::Unsubscribed);
        self.attention().with(|engine| {
            let mut destination = engine
                .destinations()
                .into_iter()
                .find(|known| known.destination_id == *id)
                .ok_or_else(|| ServiceError::NoDestination(id.clone()))?;
            usable(&destination, id)?;
            if mcp_events::fill_default_filters(&mut destination) {
                engine.put_destination(destination)?;
            }
            if fresh_start || engine.outbox_cursor(id).is_none() {
                // Nothing recorded before the subscription is replayed.
                let as_of = engine.stats().as_of;
                engine.set_outbox_cursor(id, &as_of)?;
                let mut progress = delivery_files::read_progress(&store, id);
                progress.sent.clear();
                progress.attempts = 0;
                progress.first_failure_ms = None;
                progress.next_attempt_ms = None;
                delivery_files::write_progress(&store, id, &progress)
                    .map_err(|error| ServiceError::Store(error.to_string()))?;
            }
            delivery_files::write_subscription(&store, id, &subscription)
                .map_err(|error| ServiceError::Store(error.to_string()))
        })?;
        if let Some(delivery) = self.delivery() {
            delivery.changed();
        }
        Ok(Subscribed {
            id: subscription_id,
            refresh_before: rfc3339(subscription.refresh_before_ms),
            refreshed: refresh,
        })
    }

    /// Ends the destination's subscription if it is the one named. Asking
    /// to end one that is not there is not an error.
    pub fn unsubscribe_events(&self, request: &Unsubscribe) -> Result<(), ServiceError> {
        let id = &request.destination_id;
        let destination = self.destination_record(id)?;
        if destination.kind != AttentionDestinationKind::McpEvents
            || destination.state == AttentionDestinationState::Revoked
        {
            return Ok(());
        }
        let store = self.attention().with(|engine| engine.dir().to_owned());
        self.attention().with(|engine| {
            let now = engine.now_ms();
            match delivery_files::read_subscription(&store, id) {
                Ok(Some(mut subscription))
                    if subscription.id == request.subscription_id
                        && subscription.status != SubscriptionStatus::Unsubscribed =>
                {
                    subscription.end(SubscriptionStatus::Unsubscribed, now);
                    delivery_files::write_subscription(&store, id, &subscription)
                        .map_err(|error| ServiceError::Store(error.to_string()))
                }
                _ => Ok(()),
            }
        })?;
        if let Some(delivery) = self.delivery() {
            delivery.changed();
        }
        Ok(())
    }

    /// The subscription of an `mcp_events` destination, as it stands now.
    pub fn subscription_report(&self, id: &str) -> Option<SubscriptionReport> {
        let store = self.attention().with(|engine| engine.dir().to_owned());
        let now = self.attention().with(|engine| engine.now_ms());
        delivery_files::read_subscription(&store, id)
            .ok()
            .flatten()
            .map(|subscription| report(&subscription, now))
    }
}
