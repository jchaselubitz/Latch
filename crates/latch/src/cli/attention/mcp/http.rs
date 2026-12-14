//! The MCP Streamable HTTP endpoint, served by the gateway owner.
//!
//! - Loopback only: it binds `127.0.0.1` and nothing else. There is no
//!   setting for the address, only for the port (`attention.mcp_http_port`
//!   in `~/.latch/config.toml`); without that setting no listener opens.
//! - No request without a token: every POST needs `Authorization: Bearer
//!   <token>` of an MCP destination that is not revoked. A wrong, missing or
//!   revoked token is `401` before the body is looked at.
//! - A browser page cannot drive it: a present `Origin` that is not a
//!   loopback origin is `403` (DNS-rebinding defence the transport requires).
//! - One JSON-RPC message per POST (no batches), at most
//!   [`super::MAX_MESSAGE_BYTES`]; answers are `application/json`, never an
//!   SSE stream. `GET` and `DELETE` are `405`: the server sends nothing
//!   unprompted and issues no `MCP-Session-Id`.
//!
//! The owner writes the URL it serves to `~/.latch/watchdog/mcp-http.json`
//! (`0600`) so a person or a tunnel client can find it.

use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use super::{
    error_response, Server, ServiceBackend, Session, ACCESS_DENIED, INVALID_REQUEST,
    MAX_MESSAGE_BYTES, PARSE_ERROR, SUPPORTED_VERSIONS,
};
use crate::cli::attention::service::Service;
use crate::session::paths::{LatchHome, FILE_MODE};

/// Config key in `~/.latch/config.toml`: the loopback port to serve MCP on.
pub const PORT_KEY: &str = "attention.mcp_http_port";
/// The path the endpoint answers on.
pub const PATH: &str = "/mcp";
/// The `schema` of `~/.latch/watchdog/mcp-http.json`.
pub const ENDPOINT_SCHEMA: &str = "latch.mcp.endpoint/1";
/// Requests answered at once; more are `503`.
const CONCURRENT_REQUESTS: usize = 8;

/// `~/.latch/watchdog/mcp-http.json`.
pub fn endpoint_file(home: &LatchHome) -> PathBuf {
    crate::watchdog::owner::watchdog_dir(home).join("mcp-http.json")
}

/// The configured port, if any. A value that is not a port is an error, so
/// a typo never silently opens nothing (or something else).
pub fn configured_port(home: &LatchHome) -> Result<Option<u16>, String> {
    match crate::cli::manage::config_value(home, PORT_KEY) {
        Ok(Some(value)) => value
            .trim()
            .parse::<u16>()
            .map(Some)
            .map_err(|_| format!("{PORT_KEY} = {value:?} is not a port (0 to 65535)")),
        Ok(None) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

struct Endpoint {
    server: Server<ServiceBackend>,
    service: Service,
    slots: Semaphore,
}

/// The running endpoint. Dropping it stops it and removes the URL file.
pub struct Listener {
    address: SocketAddr,
    file: Option<PathBuf>,
    task: JoinHandle<()>,
}

impl Listener {
    /// Where it listens (always `127.0.0.1`).
    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
        if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Starts the endpoint if `attention.mcp_http_port` is set. Must run inside
/// a tokio runtime.
pub fn start_configured(home: &LatchHome, service: Service) -> Result<Option<Listener>, String> {
    let Some(port) = configured_port(home)? else {
        return Ok(None);
    };
    let mut listener = serve(service, port)
        .map_err(|error| format!("cannot listen on 127.0.0.1:{port}: {error}"))?;
    let file = endpoint_file(home);
    let document = json!({
        "schema": ENDPOINT_SCHEMA,
        "url": format!("http://{}{PATH}", listener.address),
        "protocolVersion": super::PROTOCOL_VERSION,
    });
    crate::watchdog::owner::ensure_dir(home).map_err(|error| error.to_string())?;
    write_private(&file, &document).map_err(|error| error.to_string())?;
    listener.file = Some(file);
    Ok(Some(listener))
}

fn write_private(path: &std::path::Path, document: &Value) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .open(path)?;
    file.write_all(&serde_json::to_vec(document).expect("document serializes"))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(FILE_MODE))
}

/// Serves MCP for `service` on `127.0.0.1:port` (`0` picks a free port).
/// Must run inside a tokio runtime.
pub fn serve(service: Service, port: u16) -> std::io::Result<Listener> {
    let listener = std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let state = Arc::new(Endpoint {
        server: Server::new(ServiceBackend::new(service.clone())),
        service,
        slots: Semaphore::new(CONCURRENT_REQUESTS),
    });
    let app = Router::new()
        .route(PATH, any(endpoint))
        .layer(DefaultBodyLimit::max(MAX_MESSAGE_BYTES))
        .with_state(state);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(Listener {
        address,
        file: None,
        task,
    })
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        serde_json::to_vec(body).expect("responses serialize"),
    )
        .into_response()
}

