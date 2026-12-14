//! Where the headless forwarder gets the credential it sends to the control
//! plane with.
//!
//! See `docs/DECISION_HEADLESS_ATTENTION_FORWARDER.md` (option B, decided by
//! the owner on 2026-12-14). The forwarder only ever asks a
//! [`CredentialSource`]; it never reads Desktop's Keychain item, never
//! prompts, never holds the full host device token, and never writes a
//! credential anywhere.
//!
//! - The headless owner, on macOS and Linux: [`ForwardingCredentialFile`]
//!   reads `remote-access/attention-forwarder.credential`, the alert-only
//!   forwarding credential that Desktop (or, on Linux, the host service's
//!   `setup`) mints with its host device token and writes there. The control
//!   plane accepts it on `POST /v1/attention` only.
//! - The Linux host service, which is itself the host and holds the full
//!   token, may drive a forwarder in-process with [`HostCredentialsFile`]
//!   (`docs/PLAN_LINUX_REMOTE_HOST.md`, decision D3). The headless owner
//!   never uses it.

use std::fmt;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use zeroize::Zeroizing;

use crate::session::paths::LatchHome;

/// A credential the forwarder may send to the control plane, and where.
/// Its `Debug` form never shows the token.
#[derive(Clone)]
pub struct ForwardingCredential {
    /// Control-plane base URL: `https://…`, or `http://` to a loopback
    /// address only (a local control plane in development and tests).
    pub base_url: reqwest::Url,
    /// Bearer token. Kept out of logs, status output and `Debug`.
    pub token: Zeroizing<String>,
}

impl fmt::Debug for ForwardingCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ForwardingCredential")
            .field("base_url", &"<redacted>")
            .field("token", &"<redacted>")
            .finish()
    }
}

impl ForwardingCredential {
    /// Validates the address: `https`, or `http` to a loopback host.
    pub fn new(address: &str, token: Zeroizing<String>) -> Result<Self, CredentialProblem> {
        let mut base_url =
            reqwest::Url::parse(address.trim()).map_err(|_| CredentialProblem::Malformed)?;
        if !base_url.path().ends_with('/') {
            let path = format!("{}/", base_url.path());
            base_url.set_path(&path);
        }
        if base_url.query().is_some()
            || base_url.fragment().is_some()
            || !base_url.username().is_empty()
        {
            return Err(CredentialProblem::Malformed);
        }
        let loopback = matches!(
            base_url.host_str(),
            Some("127.0.0.1") | Some("localhost") | Some("[::1]") | Some("::1")
        );
        let secure = base_url.scheme() == "https" || (base_url.scheme() == "http" && loopback);
        if !secure || token.trim().is_empty() || token.len() > 4096 {
            return Err(CredentialProblem::Malformed);
        }
        Ok(Self { base_url, token })
    }

    /// Whether `other` is the same credential (address and token). The
    /// forwarder uses it to recognise a credential the control plane already
    /// refused, without keeping anything but the refused value in memory.
    pub fn same_as(&self, other: &Self) -> bool {
        self.base_url == other.base_url && self.token.as_str() == other.token.as_str()
    }
}

/// Why no credential could be used. Every variant is content-free and is
/// shown to the owner as a coverage reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialProblem {
    /// No credential file: this host has not enrolled a forwarder (Desktop
    /// never minted one, or deleted it when Remote Access was turned off).
    NotEnrolled,
    /// The stored credential exists but cannot be trusted (wrong owner,
    /// mode or directory mode, not a regular file) or parsed.
    Malformed,
}

/// Something that can produce the forwarding credential. Called before every
/// forwarder pass, so a credential that appears, changes or is removed is
/// picked up without a restart. Must never block on a prompt.
pub trait CredentialSource: Send + Sync {
    /// The credential, or why there is none.
    fn load(&self) -> Result<ForwardingCredential, CredentialProblem>;
}

/// The headless owner's backend, on every platform: the alert-only
/// forwarding credential file.
pub fn platform_source(home: &LatchHome) -> Box<dyn CredentialSource> {
    Box::new(ForwardingCredentialFile::new(home))
}

/// Name of the forwarding credential file inside `remote-access/`.
pub const FORWARDING_CREDENTIAL_FILE: &str = "attention-forwarder.credential";

/// Largest credential file the reader accepts.
const MAX_CREDENTIAL_FILE: u64 = 8 * 1024;

/// The alert-only forwarding credential file:
/// `~/.latch/remote-access/attention-forwarder.credential`, JSON
/// `{"version":1,"address":"https://…","token":"afc_….…"}`. Desktop writes it
/// atomically with mode `0600` in the `0700` directory; this reader only
/// reads it. Refused unless it is a regular file (not a symlink) owned by the
/// expected user with mode exactly `0600`, in a directory owned by that user
/// with mode exactly `0700`, and its token has the forwarding
/// credential's shape (`afc_<32 hex>.<64 hex>`): a host device token placed
/// there is refused, so the headless owner can never send with one.
#[derive(Clone, Debug)]
pub struct ForwardingCredentialFile {
    path: PathBuf,
    owner: u32,
}

