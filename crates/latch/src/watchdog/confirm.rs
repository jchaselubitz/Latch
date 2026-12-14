//! Two-read confirmation of screen evaluations.
//!
//! The rules answer for one instant. A redraw can show a half-painted dialog
//! or a dialog that is already being dismissed, so a change in what the
//! screen shows counts only when two evaluations at least
//! [`CONFIRM_AFTER`] apart agree. That applies both ways: a prompt appears
//! after two matching reads and goes away after two reads without it.

use std::time::{Duration, Instant};

use super::observation::RetryInstant;
use crate::attention::contract::{AttentionCategory, AttentionKind};

/// Minimum distance between the two agreeing reads.
pub const CONFIRM_AFTER: Duration = Duration::from_millis(500);

/// Two retry instants this close are the same: a countdown read twice
/// resolves to instants that differ by the time between the reads' rounding.
const RETRY_TOLERANCE_SECONDS: u64 = 2;

/// One screen evaluation that found something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub rule_id: &'static str,
    pub rule_version: u32,
    pub category: AttentionCategory,
    pub kind: AttentionKind,
    pub retry_at: Option<RetryInstant>,
    /// Not compared: a countdown changes the screen but not the prompt.
    pub screen_hash: String,
}

impl Candidate {
    fn same(&self, other: &Candidate) -> bool {
        self.rule_id == other.rule_id
            && self.rule_version == other.rule_version
            && self.category == other.category
            && self.kind == other.kind
            && same_retry(self.retry_at.as_ref(), other.retry_at.as_ref())
    }
}

fn same_retry(left: Option<&RetryInstant>, right: Option<&RetryInstant>) -> bool {
    match (left, right) {
        (None, None) => true,
        (
            Some(RetryInstant::At { unix_seconds: a }),
            Some(RetryInstant::At { unix_seconds: b }),
        ) => a.abs_diff(*b) <= RETRY_TOLERANCE_SECONDS,
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

fn same(left: Option<&Candidate>, right: Option<&Candidate>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => a.same(b),
        _ => false,
    }
}

/// What one evaluation changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// The confirmed state stands.
    Unchanged,
    /// A different result was seen once; read again at `due`.
    Pending { due: Instant },
    /// The confirmed state changed from `from` to `to`.
    Changed {
        from: Option<Candidate>,
        to: Option<Candidate>,
    },
}

/// The confirmed screen state of one session.
#[derive(Debug, Default)]
pub(crate) struct Confirmer {
    confirmed: Option<Candidate>,
    pending: Option<(Option<Candidate>, Instant)>,
}

impl Confirmer {
    /// Feeds one evaluation read at `at`.
    pub(crate) fn step(&mut self, seen: Option<Candidate>, at: Instant) -> Step {
        if same(seen.as_ref(), self.confirmed.as_ref()) {
            self.pending = None;
            return Step::Unchanged;
        }
        match self.pending.take() {
            Some((pending, first)) if same(pending.as_ref(), seen.as_ref()) => {
                if at.duration_since(first) >= CONFIRM_AFTER {
                    let from = std::mem::replace(&mut self.confirmed, seen.clone());
                    Step::Changed { from, to: seen }
                } else {
                    // Keep the first read's time: the second must be far
                    // enough from the first, not from the last.
                    self.pending = Some((pending, first));
                    Step::Pending {
                        due: first + CONFIRM_AFTER,
                    }
                }
            }
            _ => {
                self.pending = Some((seen, at));
                Step::Pending {
                    due: at + CONFIRM_AFTER,
                }
            }
        }
    }

    /// Forgets an unconfirmed read: after lost observation, the next read
    /// starts confirmation over. The confirmed state stands.
    pub(crate) fn forget_pending(&mut self) {
        self.pending = None;
    }

    /// Whether a different result waits for its confirming read.
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// The confirmed observation, if any.
    pub(crate) fn confirmed(&self) -> Option<&Candidate> {
        self.confirmed.as_ref()
    }