fn refusal(status: StatusCode, code: i64, message: &str) -> Response {
    json_response(status, &error_response(Value::Null, code, message, None))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let token = value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))?
        .trim();
    (!token.is_empty()).then_some(token)
}

/// A browser `Origin` is accepted only when absent, `null`, or itself a
/// loopback http(s) origin (the same rule as the `/v2` gateway).
fn origin_allowed(origin: Option<&HeaderValue>) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    if origin.eq_ignore_ascii_case("null") {
        return true;
    }
    let Ok(uri) = origin.parse::<axum::http::Uri>() else {
        return false;
    };
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return false;
    }
    let host = uri.host().unwrap_or("");
    host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "[::1]"
        || host == "::1"
}

fn accepts_json(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|part| part.split(';').next().unwrap_or("").trim())
        .any(|kind| matches!(kind, "application/json" | "application/*" | "*/*"))
}

async fn endpoint(
    State(state): State<Arc<Endpoint>>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !origin_allowed(headers.get(header::ORIGIN)) {
        return refusal(StatusCode::FORBIDDEN, INVALID_REQUEST, "origin not allowed");
    }
    // Authentication comes before anything that depends on the request.
    let destination = match bearer(&headers) {
        Some(token) => {
            let service = state.service.clone();
            let token = token.to_owned();
            tokio::task::spawn_blocking(move || service.authenticate_mcp(&token))
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    let Some(destination) = destination else {
        let mut response = refusal(
            StatusCode::UNAUTHORIZED,
            ACCESS_DENIED,
            "a bearer token of an MCP destination is required",
        );
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"latch-mcp\""),
        );
        return response;
    };
    if method != Method::POST {
        let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("POST"));
        return response;
    }
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !content_type
        .split(';')
        .next()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
    {
        return refusal(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            INVALID_REQUEST,
            "Content-Type must be application/json",
        );
    }
    if headers.contains_key(header::ACCEPT) && !accepts_json(&headers) {
        return refusal(
            StatusCode::NOT_ACCEPTABLE,
            INVALID_REQUEST,
            "this server answers with application/json",
        );
    }
    if let Some(version) = headers.get("mcp-protocol-version") {
        let known = version
            .to_str()
            .is_ok_and(|version| SUPPORTED_VERSIONS.contains(&version.trim()));
        if !known {
            return refusal(
                StatusCode::BAD_REQUEST,
                INVALID_REQUEST,
                &format!(
                    "unsupported MCP-Protocol-Version; supported: {}",
                    SUPPORTED_VERSIONS.join(", ")
                ),
            );
        }
    }
    let message: Value = match serde_json::from_slice(&body) {
        Ok(message) => message,
        Err(_) => return refusal(StatusCode::BAD_REQUEST, PARSE_ERROR, "parse error"),
    };
    if !message.is_object() {
        return refusal(
            StatusCode::BAD_REQUEST,
            INVALID_REQUEST,
            "a POST carries one JSON-RPC object; batches are not supported",
        );
    }
    let Ok(_slot) = state.slots.try_acquire() else {
        return refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            INVALID_REQUEST,
            "too many requests at once",
        );
    };
    let worker = state.clone();
    let answer = tokio::task::spawn_blocking(move || {
        let mut session = Session::stateless();
        worker.server.handle(&destination, &mut session, message)
    })
    .await;
    match answer {
        Ok(Some(reply)) => json_response(StatusCode::OK, &reply),
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
