//! Bearer-token minting and request authentication.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::Context;
use axum::http::{header, HeaderMap, HeaderValue};

use crate::session::paths::FILE_MODE;

const TOKEN_BYTES: usize = 32;
const SUBPROTOCOL_PREFIX: &str = "latch.v2.";

/// Creates or replaces the serve token and returns the new value.
pub fn mint_token(path: &Path) -> anyhow::Result<String> {
    if let Some(parent) = path.parent() {
        if parent != Path::new("") {
            crate::fsio::ensure_private_dir(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
    }
    let token = crate::util::random_hex(TOKEN_BYTES).context("cannot read /dev/urandom")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .open(path)
        .with_context(|| format!("cannot write {}", path.display()))?;
    file.write_all(token.as_bytes())?;
    file.write_all(b"\n")?;
    fs::set_permissions(path, fs::Permissions::from_mode(FILE_MODE))?;
    Ok(token)
}

/// Reads the current token, ignoring surrounding whitespace.
pub fn load_token(path: &Path) -> anyhow::Result<String> {
    let token =
        fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    Ok(token.trim().to_owned())
}

/// Token presented on an HTTP or WebSocket handshake: the Authorization
/// bearer token, else the `latch.v2.<token>` subprotocol.
///
/// An Authorization header that carries no bearer token presents nothing;
/// the subprotocol is read only when that header is absent.
pub fn presented_token(headers: &HeaderMap) -> Option<String> {
    if headers.contains_key(header::AUTHORIZATION) {
        return bearer_token(headers).map(str::to_owned);
    }
    subprotocol_token(headers)
}

/// The non-empty token of an `Authorization: Bearer <token>` header.
pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let token = value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))?
        .trim();
    (!token.is_empty()).then_some(token)
}

/// The protocol-major-2 `latch.v2.<token>` subprotocol, when offered.
pub fn selected_subprotocol(headers: &HeaderMap) -> Option<String> {
    parse_protocols(headers.get(header::SEC_WEBSOCKET_PROTOCOL)?)
        .into_iter()
        .find(|protocol| protocol.starts_with(SUBPROTOCOL_PREFIX))
}

/// Constant-time compare of two token strings.
pub fn token_matches(expected: &str, presented: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    crate::util::constant_time_eq(expected.as_bytes(), presented.as_bytes())
}

/// The gateway only binds loopback, so a browser Origin is accepted only when
/// it is absent, `null`, or itself a loopback http(s) origin. Any other origin
/// is a cross-site page trying to drive the local gateway and is refused.
pub fn origin_allowed(origin: Option<&HeaderValue>) -> bool {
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
    let Some(scheme) = uri.scheme_str() else {
        return false;
    };
    if scheme != "http" && scheme != "https" {
        return false;
    }
    let host = uri.host().unwrap_or("");
    host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "::1"
        || host.eq_ignore_ascii_case("[::1]")
}

fn subprotocol_token(headers: &HeaderMap) -> Option<String> {
    selected_subprotocol(headers)
        .and_then(|protocol| protocol.strip_prefix(SUBPROTOCOL_PREFIX).map(str::to_owned))
        .filter(|token| !token.is_empty())
}

fn parse_protocols(value: &HeaderValue) -> Vec<String> {
    value
        .to_str()
        .unwrap_or("")
        .split(',')
        .map(|part| part.trim().to_owned())
        .filter(|part| !part.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        bearer_token, origin_allowed, presented_token, selected_subprotocol, token_matches,
    };
    use axum::http::{header, HeaderMap, HeaderValue};

    #[test]
    fn token_compare_rejects_length_mismatch_and_empty_expected() {
        assert!(!token_matches("", "abc"));
        assert!(!token_matches("abc", "ab"));
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abc", "abd"));
    }

    #[test]
    fn loopback_origin_policy() {
        assert!(origin_allowed(None));
        assert!(origin_allowed(Some(&HeaderValue::from_static("null"))));
        assert!(origin_allowed(Some(&HeaderValue::from_static(
            "http://127.0.0.1:3000"
        ))));
        assert!(origin_allowed(Some(&HeaderValue::from_static(
            "http://localhost:5173"
        ))));
        assert!(!origin_allowed(Some(&HeaderValue::from_static(
            "https://evil.example"
        ))));
        // There is no non-loopback bind any more, so a remote origin is never
        // accepted, whatever the token says.
        assert!(!origin_allowed(Some(&HeaderValue::from_static(
            "https://phone.example"
        ))));
    }

    #[test]
    fn websocket_auth_accepts_only_the_v2_subprotocol() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("chat, latch.v2.secret"),
        );
        assert_eq!(presented_token(&headers).as_deref(), Some("secret"));
        assert_eq!(
            selected_subprotocol(&headers).as_deref(),
            Some("latch.v2.secret")
        );

        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("latch.v1.secret"),
        );
        assert_eq!(presented_token(&headers), None);
        assert_eq!(selected_subprotocol(&headers), None);
    }

    #[test]
    fn bearer_token_reads_only_the_authorization_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("latch.v2.secret"),
        );
        assert_eq!(bearer_token(&headers), None);

        assert_eq!(presented_token(&headers).as_deref(), Some("secret"));

        // An Authorization header without a token presents nothing; the
        // subprotocol does not stand in for it.
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer  "));
        assert_eq!(bearer_token(&headers), None);
        assert_eq!(presented_token(&headers), None);

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("bearer  token "),
        );
        assert_eq!(bearer_token(&headers), Some("token"));
        assert_eq!(presented_token(&headers).as_deref(), Some("token"));

        // A non-bearer Authorization header presents nothing at all.
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert_eq!(bearer_token(&headers), None);
        assert_eq!(presented_token(&headers), None);
    }
}
