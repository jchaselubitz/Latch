//! How a `latch attention` command reaches the store.
//!
//! The gateway owner is the only writer, so with one running every command
//! asks it over its local socket. With none running the command takes the
//! gateway lock itself for as long as it needs, opens the store, answers and
//! lets go, so the lock ordering is the owner's: nothing here holds it across
//! a pause.

use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;

use super::ipc::{self, CallError, Request};
use super::service::Service;
use super::Failure;
use crate::attention::{attention_dir, Attention, Engine, EngineConfig, SystemClock, WatchdogMode};
use crate::conversation::GatewayLock;
use crate::session::paths::LatchHome;

/// How long a command waits for an owner that holds the lock but is not
/// answering yet (it is starting) before it gives up.
const OWNER_WAIT: Duration = Duration::from_secs(4);

/// A connection to wherever the store is served from.
pub enum Link {
    /// The running owner.
    Owner { path: std::path::PathBuf },
    /// This process, holding the gateway lock because no owner runs.
    Direct {
        service: Service,
        _lock: GatewayLock,
    },
}

impl Link {
    /// Finds the owner, or becomes the store's only user for a moment.
    pub fn open(home: &LatchHome) -> Result<Self, Failure> {
        let mode = WatchdogMode::read(home);
        if !mode.records() {
            return Err(Failure::new(
                "watchdog_off",
                "the watchdog is off (attention.watchdog = \"off\"), so nothing is recorded; \
                 run `latch config attention.watchdog shadow` to turn it on",
            ));
        }
        let socket = ipc::socket_path(home);
        let started = Instant::now();
        loop {
            // The owner answers on its socket whether or not this process
            // could take the lock, so ask it first.
            if probe(&socket) {
                return Ok(Self::Owner { path: socket });
            }
            if !crate::watchdog::owner::owner_running(home) {
                // An owner that started between the two looks keeps the lock.
                if let Ok(lock) = GatewayLock::acquire(home.root()) {
                    return Self::direct(home, mode, lock);
                }
            }
            if started.elapsed() >= OWNER_WAIT {
                return Err(Failure::new(
                    "owner_unavailable",
                    "the process that owns the gateway lock is not serving attention; \
                     check that it runs with attention.watchdog on or shadow",
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn direct(home: &LatchHome, mode: WatchdogMode, lock: GatewayLock) -> Result<Self, Failure> {
        let config = EngineConfig {
            mode,
            log: false,
            ..EngineConfig::default()
        };
        let engine = Engine::open(
            &attention_dir(home),
            config,
            std::sync::Arc::new(SystemClock),
            None,
        )
        .map_err(|error| Failure::new("store_error", format!("cannot open the store: {error}")))?;
        Ok(Self::Direct {
            service: Service::new(Attention::new(engine), None),
            _lock: lock,
        })
    }

    /// Whether the answers come from a running owner.
    pub fn has_owner(&self) -> bool {
        matches!(self, Self::Owner { .. })
    }

    /// Sends one request and decodes its result.
    pub fn call<T: DeserializeOwned>(&self, request: &Request) -> Result<T, Failure> {
        match self {
            Self::Owner { path } => {
                let wait = match request {
                    Request::Events { wait_ms, .. } | Request::StreamRead { wait_ms, .. } => {
                        Duration::from_millis(*wait_ms)
                    }
                    _ => Duration::ZERO,
                };
                ipc::call(path, request, wait + Duration::from_secs(30)).map_err(failure)
            }
            Self::Direct { service, .. } => {
                let value = ipc::execute(service, request)
                    .map_err(|error| Failure::new(error.code(), error.to_string()))?;
                serde_json::from_value(value)
                    .map_err(|error| Failure::new("failed", error.to_string()))
            }
        }
    }
}

fn failure(error: CallError) -> Failure {
    match error {
        CallError::Refused(refusal) => Failure::from_refusal(refusal),
        CallError::Unreachable(error) => Failure::new(
            "owner_unavailable",
            format!("the gateway owner stopped answering: {error}"),
        ),
        CallError::Protocol(message) => Failure::new("failed", message),
    }
}

/// Whether something answers on the owner's socket.
fn probe(socket: &std::path::Path) -> bool {
    std::os::unix::net::UnixStream::connect(socket).is_ok()
}
