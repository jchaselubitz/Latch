//! Human output of `latch attention`: fixed sentences chosen by code, never
//! text taken from a session.

use std::fmt::Write as _;

use crate::attention::clock::parse_rfc3339;
use crate::attention::contract::{
    AttentionCategory, AttentionCoverage, AttentionCoverageReason, AttentionEvent,
    AttentionEventType, AttentionIncident, AttentionList, AttentionPreferences, AttentionStatus,
    AttentionSuggestedAction, AttentionSummaryCode, AttentionUrgency,
};

use super::service::StatsReport;

/// The sentence for a summary code.
pub fn summary(code: AttentionSummaryCode) -> &'static str {
    match code {
        AttentionSummaryCode::WaitingForDirectoryTrust => "Waiting for directory trust",
        AttentionSummaryCode::WaitingForPermission => "Waiting for permission",
        AttentionSummaryCode::WaitingForChoice => "Waiting for a choice",
        AttentionSummaryCode::WaitingForConfirmation => "Waiting for confirmation",
        AttentionSummaryCode::WaitingForAnswer => "Waiting for an answer",
        AttentionSummaryCode::WaitingForPlanApproval => "Waiting for plan approval",
        AttentionSummaryCode::WaitingForInformation => "Waiting for information",
        AttentionSummaryCode::SignInRequired => "Sign-in required",
        AttentionSummaryCode::ConnectionRetrying => "Connection problem, retrying",
        AttentionSummaryCode::ConnectionRetriesExhausted => "Connection retries exhausted",
        AttentionSummaryCode::RateLimitWaiting => "Rate limited, waiting",
        AttentionSummaryCode::RateLimitActionRequired => "Rate limit needs action",
        AttentionSummaryCode::AgentExitedUnexpectedly => "Agent exited unexpectedly",
        AttentionSummaryCode::AgentReturnedToShell => "Agent returned to the shell",
        AttentionSummaryCode::PossiblyStalled => "Possibly stalled",
        AttentionSummaryCode::Unknown => "Needs attention",
    }
}

/// The sentence for a suggested action.
pub fn action(action: AttentionSuggestedAction) -> &'static str {
    match action {
        AttentionSuggestedAction::OpenTerminal => "Open terminal",
        AttentionSuggestedAction::OpenConversation => "Open conversation",
        AttentionSuggestedAction::Wait => "Wait",
        AttentionSuggestedAction::SignIn => "Sign in",
        AttentionSuggestedAction::Unknown => "Check the session",
    }
}

fn urgency(urgency: AttentionUrgency) -> &'static str {
    match urgency {
        AttentionUrgency::ActionRequired => "action required",
        AttentionUrgency::Waiting => "waiting",
        AttentionUrgency::Advisory => "advisory",
    }
}

fn category(category: AttentionCategory) -> &'static str {
    match category {
        AttentionCategory::NeedsInput => "needs input",
        AttentionCategory::SignInRequired => "sign-in required",
        AttentionCategory::ConnectionProblem => "connection problem",
        AttentionCategory::RateLimited => "rate limited",
        AttentionCategory::AgentStopped => "agent stopped",
        AttentionCategory::PossiblyStalled => "possibly stalled",
        AttentionCategory::Unknown => "needs attention",
    }
}

fn reason(reason: AttentionCoverageReason) -> &'static str {
    match reason {
        AttentionCoverageReason::Capacity => "the watch limit was reached",
        AttentionCoverageReason::NoOwner => "no gateway owner is running",
        AttentionCoverageReason::ObservationLost => "observation was lost",
        AttentionCoverageReason::UnsupportedAgent => "the agent is not supported",
        AttentionCoverageReason::UnsupportedVersion => "the agent version is not supported",
        AttentionCoverageReason::UnsupportedLanguage => "the agent's language is not supported",
        AttentionCoverageReason::ScreenOnly => "only the screen can be read",
    }
}

/// "45 s", "3 min", "2 h", "5 d".
pub fn elapsed(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds} s"),
        60..=3599 => format!("{} min", seconds / 60),
        3600..=86_399 => format!("{} h", seconds / 3600),
        _ => format!("{} d", seconds / 86_400),
    }
}

fn seconds_between(from: &str, to_ms: u64) -> u64 {
    parse_rfc3339(from)
        .map(|from_ms| to_ms.saturating_sub(from_ms) / 1000)
        .unwrap_or(0)
}

/// The two lines of one incident: the status line, then its identity.
pub fn incident(incident: &AttentionIncident, now_ms: u64, name: Option<&str>) -> String {
    let end_ms = incident
        .resolved_at
        .as_deref()
        .and_then(parse_rfc3339)
        .unwrap_or(now_ms);
    let age = elapsed(seconds_between(&incident.opened_at, end_ms));
    let mut text = String::new();
    let _ = write!(text, "{} · {age}", summary(incident.summary_code));
    if incident.status == AttentionStatus::Open {
        let _ = write!(text, " · {}", action(incident.suggested_action));
    } else {
        text.push_str(" · resolved");
        if let Some(resolution) = incident.resolution {
            let _ = write!(
                text,
                " ({})",
                serde_json::to_value(resolution)
                    .ok()
                    .and_then(|value| value.as_str().map(|s| s.replace('_', " ")))
                    .unwrap_or_default()
            );
        }
    }
    let _ = write!(
        text,
        "\n    {}  {}",
        incident.incident_id, incident.session_ref
    );
    if let Some(name) = name {
        let _ = write!(text, " ({name})");
    }
    let _ = write!(
        text,
        "  {}, {}",
        category(incident.category),
        urgency(incident.urgency)
    );
    if incident.muted {
        text.push_str(", muted");
    }
    if !incident.acknowledgements.is_empty() {
        let _ = write!(
            text,
            ", acknowledged by {}",
            incident.acknowledgements.len()
        );
    }
    if incident.observation == crate::attention::contract::AttentionObservation::Unknown {
        text.push_str(", observation lost");
    }
    if incident.coverage != AttentionCoverage::Full {
        text.push_str(", limited coverage");
    }
    text
}

