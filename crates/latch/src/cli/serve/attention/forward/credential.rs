//! Where the headless forwarder gets the credential it sends to the control
//! plane with.
//!
//! See `docs/DECISION_HEADLESS_ATTENTION_FORWARDER.md`. The forwarder only
//! ever asks a [`CredentialSource`]; it never reads Desktop's Keychain item,
//! never prompts, and never writes a credential anywhere.
//!
//! - Linux (and every non-macOS build): [`HostCredentialsFile`] reads the
//!   owner-only `remote-access/host-credentials.json` that
//!   `docs/PLAN_LINUX_REMOTE_HOST.md` (decision D3) defines for the Linux host
//!   service. Nothing in this crate writes that file; until the Linux host's
//!   `setup` exists, the forwarder reports the host as not enrolled.
//! - macOS: [`MacOwnerDecisionPending`]. How the headless owner obtains a
//!   credential on macOS is an open owner decision (the decision record's
//!   "Credential access" section). Until it is answered this backend reports
//!   the credential as unavailable, and the forwarder sends nothing.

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
}

/// Why no credential could be used. Every variant is content-free and is
/// shown to the owner as a coverage reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialProblem {
    /// This host has no control-plane enrollment the forwarder can use.
    NotEnrolled,
    /// A backend exists in principle but is not available in this build:
    /// the macOS owner decision is pending.
    Unavailable,
    /// The stored credential exists but cannot be trusted (wrong owner or
    /// mode) or parsed.
    Malformed,
}

/// Something that can produce the forwarding credential. Called before every
/// forwarder pass, so a credential that appears, changes or is removed is
/// picked up without a restart. Must never block on a prompt.
pub trait CredentialSource: Send + Sync {
    /// The credential, or why there is none.
    fn load(&self) -> Result<ForwardingCredential, CredentialProblem>;
}

/// The backend for this platform.
pub fn platform_source(home: &LatchHome) -> Box<dyn CredentialSource> {
    #[cfg(target_os = "macos")]
    {
        let _ = home;
        Box::new(MacOwnerDecisionPending)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Box::new(HostCredentialsFile::new(home))
    }
}

/// macOS: unimplemented until the owner chooses how the headless owner may
/// obtain a credential. It deliberately does not touch the Keychain item
/// Desktop writes (`co.cooperativ.latch.control-plane` /
/// `host-enrollment`): reading it from this differently signed binary would
/// show a Keychain prompt.
///
/// To finish it once the owner has answered (recommended option B in the
/// decision record):
/// 1. Control plane: add a forwarding credential that authorizes only
///    `POST /v1/attention` for its host, minted and revoked by the host with
///    its device token.
/// 2. Desktop: mint it after enrollment, store it in
///    `~/.latch/remote-access/attention-forwarder.credential` (`0600` in the
///    `0700` directory, written atomically), and revoke and delete it when
///    Remote Access is turned off or the enrollment is forgotten.
/// 3. Here: read that file exactly as [`HostCredentialsFile`] reads its own
///    (owner and mode checked, nothing written, nothing logged).
#[derive(Clone, Copy, Debug, Default)]
pub struct MacOwnerDecisionPending;

impl CredentialSource for MacOwnerDecisionPending {
    fn load(&self) -> Result<ForwardingCredential, CredentialProblem> {
        Err(CredentialProblem::Unavailable)
    }
}

/// The Linux host service's credential file (`PLAN_LINUX_REMOTE_HOST.md`,
/// D3): `remote-access/host-credentials.json`, the shape of Desktop's
/// `HostEnrollment`. Read only; refused unless it is a regular file owned by
/// this user with mode `0600` in a directory with mode `0700`.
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
        if !private_file(&self.path, &metadata) {
            return Err(CredentialProblem::Malformed);
        }
        let bytes = Zeroizing::new(fs::read(&self.path).map_err(|_| CredentialProblem::Malformed)?);
        let stored: StoredHostCredentials =
            serde_json::from_slice(&bytes).map_err(|_| CredentialProblem::Malformed)?;
        ForwardingCredential::new(&stored.address, Zeroizing::new(stored.device_token))
    }
}

fn private_file(path: &Path, metadata: &fs::Metadata) -> bool {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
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
