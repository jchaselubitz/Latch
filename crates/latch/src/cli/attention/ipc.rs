//! The owner's local attention socket.
//!
//! The gateway owner (`latch serve` or the headless owner) is the only
//! writer of the attention store, so every `latch attention` command that
//! runs while an owner exists asks it, over `~/.latch/watchdog/attention.sock`
//! (owner-only, same user). One request per connection: a JSON line in, a
//! JSON line out. The socket speaks the same [`Service`] the gateway routes
//! do; it is not a second implementation.
//!
//! With no owner there is no socket, and the command takes the gateway lock
//! itself (see `client.rs`) and runs the same [`execute`].

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

use super::destinations::McpFilters;
use super::service::{Service, ServiceError};
use crate::attention::contract::{
    AttentionActorKind, AttentionCategory, AttentionDestinationState, AttentionEventType,
    AttentionNoteCode, AttentionPreferences, AttentionStatus, AttentionUrgency,
    AttentionWatchAgent,
};
use crate::attention::ListFilter;
use crate::cli::json::AttentionClearScope;
use crate::session::paths::{LatchHome, FILE_MODE};

/// Longest request line the owner reads.
const MAX_REQUEST_BYTES: u64 = 64 * 1024;
/// How long the owner waits for a request after a connection opens.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// `~/.latch/watchdog/attention.sock`.
pub fn socket_path(home: &LatchHome) -> PathBuf {
    crate::watchdog::owner::watchdog_dir(home).join("attention.sock")
}

/// Which incidents a `list` asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQuery {
    /// `open` (the default) or `resolved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AttentionStatus>,
    /// Only these categories.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<AttentionCategory>,
    /// Only these urgencies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urgencies: Vec<AttentionUrgency>,
    /// Only these sessions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
}

impl ListQuery {
    /// The engine's filter.
    pub fn filter(&self) -> ListFilter {
        ListFilter {
            status: self.status,
            categories: self.categories.clone(),
            urgencies: self.urgencies.clone(),
            sessions: self.sessions.clone(),
        }
    }
}

/// One request to the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Request {
    /// `latch.attention.list/1`.
    List {
        /// Filters.
        #[serde(flatten)]
        query: ListQuery,
    },
    /// One incident.
    Show {
        /// Incident id.
        id: String,
    },
    /// `latch.attention.history/1`.
    History {
        /// Page token of the previous answer.
        #[serde(default)]
        page: Option<String>,
        /// Page size.
        #[serde(default)]
        limit: Option<usize>,
    },
    /// Events after a cursor, or a gap.
    #[serde(rename_all = "camelCase")]
    Events {
        /// Cursor to resume after.
        #[serde(default)]
        after: Option<String>,
        /// Most events.
        #[serde(default)]
        limit: Option<usize>,
        /// Milliseconds to wait for news when there is none yet.
        #[serde(default)]
        wait_ms: u64,
    },
    /// Records who is looking.
    #[serde(rename_all = "camelCase")]
    Ack {
        /// Incident id.
        id: String,
        /// A note code.
        #[serde(default)]
        note: Option<AttentionNoteCode>,
        /// Who; the terminal's person when absent.
        #[serde(default)]
        actor_ref: Option<String>,
        /// A person (the default) or an agent such as an MCP client.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor_kind: Option<AttentionActorKind>,
    },
    /// The stored preferences.
    Prefs,
    /// Replaces the preferences.
    SetPrefs {
        /// The new preferences.
        preferences: AttentionPreferences,
    },
    /// Mutes or unmutes one session.
    Mute {
        /// Session id.
        session: String,
        /// Muted or not.
        muted: bool,
    },
    /// Sets how one session is watched.
    Watch {
        /// Session id.
        session: String,
        /// The agent to read it as; absent goes back to automatic.
        #[serde(default)]
        agent: Option<AttentionWatchAgent>,
    },
    /// Clears the store.
    Clear {
        /// What to clear.
        scope: AttentionClearScope,
    },
    /// Bounds and use.
    Stats,
    /// Every destination record.
    Destinations,
    /// Creates an MCP client destination and mints its bearer token.
    #[serde(rename_all = "camelCase")]
    AddMcpDestination {
        /// `observeIncidents`.
        observe: bool,
        /// `manageIncidents`.
        manage: bool,
        /// Every session, present and future.
        all_sessions: bool,
        /// Only these sessions.
        #[serde(default)]
        sessions: Vec<String>,
        /// Only these categories; empty means the defaults at subscribe.
        #[serde(default)]
        categories: Vec<AttentionCategory>,
        /// Only these urgencies; empty means the defaults at subscribe.
        #[serde(default)]
        urgencies: Vec<AttentionUrgency>,
        /// Only these event types; empty means the defaults at subscribe.
        #[serde(default)]
        event_types: Vec<AttentionEventType>,
    },
    /// Creates a `webhook` or `local_stream` destination.
    AddDestination {
        /// What to create.
        new: super::destinations::NewDestination,
    },
    /// One destination with its safe host-private facts.
    ShowDestination {
        /// Destination id.
        id: String,
    },
    /// Sends (or, for a local stream, queues) a synthetic event.
    TestDestination {
        /// Destination id.
        id: String,
    },
    /// One read of a `local_stream` destination.
    #[serde(rename_all = "camelCase")]
    StreamRead {
        /// Destination id.
        id: String,
        /// A cursor the reader has finished with.
        #[serde(default)]
        ack: Option<String>,
        /// Most events.
        #[serde(default)]
        limit: Option<usize>,
        /// Milliseconds to wait for news when there is none yet.
        #[serde(default)]
        wait_ms: u64,
    },
    /// Pauses, resumes or revokes a destination.
    SetDestinationState {
        /// Destination id.
        id: String,
        /// The new state.
        state: AttentionDestinationState,
    },
    /// An MCP client's `events/subscribe`: verify the callback, then store.
    McpSubscribe {
        /// The request.
        subscribe: super::mcp::events::Subscribe,
    },
    /// An MCP client's `events/unsubscribe`.
    McpUnsubscribe {
        /// The request.
        unsubscribe: super::mcp::events::Unsubscribe,
    },
}

