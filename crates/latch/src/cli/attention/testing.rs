//! Test support: a service over a store seeded through the real engine.

use std::path::Path;
use std::sync::Arc;

use super::service::Service;
use crate::attention::contract::{AttentionCategory, AttentionKind, AttentionSource};
use crate::attention::{Attention, Clock, Engine, EngineConfig, SystemClock, WatchdogMode};
use crate::watchdog::{Evidence, WatchChange, WatchEvent};

/// The workspace-trust blocker the screen rules report.
pub fn trust() -> Evidence {
    Evidence {
        source: AttentionSource::Screen,
        key: "claude.workspace_trust".to_owned(),
        category: AttentionCategory::NeedsInput,
        kind: AttentionKind::WorkspaceTrust,
        retry_at: None,
        rule: None,
        request_kind: None,
        agent: None,
        screen_hash: Some("0011223344556677".to_owned()),
    }
}

/// A permission request from the Hub.
pub fn permission(request: &str) -> Evidence {
    Evidence {
        source: AttentionSource::Structured,
        key: request.to_owned(),
        category: AttentionCategory::NeedsInput,
        kind: AttentionKind::Permission,
        retry_at: None,
        rule: None,
        request_kind: None,
        agent: None,
        screen_hash: None,
    }
}

/// A service over a fresh engine in `dir`, in `mode`, with no runtime.
pub fn service(dir: &Path, mode: WatchdogMode) -> Service {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let engine = Engine::open(
        dir,
        EngineConfig {
            mode,
            ..EngineConfig::default()
        },
        clock,
        None,
    )
    .expect("engine");
    Service::new(Attention::new(engine), None)
}

/// Reports `evidence` for `session` as the observer would.
pub fn observe(service: &Service, session: &str, seq: u64, evidence: Evidence) {
    send(service, session, seq, WatchChange::Observed { evidence });
}

/// Reports that the blocker in `evidence` is gone.
pub fn clear(service: &Service, session: &str, seq: u64, evidence: &Evidence) {
    send(
        service,
        session,
        seq,
        WatchChange::Cleared {
            source: evidence.source,
            key: evidence.key.clone(),
            reason: crate::watchdog::ClearReason::Gone,
        },
    );
}

fn send(service: &Service, session: &str, seq: u64, change: WatchChange) {
    let at = SystemClock.now_ms();
    let event = WatchEvent {
        seq,
        session: session.to_owned(),
        at_unix_ms: at,
        change,
    };
    service.attention().with(|engine| engine.apply(&event));
}