#[derive(Deserialize)]
struct StoredForwardingCredential {
    version: u32,
    address: String,
    token: String,
}

impl ForwardingCredentialFile {
    /// The file in `home`, expected to be owned by the effective user.
    pub fn new(home: &LatchHome) -> Self {
        // SAFETY: geteuid has no preconditions.
        let owner = unsafe { libc::geteuid() };
        Self {
            path: home.remote_access_dir().join(FORWARDING_CREDENTIAL_FILE),
            owner,
        }
    }

    /// Expects the file and its directory to be owned by `uid` instead of
    /// the effective user (tests: proves a file owned by someone else is
    /// refused, whatever user runs the test).
    pub fn with_expected_owner(mut self, uid: u32) -> Self {
        self.owner = uid;
        self
    }

    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Whether `token` has the forwarding credential's shape.
fn forwarding_token(token: &str) -> bool {
    let Some(rest) = token.strip_prefix("afc_") else {
        return false;
    };
    let Some((id, secret)) = rest.split_once('.') else {
        return false;
    };
    let hex = |value: &str, len: usize| {
        value.len() == len
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    hex(id, 32) && hex(secret, 64)
}

impl CredentialSource for ForwardingCredentialFile {
    fn load(&self) -> Result<ForwardingCredential, CredentialProblem> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(CredentialProblem::NotEnrolled)
            }
            Err(_) => return Err(CredentialProblem::Malformed),
        };
        if !private_file(&self.path, &metadata, self.owner)
            || !exact_modes(&self.path, &metadata)
            || metadata.len() > MAX_CREDENTIAL_FILE
        {
            return Err(CredentialProblem::Malformed);
        }
        let bytes = Zeroizing::new(fs::read(&self.path).map_err(|_| CredentialProblem::Malformed)?);
        let stored: StoredForwardingCredential =
            serde_json::from_slice(&bytes).map_err(|_| CredentialProblem::Malformed)?;
        let token = Zeroizing::new(stored.token);
        if stored.version != 1 || !forwarding_token(&token) {
            return Err(CredentialProblem::Malformed);
        }
        ForwardingCredential::new(&stored.address, token)
    }
}

/// The Linux host service's credential file (`PLAN_LINUX_REMOTE_HOST.md`,
/// D3): `remote-access/host-credentials.json`, the shape of Desktop's
/// `HostEnrollment`. Read only; refused unless it is a regular file owned by
/// this user with mode `0600` in a directory with mode `0700`. It holds the
/// full host device token, so only the host service itself may use it for
/// an in-process forwarder; the headless owner uses
/// [`ForwardingCredentialFile`].
#[derive(Clone, Debug)]
pub struct HostCredentialsFile {
    path: PathBuf,
}

/// Name of the Linux host credential file inside `remote-access/`.
pub const HOST_CREDENTIALS_FILE: &str = "host-credentials.json";

impl HostCredentialsFile {
    /// The file in `home`.
    pub fn new(home: &LatchHome) -> Self {
        Self {
            path: home.remote_access_dir().join(HOST_CREDENTIALS_FILE),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredHostCredentials {
    address: String,
    device_token: String,
}

impl CredentialSource for HostCredentialsFile {
    fn load(&self) -> Result<ForwardingCredential, CredentialProblem> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(CredentialProblem::NotEnrolled)
            }
            Err(_) => return Err(CredentialProblem::Malformed),
        };
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        if !private_file(&self.path, &metadata, uid) {
            return Err(CredentialProblem::Malformed);
        }
        let bytes = Zeroizing::new(fs::read(&self.path).map_err(|_| CredentialProblem::Malformed)?);
        let stored: StoredHostCredentials =
            serde_json::from_slice(&bytes).map_err(|_| CredentialProblem::Malformed)?;
        ForwardingCredential::new(&stored.address, Zeroizing::new(stored.device_token))
    }
}

/// The forwarding credential's modes exactly: the file `0600`, its
/// directory `0700` (no set-id or sticky bits either).
fn exact_modes(path: &Path, metadata: &fs::Metadata) -> bool {
    let directory = path
        .parent()
        .and_then(|parent| fs::metadata(parent).ok())
        .is_some_and(|parent| parent.permissions().mode() & 0o7777 == 0o700);
    metadata.permissions().mode() & 0o7777 == 0o600 && directory
}

/// A regular file owned by `uid` with no group or other bits, in a
/// directory owned by `uid` with none either.
fn private_file(path: &Path, metadata: &fs::Metadata, uid: u32) -> bool {
    let parent_private = path
        .parent()
        .and_then(|parent| fs::metadata(parent).ok())
        .is_some_and(|parent| {
            parent.is_dir() && parent.uid() == uid && parent.permissions().mode() & 0o077 == 0
        });
    metadata.file_type().is_file()
        && metadata.uid() == uid
        && metadata.permissions().mode() & 0o077 == 0
        && parent_private
}