/// A failed request, as it crosses the socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// Stable code.
    pub code: String,
    /// Detail.
    pub message: String,
}

impl From<&ServiceError> for Refusal {
    fn from(error: &ServiceError) -> Self {
        Self {
            code: error.code().to_owned(),
            message: error.to_string(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Response {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<Refusal>,
}

fn json<T: Serialize>(value: T) -> Value {
    serde_json::to_value(value).expect("attention documents serialize")
}

/// Runs one request to completion without waiting for news: an `events`
/// request answers with what is there now.
pub fn execute(service: &Service, request: &Request) -> Result<Value, ServiceError> {
    Ok(match request {
        Request::List { query } => json(service.list(&query.filter())),
        Request::Show { id } => json(service.incident(id)?),
        Request::History { page, limit } => json(service.history(page.as_deref(), *limit)?),
        Request::Events { after, limit, .. } => {
            json(service.events_after(after.as_deref(), *limit)?)
        }
        Request::Ack {
            id,
            note,
            actor_ref,
            actor_kind,
        } => json(service.acknowledge(
            id,
            actor_kind.unwrap_or(AttentionActorKind::Person),
            actor_ref.as_deref().unwrap_or(super::service::LOCAL_ACTOR),
            *note,
        )?),
        Request::Prefs => json(service.preferences()),
        Request::SetPrefs { preferences } => json(service.set_preferences(preferences.clone())?),
        Request::Mute { session, muted } => json(service.mute_session(session, *muted)?),
        Request::Watch { session, agent } => json(service.watch_session(session, *agent)?),
        Request::Clear { scope } => json(service.clear(*scope)?),
        Request::Stats => json(service.stats()),
        Request::Destinations => json(service.destinations()),
        Request::AddMcpDestination {
            observe,
            manage,
            all_sessions,
            sessions,
            categories,
            urgencies,
            event_types,
        } => json(service.add_mcp_destination_filtered(
            *observe,
            *manage,
            *all_sessions,
            sessions,
            McpFilters {
                categories,
                urgencies,
                event_types,
            },
        )?),
        Request::SetDestinationState { id, state } => {
            json(service.set_destination_state(id, *state)?)
        }
        Request::AddDestination { new } => json(service.add_destination(new)?),
        Request::ShowDestination { id } => json(service.show_destination(id)?),
        Request::StreamRead { id, ack, limit, .. } => {
            json(service.stream_read(id, ack.as_deref(), *limit)?)
        }
        Request::TestDestination { id } => {
            // Without an owner this runs on the caller's thread, which may
            // be inside no runtime: send from a thread of its own.
            let service = service.clone();
            let id = id.clone();
            let tested = std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| ServiceError::Store(error.to_string()))?
                    .block_on(service.test_destination(&id))
            })
            .join()
            .unwrap_or_else(|_| Err(ServiceError::Store("test failed".to_owned())))?;
            json(tested)
        }
        Request::McpSubscribe { subscribe } => {
            // The callback check is a network wait: same as a test.
            let service = service.clone();
            let subscribe = subscribe.clone();
            let subscribed = std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| ServiceError::Store(error.to_string()))?
                    .block_on(service.subscribe_events(&subscribe))
            })
            .join()
            .unwrap_or_else(|_| Err(ServiceError::Store("subscribe failed".to_owned())))?;
            json(subscribed)
        }
        Request::McpUnsubscribe { unsubscribe } => {
            service.unsubscribe_events(unsubscribe)?;
            serde_json::json!({})
        }
    })
}

