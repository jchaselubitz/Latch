//! The Latch MCP server: attention for assistants.
//!
//! An assistant connected over MCP can read the attention inbox and, with a
//! separate grant, acknowledge an incident. It reads incident metadata only:
//! categories, codes, timestamps and session ids. It never sees screen text,
//! directories, commands, session names or transcript content, and there is
//! no tool that reads or drives a terminal.
//!
//! Two transports share one [`Server`]:
//!
//! - **stdio** ([`stdio`]): `latch mcp --destination <id>`, started by a
//!   local MCP host. Each request reaches the store the way `latch attention`
//!   does: through the gateway owner's socket, or, with no owner, by taking
//!   the gateway lock for that one request.
//! - **Streamable HTTP** ([`http`]): a loopback-only endpoint the gateway
//!   owner serves when `attention.mcp_http_port` is set. Every request needs
//!   the destination's bearer token. Remote assistants reach it through a
//!   tunnel the user runs (for Dot: OpenAI Secure MCP Tunnel); Latch opens no
//!   other listener.
//!
//! Protocol revision: MCP `2025-11-25`, the latest revision with the
//! `initialize` handshake (a "legacy" revision in the terms of `2026-07-28`).
//! `2025-06-18` is also accepted at `initialize`. The stateless `2026-07-28`
//! revision is not implemented: `server/discover` answers "method not found",
//! which a dual-era client reads as "fall back to `initialize`".
//!
//! Every MCP client is a destination record (`latch attention destinations
//! add --kind mcp`). Its grants decide what it may call: `observeIncidents`
//! the read tools, `manageIncidents` `acknowledge_attention`. Its session
//! filter limits every answer. Its state is read again on every request, so
//! pausing and revoking take effect on the next one.

pub mod http;
pub mod stdio;
mod tools;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::ipc::Request;
use super::service::Service;
use super::Failure;
use crate::attention::contract::{
    AttentionDestination, AttentionDestinationKind, AttentionDestinationState,
};

/// The protocol revision this server implements and answers with when a
/// client asks for one it does not know.
pub const PROTOCOL_VERSION: &str = "2025-11-25";
/// Revisions accepted at `initialize`.
pub const SUPPORTED_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18"];
/// Longest JSON-RPC message accepted, on either transport.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// Tool calls one destination may make per minute.
pub const CALLS_PER_MINUTE: u32 = 120;
/// The name this server gives in `serverInfo`.
pub const SERVER_NAME: &str = "latch-attention";

/// JSON-RPC: invalid JSON.
pub const PARSE_ERROR: i64 = -32700;
/// JSON-RPC: not a valid request object.
pub const INVALID_REQUEST: i64 = -32600;
/// JSON-RPC: unknown method.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC: invalid parameters (also an unknown tool, per MCP).
pub const INVALID_PARAMS: i64 = -32602;
/// JSON-RPC: the server failed.
pub const INTERNAL_ERROR: i64 = -32603;
/// Server-defined: the destination may not do this. `error.data.code`
/// says why: `destination_not_found`, `destination_revoked`,
/// `destination_paused`, `grant_required`, `rate_limited`, `watchdog_off`,
/// `owner_unavailable`.
pub const ACCESS_DENIED: i64 = -32001;

const INSTRUCTIONS: &str = "Latch attention: blockers in the user's Latch terminal sessions that \
the agent in the session cannot report itself, such as a directory-trust or permission prompt. \
Results hold metadata only (categories, codes, timestamps, session ids). Acknowledging an \
incident records that you are investigating; it resolves nothing, approves nothing and does not \
silence the person's own alerts. Only the person can answer a prompt in the terminal.";

/// Where a server's requests are answered.
pub trait Backend: Send + Sync {
    /// Runs one attention request.
    fn call(&self, request: &Request) -> Result<Value, Failure>;
}

/// The store as `latch attention` reaches it: the running owner over its
/// socket, or, with none, this process holding the gateway lock for the one
/// request. Used by the stdio transport.
pub struct LinkBackend {
    home: crate::session::paths::LatchHome,
}

impl LinkBackend {
    /// For the store under `home`.
    pub fn new(home: crate::session::paths::LatchHome) -> Self {
        Self { home }
    }
}

impl Backend for LinkBackend {
    fn call(&self, request: &Request) -> Result<Value, Failure> {
        // Opened per request and dropped at once: never hold the gateway
        // lock while waiting for the client.
        super::client::Link::open(&self.home)?.call(request)
    }
}