    /// Drops everything, returning what was confirmed.
    pub(crate) fn take(&mut self) -> Option<Candidate> {
        self.pending = None;
        self.confirmed.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trust(hash: &str) -> Candidate {
        Candidate {
            rule_id: "claude.workspace_trust",
            rule_version: 1,
            category: AttentionCategory::NeedsInput,
            kind: AttentionKind::WorkspaceTrust,
            retry_at: None,
            screen_hash: hash.into(),
        }
    }

    fn retry(at: u64) -> Candidate {
        Candidate {
            rule_id: "claude.api_retry",
            rule_version: 1,
            category: AttentionCategory::ConnectionProblem,
            kind: AttentionKind::Retrying,
            retry_at: Some(RetryInstant::At { unix_seconds: at }),
            screen_hash: format!("h{at}"),
        }
    }

    #[test]
    fn one_read_never_confirms_and_two_reads_too_close_do_not_either() {
        let start = Instant::now();
        let mut confirmer = Confirmer::default();
        assert_eq!(
            confirmer.step(Some(trust("a")), start),
            Step::Pending {
                due: start + CONFIRM_AFTER
            }
        );
        assert_eq!(
            confirmer.step(Some(trust("a")), start + Duration::from_millis(300)),
            Step::Pending {
                due: start + CONFIRM_AFTER
            }
        );
        assert!(confirmer.confirmed().is_none());
        assert_eq!(
            confirmer.step(Some(trust("b")), start + CONFIRM_AFTER),
            Step::Changed {
                from: None,
                to: Some(trust("b"))
            }
        );
        assert_eq!(
            confirmer.step(Some(trust("c")), start + Duration::from_secs(5)),
            Step::Unchanged
        );
    }

    #[test]
    fn a_flicker_is_never_confirmed_and_clearing_needs_two_reads() {
        let start = Instant::now();
        let mut confirmer = Confirmer::default();
        confirmer.step(Some(trust("a")), start);
        // The prompt vanished in between: start over.
        confirmer.step(None, start + Duration::from_millis(600));
        assert!(matches!(
            confirmer.step(Some(trust("a")), start + Duration::from_millis(1200)),
            Step::Pending { .. }
        ));
        assert!(matches!(
            confirmer.step(Some(trust("a")), start + Duration::from_millis(1700)),
            Step::Changed { from: None, .. }
        ));
        assert!(matches!(
            confirmer.step(None, start + Duration::from_millis(2000)),
            Step::Pending { .. }
        ));
        assert_eq!(confirmer.confirmed(), Some(&trust("a")));
        assert_eq!(
            confirmer.step(None, start + Duration::from_millis(2500)),
            Step::Changed {
                from: Some(trust("a")),
                to: None
            }
        );
    }

    #[test]
    fn a_countdown_read_twice_is_one_observation_but_a_new_retry_time_is_a_change() {
        let start = Instant::now();
        let mut confirmer = Confirmer::default();
        confirmer.step(Some(retry(1_000)), start);
        assert!(matches!(
            confirmer.step(Some(retry(1_001)), start + CONFIRM_AFTER),
            Step::Changed { .. }
        ));
        assert_eq!(
            confirmer.step(Some(retry(1_002)), start + Duration::from_secs(1)),
            Step::Unchanged
        );
        confirmer.step(Some(retry(1_060)), start + Duration::from_secs(2));
        assert!(matches!(
            confirmer.step(Some(retry(1_060)), start + Duration::from_secs(3)),
            Step::Changed {
                from: Some(_),
                to: Some(_)
            }
        ));
    }

    #[test]
    fn forgetting_a_pending_read_restarts_confirmation() {
        let start = Instant::now();
        let mut confirmer = Confirmer::default();
        confirmer.step(Some(trust("a")), start);
        confirmer.forget_pending();
        assert!(!confirmer.has_pending());
        assert!(matches!(
            confirmer.step(Some(trust("a")), start + Duration::from_secs(1)),
            Step::Pending { .. }
        ));
    }
}
