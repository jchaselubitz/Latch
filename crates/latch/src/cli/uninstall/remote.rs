use std::path::Path;
use std::time::Duration;

#[cfg(target_os = "macos")]
use anyhow::Context;
use anyhow::{bail, Result};
use reqwest::{Client, Method, Url};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{files, inventory::Inventory, Report};

const ENROLLMENT: &str = "co.cooperativ.latch.control-plane";
const IDENTITY: &str = "co.cooperativ.latch.remote-access";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Host {
    pub control_plane_origin: String,
    pub device_id: String,
}

impl Host {
    pub fn recovery(&self) -> String {
        format!(
            "Ask the deployment operator to run node recover-host.mjs {} {} with OPERATOR_SECRET on protected stdin. Requires the deployed host recovery route and a trusted standalone client. See docs/UNINSTALL_CONTRACT.md.",
            self.control_plane_origin, self.device_id
        )
    }
}

#[derive(Deserialize)]
struct Identity {
    device_id: String,
    public_key: String,
    #[serde(default)]
    legacy_key: String,
}

#[derive(Deserialize)]
struct StoredHost {
    address: String,
    #[serde(rename = "deviceID", alias = "deviceId")]
    device_id: String,
    #[serde(rename = "deviceToken", default)]
    device_token: String,
    #[serde(rename = "publicKey")]
    public_key: Option<String>,
}

pub(super) struct Credentials {
    host: Option<(Host, Zeroizing<String>)>,
    pub issue: Option<&'static str>,
    pub protect_identity: bool,
    keychain: Vec<(&'static str, String, &'static str)>,
}

impl Credentials {
    pub fn host(&self) -> Option<&Host> {
        self.host.as_ref().map(|(host, _)| host)
    }

