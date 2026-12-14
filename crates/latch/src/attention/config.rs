//! The watchdog mode switch, timing policy and store bounds.
//!
//! Timing defaults are decision D9 (`docs/DECISION_SESSION_WATCHDOG.md`);
//! bounds are decision D4 (`docs/DECISION_ATTENTION_INBOX.md`). Both are
//! configuration with these defaults, so shadow mode can tune them.

use std::time::Duration;

use crate::session::paths::LatchHome;

/// Config key in `~/.latch/config.toml`: `off`, `shadow` or `on`.
pub const MODE_KEY: &str = "attention.watchdog";

/// `attention.watchdog`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WatchdogMode {
    /// No watchdog runtime, no headless owner, no incident engine. Nothing
    /// under `~/.latch/attention/` is created or written: behaviour is what
    /// it was before the watchdog existed.
    Off,
    /// Incidents are recorded and readable; nothing is notified.
    #[default]
    Shadow,
    /// Incidents are recorded and alerts are offered to notifiers.
    On,
}

impl WatchdogMode {
    /// Parses a config value. Anything but `off` or `on` is the default,
    /// `shadow`, so a typo never turns notifications on.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" => Self::Off,
            "on" => Self::On,
            _ => Self::Shadow,
        }
    }

    /// The mode configured for `home`. A config file that cannot be read
    /// means the default.
    pub fn read(home: &LatchHome) -> Self {
        match crate::cli::manage::config_value(home, MODE_KEY) {
            Ok(Some(value)) => Self::parse(&value),
            _ => Self::default(),
        }
    }

    /// Whether incidents are recorded.
    pub fn records(self) -> bool {
        self != Self::Off
    }

    /// Whether alerts are offered to notifiers.
    pub fn notifies(self) -> bool {
        self == Self::On
    }

    /// The config spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Shadow => "shadow",
            Self::On => "on",
        }
    }
}

/// When an incident opens, becomes alertable, or resolves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timing {
    /// A connection problem retrying this long becomes alertable (D9: 60 s).
    pub connection_alert_after: Duration,
    /// A rate limit whose wait exceeds this becomes alertable (D9: 5 min).
    pub rate_limit_alert_over: Duration,
    /// An abnormal exit waits this long for a "stop requested through
    /// Latch" notice before it counts as a crash.
    pub exit_grace: Duration,
    /// A stop request this recent explains an exit.
    pub stop_request_window: Duration,
    /// After observation comes back, wait this long for the runtime's
    /// recheck before reporting anything about the session.
    pub live_recheck: Duration,
    /// After an owner restart (or a session coming back under watch),
    /// incidents found open wait this long for their evidence to be
    /// confirmed again before they are resolved.
    pub restart_recheck: Duration,
    /// An `agent_stopped` incident of a session that has exited resolves as
    /// `expired` after this long.
    pub stopped_expiry: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            connection_alert_after: Duration::from_secs(60),
            rate_limit_alert_over: Duration::from_secs(5 * 60),
            exit_grace: Duration::from_secs(2),
            stop_request_window: Duration::from_secs(30),
            live_recheck: Duration::from_millis(1_500),
            restart_recheck: Duration::from_secs(10),
            stopped_expiry: Duration::from_secs(24 * 3600),
        }
    }
}

/// Default stall advisory delay when the owner turns it on (D9: 15 min).
pub const DEFAULT_STALL_AFTER_SECONDS: u64 = 15 * 60;

/// Store bounds and pruning schedule (D4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bounds {
    /// Open incidents held at once.
    pub max_open: usize,
    /// Resolved incidents kept.
    pub max_history: usize,
    /// Resolved incidents older than this are pruned.
    pub history_age: Duration,
    /// Journal events kept: a hard cap, even for undelivered events.
    pub max_journal: usize,
    /// Journal events older than this are pruned unless a destination has
    /// not been sent them yet.
    pub journal_age: Duration,
    /// Prune after this many journal appends.
    pub prune_every_appends: u64,
    /// Prune this often while the owner runs.
    pub prune_interval: Duration,
    /// Acknowledgements kept per incident (the contract allows 16).
    pub max_acknowledgements: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            max_open: 200,
            max_history: 500,
            history_age: Duration::from_secs(30 * 24 * 3600),
            max_journal: 5_000,
            journal_age: Duration::from_secs(30 * 24 * 3600),
            prune_every_appends: 100,
            prune_interval: Duration::from_secs(3600),
            max_acknowledgements: 16,
        }
    }
}

/// Everything the engine is configured with.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EngineConfig {
    /// Recording and notification mode.
    pub mode: WatchdogMode,
    /// Timing policy.
    pub timing: Timing,
    /// Store bounds.
    pub bounds: Bounds,
    /// Write one line per incident change to stderr (ids and codes only).
    pub log: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_off_and_on_leave_the_default() {
        assert_eq!(WatchdogMode::parse("off"), WatchdogMode::Off);
        assert_eq!(WatchdogMode::parse(" ON "), WatchdogMode::On);
        assert_eq!(WatchdogMode::parse("shadow"), WatchdogMode::Shadow);
        assert_eq!(WatchdogMode::parse("of"), WatchdogMode::Shadow);
        assert!(!WatchdogMode::Shadow.notifies());
        assert!(WatchdogMode::Shadow.records());
        assert!(!WatchdogMode::Off.records());
    }

    #[test]
    fn the_mode_comes_from_the_config_file() {
        let root = tempfile::tempdir().unwrap();
        let home = LatchHome::new(root.path());
        assert_eq!(WatchdogMode::read(&home), WatchdogMode::Shadow);
        std::fs::write(home.config_file(), "attention.watchdog = \"on\"\n").unwrap();
        assert_eq!(WatchdogMode::read(&home), WatchdogMode::On);
        std::fs::write(home.config_file(), "attention.watchdog = \"off\"\n").unwrap();
        assert_eq!(WatchdogMode::read(&home), WatchdogMode::Off);
    }
}
