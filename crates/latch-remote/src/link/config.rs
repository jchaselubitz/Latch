//! The versioned host admission the helper reads from its stdin pipe.

use std::net::SocketAddr;

use anyhow::{anyhow, bail, Context};
use latch::cli::remote_access::validate_enrollment_id;
use latch_transport::link::LinkPurpose;
use serde::Deserialize;

/// Versioned host admission read from an inherited stdin pipe. The bearer is
/// never accepted in argv, an environment variable, or a file.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteLinkHostConfig {
    pub(super) version: u8,
    pub(super) purpose: LinkPurpose,
    pub(super) relay_url: String,
    pub(super) admission: String,
    #[serde(default)]
    pub(super) peer_public_key: Option<String>,
    #[serde(default)]
    pub(super) grant_revision: u64,
    #[serde(default)]
    pub(super) enrollment_id: Option<String>,
    #[serde(default)]
    pub(super) enrollment_secret: Option<String>,
    #[serde(default = "default_lan_bind")]
    pub(super) lan_bind: String,
}

fn default_lan_bind() -> String {
    "0.0.0.0:0".into()
}

impl RemoteLinkHostConfig {
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        if self.version != 1 {
            bail!("unsupported Remote Link version");
        }
        validate_admission(&self.relay_url, &self.admission)?;
        match self.purpose {
            LinkPurpose::Session => {
                decode_key(self.peer_public_key.as_deref().unwrap_or_default())
                    .context("invalid pinned controller key")?;
                if self.grant_revision == 0 {
                    bail!("Remote Link grant revision must be positive");
                }
                let bind: SocketAddr = self
                    .lan_bind
                    .parse()
                    .context("invalid Remote Link LAN bind")?;
                if !bind.ip().is_unspecified() || bind.port() != 0 {
                    bail!("Remote Link LAN bind must select an ephemeral port on all interfaces");
                }
            }
            LinkPurpose::Enrollment => {
                validate_enrollment_id(self.enrollment_id.as_deref().unwrap_or_default())?;
                decode_key(self.enrollment_secret.as_deref().unwrap_or_default())
                    .context("invalid QR-only enrollment secret")?;
                if self.peer_public_key.is_some() || self.grant_revision != 0 {
                    bail!("enrollment cannot pre-authorize a controller or grant");
                }
            }
        }
        Ok(())
    }
}

/// Checks a relay URL and its admission bearer. Both the stdin host config
/// and every later IPC admission update go through this one check.
pub(super) fn validate_admission(relay_url: &str, admission: &str) -> anyhow::Result<()> {
    if !relay_url.starts_with("wss://") || relay_url.len() > 2048 {
        bail!("Remote Link relay URL must use wss");
    }
    if admission.is_empty()
        || admission.len() > 4096
        || admission
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
    {
        bail!("Remote Link admission is malformed");
    }
    Ok(())
}

/// Decodes a 32-byte key spelled as exactly 64 lowercase hex characters.
pub(super) fn decode_key(value: &str) -> anyhow::Result<Vec<u8>> {
    latch::hex::decode(value)
        .filter(|bytes| bytes.len() == 32)
        .ok_or_else(|| anyhow!("identity keys must be 32-byte lowercase hexadecimal values"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_key_accepts_only_lowercase_32_byte_hex() {
        assert_eq!(decode_key(&"ab".repeat(32)).unwrap(), vec![0xab; 32]);
        assert!(decode_key(&"AB".repeat(32)).is_err());
        assert!(decode_key(&"ab".repeat(31)).is_err());
        assert!(decode_key(&"zz".repeat(32)).is_err());
    }

    #[test]
    fn admission_check_refuses_whitespace_controls_and_non_wss() {
        let relay = "wss://relay.example/v1";
        assert!(validate_admission(relay, "token.value").is_ok());
        assert!(validate_admission(relay, "token value").is_err());
        assert!(validate_admission(relay, "token\n").is_err());
        assert!(validate_admission(relay, "").is_err());
        assert!(validate_admission(relay, &"a".repeat(4097)).is_err());
        assert!(validate_admission("ws://relay.example/v1", "token").is_err());
        let long_relay = format!("wss://{}", "a".repeat(2048));
        assert!(validate_admission(&long_relay, "token").is_err());
    }

    fn enrollment_config(enrollment_id: &str) -> RemoteLinkHostConfig {
        RemoteLinkHostConfig {
            version: 1,
            purpose: LinkPurpose::Enrollment,
            relay_url: "wss://relay.example/v1".into(),
            admission: "token".into(),
            peer_public_key: None,
            grant_revision: 0,
            enrollment_id: Some(enrollment_id.into()),
            enrollment_secret: Some("11".repeat(32)),
            lan_bind: default_lan_bind(),
        }
    }

    #[test]
    fn enrollment_config_requires_a_control_plane_enrollment_id() {
        assert!(enrollment_config(&format!("enr_{}", "a".repeat(32)))
            .validate()
            .is_ok());
        for bad in ["enrollment", "enr_abc", &format!("enr_{}", "A".repeat(32))] {
            assert!(enrollment_config(bad).validate().is_err(), "{bad}");
        }
    }
}