/// The owner's own engine. Used by the HTTP transport, which runs inside
/// the owner.
pub struct ServiceBackend {
    service: Service,
}

impl ServiceBackend {
    /// Over `service`.
    pub fn new(service: Service) -> Self {
        Self { service }
    }
}

impl Backend for ServiceBackend {
    fn call(&self, request: &Request) -> Result<Value, Failure> {
        super::ipc::execute(&self.service, request)
            .map_err(|error| Failure::new(error.code(), error.to_string()))
    }
}

/// What a transport keeps between messages of one client.
#[derive(Debug, Clone, Copy)]
pub struct Session {
    initialized: bool,
}

impl Session {
    /// A stdio client: it must `initialize` before anything but `ping`.
    pub fn handshake() -> Self {
        Self { initialized: false }
    }

    /// An HTTP client: this server issues no `MCP-Session-Id`, so every
    /// POST stands alone and needs no earlier `initialize`.
    pub fn stateless() -> Self {
        Self { initialized: true }
    }
}

/// A JSON-RPC error response.
pub fn error_response(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut error = json!({ "code": code, "message": message });
    if let Some(data) = data {
        error["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

fn result_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn access_error(id: Value, failure: &Failure) -> Value {
    error_response(
        id,
        ACCESS_DENIED,
        &failure.message,
        Some(json!({ "code": failure.code })),
    )
}

/// The MCP server, independent of transport.
pub struct Server<B> {
    backend: B,
    calls: Mutex<HashMap<String, (Instant, u32)>>,
}

impl<B: Backend> Server<B> {
    /// Over `backend`.
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            calls: Mutex::new(HashMap::new()),
        }
    }

    /// The destination record, read fresh, if it may use MCP at all.
    fn access(&self, destination_id: &str) -> Result<AttentionDestination, Failure> {
        let destinations: Vec<AttentionDestination> =
            serde_json::from_value(self.backend.call(&Request::Destinations)?)
                .map_err(|error| Failure::new("failed", error.to_string()))?;
        let destination = destinations
            .into_iter()
            .find(|known| known.destination_id == destination_id)
            .filter(|known| known.kind == AttentionDestinationKind::McpEvents)
            .ok_or_else(|| {
                Failure::new(
                    "destination_not_found",
                    format!(
                        "no MCP destination {destination_id}; create one with \
                         `latch attention destinations add --kind mcp`"
                    ),
                )
            })?;
        match destination.state {
            AttentionDestinationState::Revoked => Err(Failure::new(
                "destination_revoked",
                format!("destination {destination_id} was revoked"),
            )),
            AttentionDestinationState::Paused => Err(Failure::new(
                "destination_paused",
                format!(
                    "destination {destination_id} is paused; \
                     `latch attention destinations resume {destination_id}` turns it back on"
                ),
            )),
            AttentionDestinationState::Active | AttentionDestinationState::Failing => {
                Ok(destination)
            }
        }
    }

    fn admit_call(&self, destination_id: &str) -> Result<(), Failure> {
        let mut calls = self
            .calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        let entry = calls.entry(destination_id.to_owned()).or_insert((now, 0));
        if now.duration_since(entry.0) >= Duration::from_secs(60) {
            *entry = (now, 0);
        }
        if entry.1 >= CALLS_PER_MINUTE {
            return Err(Failure::new(
                "rate_limited",
                format!("at most {CALLS_PER_MINUTE} tool calls a minute"),
            ));
        }
        entry.1 += 1;
        Ok(())
    }

    /// Answers one parsed JSON-RPC message from the client acting as
    /// `destination_id`. `None` means nothing is sent back (a notification
    /// or a response).
    pub fn handle(
        &self,
        destination_id: &str,
        session: &mut Session,
        message: Value,
    ) -> Option<Value> {
        let Value::Object(message) = message else {
            return Some(error_response(
                Value::Null,
                INVALID_REQUEST,
                "a message is one JSON-RPC object; batches are not supported",
                None,
            ));
        };
        let id = message.get("id").cloned();
        let id_valid = match &id {
            None => true,
            Some(Value::String(_)) => true,
            Some(Value::Number(number)) => number.is_i64() || number.is_u64(),
            Some(_) => false,
        };
        if message.get("jsonrpc") != Some(&Value::String("2.0".to_owned())) || !id_valid {
            return Some(error_response(
                if id_valid {
                    id.unwrap_or(Value::Null)
                } else {
                    Value::Null
                },
                INVALID_REQUEST,
                "not a JSON-RPC 2.0 message",
                None,
            ));
        }
        let method = match message.get("method") {
            Some(Value::String(method)) => method.clone(),
            None if id.is_some()
                && (message.contains_key("result") || message.contains_key("error")) =>
            {
                // A response to a request this server never sends.
                return None;
            }
            _ => {
                return Some(error_response(
                    id.unwrap_or(Value::Null),
                    INVALID_REQUEST,
                    "a request needs a method",
                    None,
                ))
            }
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        if !(params.is_null() || params.is_object()) {
            return id
                .map(|id| error_response(id, INVALID_PARAMS, "params must be an object", None));
        }
        // Notifications (`notifications/initialized`, `notifications/cancelled`,
        // anything else) need no answer and change nothing here.
        let id = id?;
        Some(self.request(destination_id, session, id, &method, params))
    }

    fn request(
        &self,
        destination_id: &str,
        session: &mut Session,
        id: Value,
        method: &str,
        params: Value,
    ) -> Value {
        match method {
            "initialize" => {
                let Some(requested) = params.get("protocolVersion").and_then(Value::as_str) else {
                    return error_response(id, INVALID_PARAMS, "protocolVersion is required", None);
                };
                let version = if SUPPORTED_VERSIONS.contains(&requested) {
                    requested
                } else {
                    PROTOCOL_VERSION
                };
                session.initialized = true;
                result_response(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": { "listChanged": false } },
                        "serverInfo": {
                            "name": SERVER_NAME,
                            "title": "Latch attention",
                            "version": env!("CARGO_PKG_VERSION"),
                        },
                        "instructions": INSTRUCTIONS,
                    }),
                )
            }
            "ping" => result_response(id, json!({})),
            "tools/list" | "tools/call" if !session.initialized => error_response(
                id,
                INVALID_REQUEST,
                "the session is not initialized; send initialize first",
                None,
            ),
            "tools/list" => match self.access(destination_id) {
                Ok(destination) => result_response(
                    id,
                    json!({ "tools": tools::definitions(&destination.grants) }),
                ),
                Err(failure) => access_error(id, &failure),
            },
            "tools/call" => self.call_tool(destination_id, id, params),
            _ => error_response(
                id,
                METHOD_NOT_FOUND,
                &format!("method not found: {method}"),
                None,
            ),
        }
    }

    fn call_tool(&self, destination_id: &str, id: Value, params: Value) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return error_response(id, INVALID_PARAMS, "name is required", None);
        };
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(arguments)) => arguments.clone(),
            Some(_) => {
                return error_response(id, INVALID_PARAMS, "arguments must be an object", None)
            }
        };
        let Some(tool) = tools::Tool::named(name) else {
            return error_response(id, INVALID_PARAMS, &format!("unknown tool: {name}"), None);
        };
        let destination = match self.access(destination_id) {
            Ok(destination) => destination,
            Err(failure) => return access_error(id, &failure),
        };
        if let Err(grant) = tool.permitted(&destination.grants) {
            return error_response(
                id,
                ACCESS_DENIED,
                &format!("{name} needs the {grant} grant on destination {destination_id}"),
                Some(json!({ "code": "grant_required", "grant": grant })),
            );
        }
        if let Err(failure) = self.admit_call(destination_id) {
            return access_error(id, &failure);
        }
        match tool.run(&self.backend, &destination, &arguments) {
            Ok(structured) => {
                let text = serde_json::to_string(&structured).expect("tool results serialize");
                result_response(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": text }],
                        "structuredContent": structured,
                        "isError": false,
                    }),
                )
            }
            // The watchdog being off, or no owner answering, is about access,
            // not about the arguments: a protocol error, like the others.
            Err(failure)
                if matches!(failure.code.as_str(), "watchdog_off" | "owner_unavailable") =>
            {
                access_error(id, &failure)
            }
            Err(failure) => result_response(
                id,
                json!({
                    "content": [{
                        "type": "text",
                        "text": format!("{}: {}", failure.code, failure.message),
                    }],
                    "isError": true,
                }),
            ),
        }
    }
}

#[cfg(test)]
mod tests;
