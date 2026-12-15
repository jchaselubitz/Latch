//! Structured evidence: what the Conversation Hub already knows.
//!
//! The Hub is authoritative where it has something to say (a pending
//! request, the agent's phase, a turn that ended in an error). The watchdog
//! only reads it; it never parses transcripts and never answers a request.
//! Of the transcript it keeps a count of changed items (progress) and, for a
//! turn that failed, the class the connector gave the error, never a message.

use std::collections::HashMap;
use std::sync::Mutex;

use super::observation::AgentPhase;
use crate::conversation::{
    ConversationActivity, ConversationHub, ConversationId, ConversationItemKind, ConversationPhase,
    MutationEffect, SubscriberEvent, TurnOutcome,
};

/// The longest request classification carried in evidence.
pub const MAX_REQUEST_KIND_CHARS: usize = 64;

/// A request the agent is waiting on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRequest {
    /// The Hub's request id; the blocker key of structured evidence.
    pub request_id: String,
    /// The Hub's classification (`command`, `question`, `sign_in`, …).
    pub request_kind: Option<String>,
}

/// The class of the error that ended a turn, as the agent's connector named
/// it. Never the error's message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TurnErrorClass {
    /// The provider's rate or usage limit.
    RateLimit,
    /// A billing problem with the account.
    Billing,
    /// Any other API failure the agent reported (server error, connection,
    /// authentication).
    Api,
    /// The turn failed and the connector gave no class.
    Unclassified,
}

impl TurnErrorClass {
    /// The class's code, as structured evidence carries it in
    /// `request_kind`.
    pub fn code(self) -> &'static str {
        match self {
            TurnErrorClass::RateLimit => "rate_limit",
            TurnErrorClass::Billing => "billing_error",
            TurnErrorClass::Api => "api_error",
            TurnErrorClass::Unclassified => "error",
        }
    }

    /// The class of a connector notice kind, when the kind names an error.
    fn of_notice(kind: &str) -> Option<Self> {
        match kind {
            "rate_limit" => Some(TurnErrorClass::RateLimit),
            "billing_error" => Some(TurnErrorClass::Billing),
            "api_error" | "error" => Some(TurnErrorClass::Api),
            _ => None,
        }
    }
}

/// What the Hub holds for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredView {
    /// The agent's phase.
    pub phase: AgentPhase,
    /// The pending request, if any.
    pub pending: Option<PendingRequest>,
    /// While no turn is open: the class of the error that ended the newest
    /// turn, when it ended in one (`TurnOutcome::Error`).
    pub turn_error: Option<TurnErrorClass>,
    /// Transcript items the Hub added or changed since the source started
    /// observing the session: a count only. Growth is progress.
    pub transcript_changes: u64,
}

impl StructuredView {
    /// A view with only a phase.
    pub fn new(phase: AgentPhase) -> Self {
        Self {
            phase,
            pending: None,
            turn_error: None,
            transcript_changes: 0,
        }
    }
}

/// A source of structured evidence. The gateway owner's Conversation Hub is
/// the production one; tests supply their own.
pub trait StructuredSource: Send + Sync + 'static {
    /// Starts or keeps structured observation of `session`. Returns whether
    /// the source now observes it.
    fn observe(&self, session: &str) -> bool;
    /// The current view, when the source observes `session`.
    fn view(&self, session: &str) -> Option<StructuredView>;
    /// Stops observing `session` on the watchdog's behalf.
    fn release(&self, session: &str);
}

/// Structured evidence from the owner's Conversation Hub.
///
/// Observing a session here means what it means for a paired phone: the Hub
/// keeps one subscription for the watchdog and its single observation loop
/// runs while any subscription exists.
pub(crate) struct HubSource {
    hub: ConversationHub,
    runtime: tokio::runtime::Handle,
    subscriptions: Mutex<HashMap<String, Subscription>>,
}

/// The watchdog's subscription to one session, with what it counted.
struct Subscription {
    subscriber: u64,
    transcript_changes: u64,
    /// The class of the newest error notice since the last turn opened.
    error_notice: Option<TurnErrorClass>,
}

