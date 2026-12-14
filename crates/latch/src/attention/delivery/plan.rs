//! What a destination is sent: filters, the stale-delivery rule,
//! duplicate and out-of-order suppression, and coalescing. Pure functions
//! over journal events, so every rule is tested without a network.

use super::files::Progress;
use crate::attention::contract::{
    AttentionDestination, AttentionEvent, AttentionEventType, AttentionGapSnapshot,
    AttentionIncident,
};

/// Whether an event passes a destination's filters. Each list names exactly
/// what is delivered; an empty list delivers nothing.
pub fn event_matches(destination: &AttentionDestination, event: &AttentionEvent) -> bool {
    let filters = &destination.filters;
    destination.grants.observe_incidents
        && (filters.all_sessions || filters.sessions.contains(&event.session_ref))
        && filters.categories.contains(&event.category)
        && filters.urgencies.contains(&event.urgency)
        && filters.event_types.contains(&event.event_type)
}

/// Whether an incident belongs in a destination's snapshot.
pub fn incident_matches(destination: &AttentionDestination, incident: &AttentionIncident) -> bool {
    let filters = &destination.filters;
    destination.grants.observe_incidents
        && !filters.event_types.is_empty()
        && (filters.all_sessions || filters.sessions.contains(&incident.session_ref))
        && filters.categories.contains(&incident.category)
        && filters.urgencies.contains(&incident.urgency)
}

/// A gap snapshot cut down to what the destination may see: its incidents
/// and the coverage of its sessions only.
pub fn filter_snapshot(
    destination: &AttentionDestination,
    mut gap: AttentionGapSnapshot,
) -> AttentionGapSnapshot {
    gap.snapshot
        .incidents
        .retain(|incident| incident_matches(destination, incident));
    let filters = &destination.filters;
    gap.snapshot.coverage.retain(|coverage| {
        destination.grants.observe_incidents
            && (filters.all_sessions || filters.sessions.contains(&coverage.session_ref))
    });
    gap
}

/// Why an event is not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// Outside the filters or grants.
    Filtered,
    /// A revision the destination already has (a duplicate, or older).
    Stale,
    /// The incident is no longer open: an `opened`, `updated` or
    /// `acknowledged` would prompt a stale action. Its `resolved` event
    /// stands in for it.
    Superseded,
    /// A `resolved` of an incident the destination was never told about.
    NeverTold,
    /// A later `updated` of the same incident is already waiting.
    Coalesced,
}

/// Decides one event at index `index` of the pending `events`.
/// `is_open(incident)` is the incident's current state, read now: the
/// recheck that keeps retries from delivering a recovered blocker.
pub fn decide(
    destination: &AttentionDestination,
    progress: &Progress,
    events: &[AttentionEvent],
    index: usize,
    is_open: &dyn Fn(&str) -> bool,
) -> Result<(), Skip> {
    let event = &events[index];
    if !event_matches(destination, event) {
        return Err(Skip::Filtered);
    }
    let told = progress.sent.get(&event.incident_id);
    if told.is_some_and(|revision| event.revision <= *revision) {
        return Err(Skip::Stale);
    }
    if event.event_type == AttentionEventType::Resolved {
        // A destination whose filters could have told it about the incident
        // and did not is not told it resolved either: everything is dropped.
        let could_tell = destination.filters.event_types.iter().any(|kind| {
            matches!(
                kind,
                AttentionEventType::Opened
                    | AttentionEventType::Updated
                    | AttentionEventType::Acknowledged
            )
        });
        if told.is_none() && could_tell {
            return Err(Skip::NeverTold);
        }
        return Ok(());
    }
    if !is_open(&event.incident_id) {
        return Err(Skip::Superseded);
    }
    if event.event_type == AttentionEventType::Updated
        && events[index + 1..].iter().any(|later| {
            later.incident_id == event.incident_id
                && later.event_type == AttentionEventType::Updated
                && event_matches(destination, later)
        })
    {
        return Err(Skip::Coalesced);
    }
    Ok(())
}

/// The first event of `events` to send, if any.
pub fn first(
    destination: &AttentionDestination,
    progress: &Progress,
    events: &[AttentionEvent],
    is_open: &dyn Fn(&str) -> bool,
) -> Option<usize> {
    (0..events.len()).find(|index| decide(destination, progress, events, *index, is_open).is_ok())
}