/// The listening side, owned by the gateway owner. Dropping it closes the
/// socket and removes it.
pub struct Listener {
    path: PathBuf,
    task: JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Starts answering on `~/.latch/watchdog/attention.sock`. Must run inside
/// a tokio runtime.
pub fn serve(home: &LatchHome, service: Service) -> std::io::Result<Listener> {
    let dir = crate::watchdog::owner::ensure_dir(home)?;
    let path = dir.join("attention.sock");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(FILE_MODE))?;
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                // A transient accept failure must not end the service.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let service = service.clone();
            tokio::spawn(async move {
                let _ =
                    tokio::time::timeout(Duration::from_secs(60), answer(service, stream)).await;
            });
        }
    });
    Ok(Listener { path, task })
}

async fn answer(service: Service, stream: tokio::net::UnixStream) {
    // Only this user. The directory is already owner-only; this refuses a
    // peer that somehow reached the socket anyway.
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    if stream.peer_cred().map(|cred| cred.uid()).ok() != Some(me) {
        return;
    }
    let (reader, mut writer) = stream.into_split();
    let mut line = String::new();
    let mut reader = tokio::io::BufReader::new(reader.take(MAX_REQUEST_BYTES));
    let read = tokio::time::timeout(READ_TIMEOUT, reader.read_line(&mut line)).await;
    let response = match read {
        Ok(Ok(n)) if n > 0 => match serde_json::from_str::<Request>(line.trim()) {
            Ok(request) => dispatch(&service, request).await,
            Err(_) => failure(Refusal {
                code: "invalid_request".to_owned(),
                message: "malformed request".to_owned(),
            }),
        },
        _ => return,
    };
    let mut bytes = serde_json::to_vec(&response).expect("response serializes");
    bytes.push(b'\n');
    let _ = writer.write_all(&bytes).await;
    let _ = writer.shutdown().await;
}

fn failure(refusal: Refusal) -> Response {
    Response {
        ok: false,
        result: None,
        error: Some(refusal),
    }
}

async fn dispatch(service: &Service, request: Request) -> Response {
    let outcome = match &request {
        Request::Events {
            after,
            limit,
            wait_ms,
        } => service
            .events(after.as_deref(), *limit, Duration::from_millis(*wait_ms))
            .await
            .map(json),
        Request::StreamRead {
            id,
            ack,
            limit,
            wait_ms,
        } => service
            .stream(id, ack.as_deref(), *limit, Duration::from_millis(*wait_ms))
            .await
            .map(json),
        Request::TestDestination { id } => service.test_destination(id).await.map(json),
        Request::McpSubscribe { subscribe } => service.subscribe_events(subscribe).await.map(json),
        _ => {
            let service = service.clone();
            tokio::task::spawn_blocking(move || execute(&service, &request))
                .await
                .unwrap_or_else(|_| Err(ServiceError::Store("request failed".to_owned())))
        }
    };
    match outcome {
        Ok(result) => Response {
            ok: true,
            result: Some(result),
            error: None,
        },
        Err(error) => failure(Refusal::from(&error)),
    }
}

/// Why a call to the owner failed.
#[derive(Debug)]
pub enum CallError {
    /// Nothing answers on the socket.
    Unreachable(std::io::Error),
    /// The owner refused the request.
    Refused(Refusal),
    /// The owner answered with something that is not a response.
    Protocol(String),
}

/// Sends one request to the owner at `path` and reads its answer.
pub fn call<T: DeserializeOwned>(
    path: &Path,
    request: &Request,
    timeout: Duration,
) -> Result<T, CallError> {
    let mut stream = UnixStream::connect(path).map_err(CallError::Unreachable)?;
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_read_timeout(Some(timeout));
    let mut line = serde_json::to_vec(request).expect("request serializes");
    line.push(b'\n');
    stream
        .write_all(&line)
        .map_err(|error| CallError::Protocol(error.to_string()))?;
    let mut answer = String::new();
    BufReader::new(stream.take(16 * 1024 * 1024))
        .read_line(&mut answer)
        .map_err(|error| CallError::Protocol(error.to_string()))?;
    let response: Response = serde_json::from_str(answer.trim())
        .map_err(|error| CallError::Protocol(error.to_string()))?;
    if response.ok {
        let result = response
            .result
            .ok_or_else(|| CallError::Protocol("empty answer".to_owned()))?;
        serde_json::from_value(result).map_err(|error| CallError::Protocol(error.to_string()))
    } else {
        Err(CallError::Refused(response.error.unwrap_or(Refusal {
            code: "failed".to_owned(),
            message: "the owner refused the request".to_owned(),
        })))
    }
}
