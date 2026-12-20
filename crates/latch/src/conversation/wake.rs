//! Which user-role prompts are wake alerts rather than a person's words.
//!
//! Overlord wakes an idle coordinator by submitting a fixed prompt through the
//! Hub, and the agent records it like any other prompt. The Hub's own receipt
//! is the evidence that a row is an alert; the text decides only for rows from
//! before this Hub kept receipts. See `docs/DECISION_WAKE_ALERTS.md`.
use std::collections::VecDeque;

use super::{
    ConnectorMutation, ConversationItemId, ConversationItemKind, ConversationSnapshot, MessageRole,
    ObservedItem, OperationOutcome, OperationRecord, Projection, QueueDelivery,
    ACTION_SEND_MESSAGE, OPERATION_RETENTION,
};

/// `send_message.origin` for an alert, and the `noticeKind` clients receive.
pub const WAKE_ALERT: &str = "wake_alert";
/// Operation ids Overlord has always minted for its alerts. They admit an
/// alert from a build that does not send `origin`.
const OVERLORD_OPERATION_PREFIX: &str = "overlord-inbox-";

const OPENING: &str = "Overlord inbox alert";
const DELIVERED: &str =
    "A worker delivered. Check your Overlord inbox and decide whether to act or wait.";
const GENERIC: &str = "Check your Overlord inbox.";
const CODEX_OPENING: &str = "A worker delivered. Read the inbox for orchestration ";
const CODEX_CLOSING: &str =
    " using your existing coordinator credentials, then decide whether to act or wait.";

/// True only for a whole prompt that is exactly one alert, surrounding
/// whitespace aside. The list is Overlord's ADR 0191; a new variant changes
/// that record and this function together.
pub(crate) fn is_alert_text(text: &str) -> bool {
    let Some(rest) = text.trim().strip_prefix(OPENING) else {
        return false;
    };
    // Claude cloud alerts name their wake, and have only the two fixed bodies.
    let (body, cloud) = match rest.strip_prefix(" (") {
        Some(named) => match named.split_once(')') {
            Some((id, body)) if is_id(id) => (body, true),
            _ => return false,
        },
        None => (rest, false),
    };
    let Some(body) = body.strip_prefix(". ") else {
        return false;
    };
    body == DELIVERED
        || body == GENERIC
        || !cloud
            && body
                .strip_prefix(CODEX_OPENING)
                .and_then(|body| body.strip_suffix(CODEX_CLOSING))
                .and_then(|ids| ids.split_once(" in mission "))
                .is_some_and(|(orchestration, mission)| is_id(orchestration) && is_id(mission))
}

/// `[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}`
fn is_id(id: &str) -> bool {
    id.len() <= 128
        && id.starts_with(|first: char| first.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
}

/// Whether a send is admitted as an alert. A paired device is known by its
/// proof and always speaks for its user, so only a client on this Mac is taken
/// at its word.
pub(super) fn admits(
    device: Option<&str>,
    operation_id: &str,
    payload: &serde_json::Value,
) -> bool {
    device.is_none()
        && (payload["origin"] == WAKE_ALERT
            || operation_id.starts_with(OVERLORD_OPERATION_PREFIX)
                && payload["text"].as_str().is_some_and(is_alert_text))
}

/// Whether an observed prompt that matched no settled send is an alert.
///
/// Returns the index of the record that now remembers the row, when one does,
/// so the caller can persist it with the row.
pub(super) fn claim_unmatched(
    operations: &mut VecDeque<OperationRecord>,
    projection: &Projection,
    item: &ObservedItem,
    text: &str,
) -> (MessageRole, Option<usize>) {
    if item.parent_subagent_id.is_some() {
        return (MessageRole::User, None);
    }
    // A rebuild reads the source again; the receipt already names this row.
    if operations
        .iter()
        .any(|record| record.wake && record.source_item_id.as_ref() == Some(&item.id))
    {
        return (MessageRole::Wake, None);
    }
    if projection.is_personal_alert_row(&item.id) {
        return (MessageRole::User, None);
    }
    let at = crate::time::parse_rfc3339(&item.created_at);
    if let Some(index) = operations
        .iter()
        .position(|record| awaits_row(record, text, at))
    {
        let record = &mut operations[index];
        record.source_item_id = Some(item.id.clone());
        let role = if record.wake {
            MessageRole::Wake
        } else {
            MessageRole::User
        };
        return (role, Some(index));
    }
    if !is_alert_text(text) {
        return (MessageRole::User, None);
    }
    // Every alert Latch delivers has a receipt. While receipts reach back to
    // this row, having none means someone typed it.
    let receipts_since = projection.operation_epoch().started_ms().map(|started| {
        started
            .max(crate::util::unix_millis().saturating_sub(OPERATION_RETENTION.as_millis() as u64))
    });
    let covered = matches!((at, receipts_since), (Some(at), Some(since)) if at >= since);
    let role = if covered {
        MessageRole::User
    } else {
        MessageRole::Wake
    };
    (role, None)
}

/// A send whose row can appear before anything else binds the two: one still
/// waiting for its outcome, or an alert whose outcome will never be known. A
/// held alert has not reached the agent yet.
fn awaits_row(record: &OperationRecord, text: &str, at: Option<u64>) -> bool {
    record.source_item_id.is_none()
        && match (&record.queue_delivery, &record.outcome) {
            (Some(delivery), _) => {
                record.wake
                    && matches!(
                        delivery,
                        QueueDelivery::HandoffPending | QueueDelivery::Uncertain
                    )
            }
            (None, OperationOutcome::Started) => true,
            (None, OperationOutcome::Ambiguous) => record.wake,
            (None, _) => false,
        }
        && record
            .action
            .as_ref()
            .is_some_and(|action| {
                action.id == ACTION_SEND_MESSAGE && action.payload["text"] == text
            })
        // Row times may have whole seconds only.
        && at.is_some_and(|at| at + 1_000 > record.at_ms)
}

/// Labels alerts in a cache written before Latch told them apart. Receipts of
/// that time do not say which sends were alerts, so the text decides.
pub(super) fn label_cached(
    snapshot: &mut ConversationSnapshot,
    mutations: &mut dyn Iterator<Item = &mut ConnectorMutation>,
) {
    let label = |kind: &mut ConversationItemKind, parent: &Option<ConversationItemId>| {
        if let ConversationItemKind::Message { role, text, .. } = kind {
            if *role == MessageRole::User && parent.is_none() && is_alert_text(text) {
                *role = MessageRole::Wake;
            }
        }
    };
    for item in &mut snapshot.items {
        label(&mut item.kind, &item.parent_subagent_id);
    }
    for mutation in mutations {
        if let ConnectorMutation::Upsert(item) = mutation {
            label(&mut item.kind, &item.parent_subagent_id);
        }
    }
}

#[cfg(test)]
#[path = "wake_tests.rs"]
mod tests;