    pub fn load(
        root: &Path,
        inventory: &Inventory,
        default_home: bool,
        prior_host: Option<&Host>,
        report: &mut Report,
    ) -> Self {
        let mut credentials = Self {
            host: None,
            issue: None,
            protect_identity: false,
            keychain: Vec::new(),
        };
        let identity_path = root.join("remote-access/identity.json");
        let identity = inventory.file(&identity_path).map(|meta| {
            let bytes = Zeroizing::new(files::read(&identity_path, meta, 8192)?);
            let identity: Identity = serde_json::from_slice(&bytes)?;
            if identity.device_id.len() != 32
                || !identity.device_id.bytes().all(|c| c.is_ascii_hexdigit())
            {
                bail!("invalid local identity account");
            }
            Ok::<_, anyhow::Error>(identity)
        });
        let identity = match identity {
            Some(Ok(mut identity)) => {
                use zeroize::Zeroize;
                identity.legacy_key.zeroize();
                if cfg!(target_os = "macos") && super::using_login_home() {
                    credentials.keychain.push((
                        IDENTITY,
                        identity.device_id.clone(),
                        "keychain.identity",
                    ));
                }
                Some(identity)
            }
            Some(Err(_)) => {
                credentials.protect_identity = true;
                report.local(
                    "keychain.identity",
                    "failed",
                    "The local identity is malformed. Preserve it for credential recovery.",
                );
                None
            }
            None => None,
        };
        let local_host = root.join("remote-access/host-credentials.json");
        let file_host = inventory
            .file(&local_host)
            .map(|meta| files::read(&local_host, meta, 8192))
            .transpose();
        let in_login_home = super::using_login_home();
        if cfg!(target_os = "macos") && in_login_home && default_home {
            for service in [
                "dev.cooperativ.latch.commit-message.gemini",
                "dev.cooperativ.latch.commit-message.openrouter",
            ] {
                credentials
                    .keychain
                    .push((service, "api-key".into(), service));
            }
        }
        let enrollment = if cfg!(target_os = "macos")
            && in_login_home
            && (default_home || identity.is_some())
        {
            match read_keychain(ENROLLMENT, "host-enrollment") {
                Ok(value) => value,
                Err(_) => {
                    credentials.issue = Some("The Desktop enrollment could not be read from Keychain. Unlock the Keychain and retry.");
                    report.local(
                        "keychain.enrollment",
                        "failed",
                        "Desktop enrollment could not be verified and was preserved.",
                    );
                    credentials.protect_identity = true;
                    None
                }
            }
        } else {
            if cfg!(target_os = "macos") {
                report.local("keychain.shared", "retained", "No account-wide Desktop or provider credential was selected by this Latch home.");
            }
            None
        };
        let file_host = match file_host {
            Ok(Some(value)) => Some(Zeroizing::new(value)),
            Ok(None) if files::metadata(&local_host).is_ok_and(|entry| entry.is_none()) => None,
            _ => {
                credentials.issue = Some("The file-based host credential could not be read.");
                None
            }
        };
        if let Some(bytes) = enrollment {
            let desktop = serde_json::from_slice::<StoredHost>(&bytes);
            match desktop {
                Ok(host)
                    if !credentials.protect_identity
                        && (identity.as_ref().is_some_and(|local| {
                            host.public_key.as_ref() == Some(&local.public_key)
                        }) || prior_host.is_some_and(|prior| {
                            prior.device_id == host.device_id
                                && origin(&host.address).as_ref()
                                    == Some(&prior.control_plane_origin)
                        })) =>
                {
                    if file_host.is_some() {
                        credentials.issue = Some("Both Desktop and file-based enrollment credentials exist. The Desktop enrollment was preserved for a scoped retry.");
                        report.local("keychain.enrollment", "failed", "Multiple enrollment sources were found. Desktop enrollment was retained.");
                    } else {
                        credentials.keychain.push((
                            ENROLLMENT,
                            "host-enrollment".into(),
                            "keychain.enrollment",
                        ));
                        credentials.set_host(host);
                    }
                }
                _ => {
                    if default_home {
                        credentials.issue =
                            Some("Desktop enrollment could not be matched to this Latch home.");
                        report.local(
                            "keychain.enrollment",
                            "failed",
                            "Desktop enrollment identity could not be verified and was preserved.",
                        );
                        credentials.protect_identity = true;
                    } else {
                        report.local(
                            "keychain.enrollment",
                            "retained",
                            "Desktop enrollment does not match the selected custom home.",
                        );
                    }
                }
            }
        }
        if let Some(bytes) = file_host {
            match serde_json::from_slice::<StoredHost>(&bytes) {
                Ok(host) if identity.as_ref().is_none_or(|local| host.public_key.as_ref().is_none_or(|key| key == &local.public_key)) => {
                    credentials.set_host(host);
                }
                _ => credentials.issue = Some("The file-based host credential is malformed or belongs to a different identity."),
            }
        }
        let devices = root.join("remote-access/devices.json");
        let known_remote_pair = inventory.file(&devices).is_some_and(|meta| {
            #[derive(Deserialize)]
            struct LocalPairings {
                devices: Vec<LocalDevice>,
            }
            #[derive(Deserialize)]
            struct LocalDevice {
                control_plane_device_id: Option<String>,
            }
            files::read(&devices, meta, 1024 * 1024)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<LocalPairings>(&bytes).ok())
                .is_some_and(|list| {
                    list.devices
                        .iter()
                        .any(|entry| entry.control_plane_device_id.is_some())
                })
        });
        if credentials.host.is_none()
            && prior_host.is_none()
            && (known_remote_pair
                || files::metadata(&root.join("remote-access/attention-forwarder.credential"))
                    .is_ok_and(|entry| entry.is_some()))
        {
            credentials.issue.get_or_insert("Remote-access state exists without a host credential. Ask the deployment operator for the host device ID and origin from enrollment records.");
        }
        credentials
    }

    fn set_host(&mut self, stored: StoredHost) {
        let mut token = Zeroizing::new(stored.device_token);
        let Some(origin) = origin(&stored.address) else {
            self.issue = Some("The stored control-plane address is not a trusted origin.");
            return;
        };
        if !device_id(&stored.device_id) {
            self.issue = Some("The stored host device ID is malformed.");
            return;
        }
        if token.trim().is_empty() || token.len() > 4096 {
            self.issue = Some("The host credential is missing or malformed.");
            token = Zeroizing::new(String::new());
        }
        self.host = Some((
            Host {
                control_plane_origin: origin,
                device_id: stored.device_id,
            },
            token,
        ));
    }

    pub fn remove_keychain(&mut self, report: &mut Report) {
        for (service, account, step) in &self.keychain {
            match delete_keychain(service, account) {
                Ok(true) => report.local(step, "removed", "Removed the exact Keychain item."),
                Ok(false) => {
                    report.local(step, "not_applicable", "The exact Keychain item is absent.")
                }
                Err(_) => {
                    self.protect_identity |= *service == IDENTITY || *service == ENROLLMENT;
                    report.local(
                        step,
                        "failed",
                        "Could not delete the exact item. Unlock the Keychain and retry.",
                    );
                }
            }
        }
    }

    pub fn revoke(&self, report: &mut Report) {
        if let Some(issue) = self.issue {
            report.remote(
                "host.credentials",
                "failed",
                issue,
                report.host.as_ref().map(Host::recovery),
            );
        }
        let Some((host, token)) = &self.host else {
            return;
        };
        if token.is_empty() {
            return;
        }
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        match result {
            Ok(runtime) => runtime.block_on(revoke(host, token, report)),
            Err(_) => report.remote(
                "host.revoke",
                "failed",
                "Could not start the revocation client.",
                Some(host.recovery()),
            ),
        }
    }
}

pub(super) fn preview_host(root: &Path, inventory: &Inventory) -> Option<Host> {
    #[derive(Deserialize)]
    struct IdentityOnly {
        address: String,
        #[serde(rename = "deviceID", alias = "deviceId")]
        device_id: String,
    }
    let path = root.join("remote-access/host-credentials.json");
    let bytes = Zeroizing::new(files::read(&path, inventory.file(&path)?, 8192).ok()?);
    let parsed: IdentityOnly = serde_json::from_slice(&bytes).ok()?;
    device_id(&parsed.device_id).then_some(Host {
        control_plane_origin: origin(&parsed.address)?,
        device_id: parsed.device_id,
    })
}