impl HubSource {
    pub(crate) fn new(hub: ConversationHub, runtime: tokio::runtime::Handle) -> Self {
        Self {
            hub,
            runtime,
            subscriptions: Mutex::new(HashMap::new()),
        }
    }
}

impl StructuredSource for HubSource {
    fn observe(&self, session: &str) -> bool {
        let id = ConversationId::new(session);
        if self.hub.ensure_watched(&id).is_err() {
            return false;
        }
        let mut subscriptions = self.subscriptions.lock().expect("hub source poisoned");
        if !subscriptions.contains_key(session) {
            let Some(subscriber) = self.hub.subscribe_attention(&id) else {
                return false;
            };
            subscriptions.insert(
                session.to_owned(),
                Subscription {
                    subscriber,
                    transcript_changes: 0,
                    error_notice: None,
                },
            );
        }
        drop(subscriptions);
        crate::cli::serve::ensure_observation(&self.hub, &id, &self.runtime).is_ok()
    }

    fn view(&self, session: &str) -> Option<StructuredView> {
        let mut subscriptions = self.subscriptions.lock().expect("hub source poisoned");
        let subscription = subscriptions.get_mut(session)?;
        let id = ConversationId::new(session);
        // Draining is what keeps this subscriber's queue bounded.
        let (snapshot, metadata, changes) =
            self.hub.attention_snapshot(&id, subscription.subscriber)?;
        count_changes(subscription, &changes);
        let pending = snapshot
            .state
            .pending_request
            .map(|request_id| PendingRequest {
                request_id,
                request_kind: metadata
                    .and_then(|metadata| metadata.request_kind)
                    .map(|kind| kind.chars().take(MAX_REQUEST_KIND_CHARS).collect()),
            });
        let phase = phase(&snapshot.state.phase);
        let turn_error = match snapshot.state.turn_outcome {
            Some(TurnOutcome::Error) => Some(
                subscription
                    .error_notice
                    .unwrap_or(TurnErrorClass::Unclassified),
            ),
            _ => {
                // A turn is open (or ended otherwise): an earlier error
                // notice no longer classifies anything.
                if phase == AgentPhase::Working {
                    subscription.error_notice = None;
                }
                None
            }
        };
        Some(StructuredView {
            phase,
            pending,
            turn_error,
            transcript_changes: subscription.transcript_changes,
        })
    }

    fn release(&self, session: &str) {
        if let Some(subscription) = self
            .subscriptions
            .lock()
            .expect("hub source poisoned")
            .remove(session)
        {
            self.hub
                .unsubscribe(&ConversationId::new(session), subscription.subscriber);
        }
    }
}

/// Counts transcript changes and remembers the class of the newest error
/// notice. Reads only item kinds; no text leaves this function.
fn count_changes(subscription: &mut Subscription, changes: &[SubscriberEvent]) {
    for change in changes {
        match change {
            SubscriberEvent::Mutation(mutation) => {
                if let MutationEffect::Upserted { item, .. } = &mutation.effect {
                    subscription.transcript_changes += 1;
                    if let ConversationItemKind::Activity(ConversationActivity::Notice {
                        notice_kind,
                        ..
                    }) = &item.kind
                    {
                        if let Some(class) = TurnErrorClass::of_notice(notice_kind) {
                            subscription.error_notice = Some(class);
                        }
                    }
                }
            }
            // An overflow recovery: the transcript changed in ways this
            // subscriber no longer sees one by one.
            SubscriberEvent::Snapshot(..) => subscription.transcript_changes += 1,
            SubscriberEvent::StateOnly { .. } => {}
        }
    }
}

fn phase(phase: &ConversationPhase) -> AgentPhase {
    match phase {
        ConversationPhase::Starting => AgentPhase::Starting,
        ConversationPhase::Idle => AgentPhase::Idle,
        ConversationPhase::Working => AgentPhase::Working,
        ConversationPhase::AwaitingInput => AgentPhase::AwaitingInput,
        ConversationPhase::Exited => AgentPhase::Exited,
        ConversationPhase::Unavailable => AgentPhase::Unavailable,
    }
}
