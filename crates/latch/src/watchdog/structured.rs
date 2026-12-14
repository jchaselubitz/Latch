//! Structured evidence: what the Conversation Hub already knows.
//!
//! The Hub is authoritative where it has something to say (a pending
//! request, the agent's phase). The watchdog only reads it; it never parses
//! transcripts and never answers a request.

use std::collections::HashMap;
use std::sync::Mutex;

use super::observation::AgentPhase;
use crate::conversation::{ConversationHub, ConversationId, ConversationPhase};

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

/// What the Hub holds for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredView {
    /// The agent's phase.
    pub phase: AgentPhase,
    /// The pending request, if any.
    pub pending: Option<PendingRequest>,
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
    subscriptions: Mutex<HashMap<String, u64>>,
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
            subscriptions.insert(session.to_owned(), subscriber);
        }
        drop(subscriptions);
        crate::cli::serve::ensure_observation(&self.hub, &id, &self.runtime).is_ok()
    }

    fn view(&self, session: &str) -> Option<StructuredView> {
        let subscriber = *self
            .subscriptions
            .lock()
            .expect("hub source poisoned")
            .get(session)?;
        let id = ConversationId::new(session);
        // Draining is what keeps this subscriber's queue bounded.
        let (snapshot, metadata, _) = self.hub.attention_snapshot(&id, subscriber)?;
        let pending = snapshot
            .state
            .pending_request
            .map(|request_id| PendingRequest {
                request_id,
                request_kind: metadata
                    .and_then(|metadata| metadata.request_kind)
                    .map(|kind| kind.chars().take(MAX_REQUEST_KIND_CHARS).collect()),
            });
        Some(StructuredView {
            phase: phase(&snapshot.state.phase),
            pending,
        })
    }

    fn release(&self, session: &str) {
        if let Some(subscriber) = self
            .subscriptions
            .lock()
            .expect("hub source poisoned")
            .remove(session)
        {
            self.hub
                .unsubscribe(&ConversationId::new(session), subscriber);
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