/// Records that `event` was delivered.
pub fn record_sent(progress: &mut Progress, event: &AttentionEvent) {
    if event.event_type == AttentionEventType::Resolved {
        progress.sent.remove(&event.incident_id);
    } else {
        progress
            .sent
            .insert(event.incident_id.clone(), event.revision);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attention::contract::{
        AttentionCategory, AttentionDestinationFilters, AttentionDestinationKind,
        AttentionDestinationState, AttentionGrants, AttentionSummaryCode, AttentionUrgency,
    };

    fn destination() -> AttentionDestination {
        AttentionDestination {
            destination_id: "dst_t".to_owned(),
            kind: AttentionDestinationKind::Webhook,
            filters: AttentionDestinationFilters {
                all_sessions: false,
                sessions: vec!["ses_a".to_owned()],
                categories: vec![AttentionCategory::NeedsInput],
                urgencies: vec![AttentionUrgency::ActionRequired],
                event_types: vec![
                    AttentionEventType::Opened,
                    AttentionEventType::Updated,
                    AttentionEventType::Acknowledged,
                    AttentionEventType::Resolved,
                ],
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
        }
    }

    fn event(seq: u64, kind: AttentionEventType, incident: &str, revision: u64) -> AttentionEvent {
        AttentionEvent {
            schema: "latch.attention.event/1".to_owned(),
            event_id: format!("evt_{seq}_e"),
            event_type: kind,
            incident_id: incident.to_owned(),
            session_ref: "ses_a".to_owned(),
            revision,
            occurred_at: "2026-12-14T12:00:00.000Z".to_owned(),
            emitted_at: "2026-12-14T12:00:00.000Z".to_owned(),
            category: AttentionCategory::NeedsInput,
            urgency: AttentionUrgency::ActionRequired,
            human_action: true,
            summary: AttentionSummaryCode::WaitingForPermission,
            cursor: format!("e:{seq}"),
            synthetic: None,
        }
    }

    use AttentionEventType::{Acknowledged, Opened, Resolved, Updated};

    #[test]
    fn every_filter_dimension_and_the_grant_select() {
        let base = event(1, Opened, "inc_a", 1);
        assert!(event_matches(&destination(), &base));
        let mut other = base.clone();
        other.session_ref = "ses_b".to_owned();
        assert!(!event_matches(&destination(), &other), "session");
        let mut all = destination();
        all.filters.all_sessions = true;
        assert!(event_matches(&all, &other), "allSessions");
        let mut other = base.clone();
        other.category = AttentionCategory::SignInRequired;
        assert!(!event_matches(&destination(), &other), "category");
        let mut other = base.clone();
        other.urgency = AttentionUrgency::Waiting;
        assert!(!event_matches(&destination(), &other), "urgency");
        let mut only_resolved = destination();
        only_resolved.filters.event_types = vec![Resolved];
        assert!(!event_matches(&only_resolved, &base), "event type");
        let mut no_grant = destination();
        no_grant.grants.observe_incidents = false;
        assert!(!event_matches(&no_grant, &base), "grant");
        let mut empty = destination();
        empty.filters.categories.clear();
        assert!(
            !event_matches(&empty, &base),
            "an empty list delivers nothing"
        );
    }

    #[test]
    fn duplicates_and_older_revisions_are_not_sent_again() {
        let mut progress = Progress::default();
        let events = vec![event(1, Opened, "inc_a", 1), event(2, Updated, "inc_a", 2)];
        let open = |_: &str| true;
        assert_eq!(first(&destination(), &progress, &events, &open), Some(0));
        record_sent(&mut progress, &events[1]);
        assert_eq!(
            decide(&destination(), &progress, &events, 0, &open),
            Err(Skip::Stale)
        );
        assert_eq!(
            decide(&destination(), &progress, &events, 1, &open),
            Err(Skip::Stale)
        );
        // Out of order: a lower revision after a higher one is dropped.
        let late = vec![event(3, Acknowledged, "inc_a", 1)];
        assert_eq!(first(&destination(), &progress, &late, &open), None);
    }

    #[test]
    fn a_resolved_incident_replaces_its_pending_events_or_drops_them_all() {
        let closed = |_: &str| false;
        let pending = vec![
            event(1, Opened, "inc_a", 1),
            event(2, Updated, "inc_a", 2),
            event(3, Resolved, "inc_a", 3),
        ];
        // Never told: nothing at all.
        assert_eq!(
            first(&destination(), &Progress::default(), &pending, &closed),
            None
        );
        // Told about it (opened went out): the updated is replaced by one
        // resolved.
        let mut progress = Progress::default();
        record_sent(&mut progress, &pending[0]);
        assert_eq!(first(&destination(), &progress, &pending, &closed), Some(2));
        assert_eq!(
            decide(&destination(), &progress, &pending, 1, &closed),
            Err(Skip::Superseded)
        );
        // A destination that only takes resolved events gets them.
        let mut only_resolved = destination();
        only_resolved.filters.event_types = vec![Resolved];
        assert_eq!(
            first(&only_resolved, &Progress::default(), &pending, &closed),
            Some(2)
        );
    }

    #[test]
    fn consecutive_updates_of_one_incident_coalesce_to_the_latest() {
        let open = |_: &str| true;
        let mut progress = Progress::default();
        let events = vec![
            event(1, Opened, "inc_a", 1),
            event(2, Updated, "inc_a", 2),
            event(3, Updated, "inc_b", 1),
            event(4, Updated, "inc_a", 3),
            event(5, Updated, "inc_a", 4),
        ];
        record_sent(&mut progress, &events[0]);
        let sent: Vec<usize> = (0..events.len())
            .filter(|index| decide(&destination(), &progress, &events, *index, &open).is_ok())
            .collect();
        assert_eq!(sent, vec![2, 4]);
    }
}