/// What the list says about coverage, capacity and the store's bounds.
pub fn warnings(list: &AttentionList, stats: Option<&StatsReport>, has_owner: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if !has_owner {
        lines.push(
            "warning: no watchdog owner is running; these are the incidents as last recorded"
                .to_owned(),
        );
    }
    for row in &list.coverage {
        match row.coverage {
            AttentionCoverage::Full => {}
            AttentionCoverage::Limited | AttentionCoverage::Unavailable => {
                let what = if row.coverage == AttentionCoverage::Limited {
                    "limited coverage"
                } else {
                    "not watched"
                };
                match row.reason {
                    Some(why) => lines.push(format!(
                        "warning: {} has {what}: {}",
                        row.session_ref,
                        reason(why)
                    )),
                    None => lines.push(format!("warning: {} has {what}", row.session_ref)),
                }
            }
        }
    }
    if list.capacity.dropped > 0 {
        lines.push(format!(
            "warning: watching {} of {} running sessions (limit {}); {} not watched",
            list.capacity.watched,
            list.capacity.watched + list.capacity.dropped,
            list.capacity.limit,
            list.capacity.dropped
        ));
    }
    if let Some(stats) = stats {
        if stats.refused_open > 0 {
            lines.push(format!(
                "warning: {} incident(s) were not opened because the limit of {} open incidents was reached",
                stats.refused_open, stats.open_limit
            ));
        } else if stats.open_limit > 0 && stats.open * 10 >= stats.open_limit * 9 {
            lines.push(format!(
                "warning: {} of {} open incidents held",
                stats.open, stats.open_limit
            ));
        }
    }
    lines
}

/// Why phone alerts are not reaching the phone, in mode `on` only (W8b):
/// neither Desktop nor the headless owner is forwarding, or the headless
/// forwarder cannot (Remote Access off, not enrolled, no usable credential,
/// control plane failing). `None` when a forwarder delivers or the mode
/// sends no alerts.
pub fn push_warning(home: &crate::session::paths::LatchHome) -> Option<String> {
    if crate::attention::WatchdogMode::read(home) != crate::attention::WatchdogMode::On {
        return None;
    }
    crate::cli::serve::attention::forward::delivery_problem(home, crate::util::unix_secs())
        .map(|why| format!("warning: phone alerts are not being sent: {why}"))
}

/// One journal event as a line of `watch`.
pub fn event(event: &AttentionEvent) -> String {
    let kind = match event.event_type {
        AttentionEventType::Opened => "opened",
        AttentionEventType::Updated => "updated",
        AttentionEventType::Acknowledged => "acknowledged",
        AttentionEventType::Resolved => "resolved",
    };
    format!(
        "{}  {kind:<12} {}  r{}  {}  {}  {}",
        event.occurred_at,
        event.incident_id,
        event.revision,
        event.session_ref,
        category(event.category),
        summary(event.summary)
    )
}

/// The preferences, one fact per line.
pub fn preferences(preferences: &AttentionPreferences) -> String {
    let mut text = String::new();
    let muted: Vec<_> = preferences
        .muted_categories
        .iter()
        .map(|c| category(*c))
        .collect();
    let _ = writeln!(
        text,
        "muted categories: {}",
        if muted.is_empty() {
            "none".to_owned()
        } else {
            muted.join(", ")
        }
    );
    let _ = writeln!(
        text,
        "muted sessions:   {}",
        if preferences.muted_sessions.is_empty() {
            "none".to_owned()
        } else {
            preferences.muted_sessions.join(", ")
        }
    );
    let _ = writeln!(
        text,
        "stall advisory:   {}{}",
        if preferences.stall.enabled {
            "on"
        } else {
            "off"
        },
        if preferences.stall.enabled {
            format!(" after {}", elapsed(preferences.stall.after_seconds))
        } else {
            String::new()
        }
    );
    let watches: Vec<_> = preferences
        .explicit_watches
        .iter()
        .map(|watch| {
            format!(
                "{} as {}",
                watch.session_ref,
                serde_json::to_value(watch.agent)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            )
        })
        .collect();
    let _ = write!(
        text,
        "explicit watches: {}",
        if watches.is_empty() {
            "none".to_owned()
        } else {
            watches.join(", ")
        }
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_time_rounds_down_to_one_unit() {
        assert_eq!(elapsed(0), "0 s");
        assert_eq!(elapsed(59), "59 s");
        assert_eq!(elapsed(60), "1 min");
        assert_eq!(elapsed(3 * 60 + 59), "3 min");
        assert_eq!(elapsed(7200), "2 h");
        assert_eq!(elapsed(3 * 86_400 + 5), "3 d");
    }

    #[test]
    fn the_row_names_the_reason_the_time_and_the_action() {
        let fixture = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/attention/v1/incident-needs-input.json"),
        )
        .unwrap();
        let incident_doc: AttentionIncident = serde_json::from_str(&fixture).unwrap();
        let opened = parse_rfc3339(&incident_doc.opened_at).unwrap();
        let line = incident(&incident_doc, opened + 3 * 60_000, None);
        assert!(
            line.starts_with("Waiting for directory trust · 3 min · Open terminal"),
            "{line}"
        );
    }
}