fn origin(address: &str) -> Option<String> {
    let url = Url::parse(address.trim()).ok()?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

fn device_id(id: &str) -> bool {
    id.strip_prefix("dev_").is_some_and(|rest| {
        !rest.is_empty()
            && rest.len() <= 100
            && rest
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    device_id: String,
    role: String,
    revoked: bool,
    #[serde(rename = "self", default)]
    caller: bool,
}

#[derive(Deserialize)]
struct Devices {
    devices: Vec<Device>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pairing {
    host_device_id: String,
    client_device_id: String,
    revoked_at: Option<String>,
}

#[derive(Deserialize)]
struct Pairings {
    pairings: Vec<Pairing>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokedPairing {
    host_device_id: String,
    client_device_id: String,
    revoked: bool,
}

async fn request<T: serde::de::DeserializeOwned>(
    client: &Client,
    method: Method,
    host: &Host,
    path: &str,
    token: &str,
) -> Result<T> {
    let mut response = client
        .request(method, format!("{}{path}", host.control_plane_origin))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Control plane unreachable or request timed out"))?;
    if !response.status().is_success() {
        bail!("Control plane returned HTTP {}", response.status().as_u16());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("Incomplete control-plane response"))?
    {
        if body.len() + chunk.len() > 1024 * 1024 {
            bail!("Control-plane response too large");
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| anyhow::anyhow!("Unexpected control-plane response"))
}

async fn revoke(host: &Host, token: &str, report: &mut Report) {
    let recovery = host.recovery();
    let result = async {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build().map_err(|_| anyhow::anyhow!("Could not configure the control-plane client"))?;
        let devices: Devices = request(&client, Method::GET, host, "/v1/devices", token).await?;
        if !devices.devices.iter().any(|entry| entry.caller && entry.device_id == host.device_id
            && entry.role == "host" && !entry.revoked)
        {
            bail!("Control-plane credential did not authenticate the selected host");
        }
        let mut pairing_steps = Vec::new();
        let pairings = request::<Pairings>(&client, Method::GET, host, "/v1/pairings", token).await;
        match pairings {
            Ok(pairings) => {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
                for pairing in pairings.pairings {
                    if pairing.host_device_id != host.device_id || pairing.revoked_at.is_some()
                        || !device_id(&pairing.client_device_id) || pairing.client_device_id == host.device_id
                    {
                        continue;
                    }
                    let peer = pairing.client_device_id;
                    let result = tokio::time::timeout_at(deadline, request::<RevokedPairing>(
                        &client, Method::DELETE, host, &format!("/v1/pairings/{peer}"), token,
                    )).await;
                    let confirmed = matches!(result, Ok(Ok(reply)) if reply.revoked
                        && reply.host_device_id == host.device_id && reply.client_device_id == peer);
                    pairing_steps.push((format!("pairing.{peer}"), confirmed));
                }
            }
            Err(_) => pairing_steps.push(("pairings.inventory".into(), false)),
        }
        let revoked = request::<Device>(&client, Method::POST, host,
            &format!("/v1/devices/{}/revoke", host.device_id), token).await
            .and_then(|device| {
                if device.revoked && device.device_id == host.device_id && device.role == "host" {
                    Ok(())
                } else {
                    bail!("Host revocation response did not confirm the selected host");
                }
            });
        for (id, confirmed) in pairing_steps {
            if confirmed {
                report.remote(&id, "removed", "Host pairing revocation confirmed. Remove the saved host entry on the phone if it remains.", None);
            } else if revoked.is_ok() {
                report.remote(&id, "removed", "Direct pairing result was unconfirmed; confirmed host revocation covers its pairings.", None);
            } else {
                report.remote(&id, "failed", "Host pairing revocation is unconfirmed.", Some(recovery.clone()));
            }
        }
        revoked
    }.await;
    match result {
        Ok(()) => report.remote("host.revoke", "removed", "Host revocation confirmed. Relay invalidation is asynchronous. Remove the saved host entry on the phone if it remains.", None),
        Err(error) => report.remote("host.revoke", "failed", &error.to_string(), Some(recovery)),
    }
}

#[cfg(target_os = "macos")]
fn read_keychain(service: &str, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
    match security_framework::passwords::get_generic_password(service, account) {
        Ok(value) => Ok(Some(Zeroizing::new(value))),
        Err(error) if error.code() == -25300 => Ok(None), // errSecItemNotFound
        Err(error) => Err(error).context("cannot read Keychain item"),
    }
}

#[cfg(not(target_os = "macos"))]
fn read_keychain(_: &str, _: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
    Ok(None)
}

#[cfg(target_os = "macos")]
fn delete_keychain(service: &str, account: &str) -> Result<bool> {
    match security_framework::passwords::delete_generic_password(service, account) {
        Ok(()) => Ok(true),
        Err(error) if error.code() == -25300 => Ok(false),
        Err(error) => Err(error).context("cannot delete Keychain item"),
    }
}

#[cfg(not(target_os = "macos"))]
fn delete_keychain(_: &str, _: &str) -> Result<bool> {
    Ok(false)
}
