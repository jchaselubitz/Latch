//! Sealing attention payloads to a phone's notification key.
//!
//! RFC 9180 HPKE in base mode with DHKEM(X25519, HKDF-SHA256), HKDF-SHA256,
//! and ChaCha20-Poly1305 — the suite CryptoKit names
//! `HPKE.Ciphersuite.Curve25519_SHA256_ChachaPoly`, so the phone's
//! notification extension opens it with the platform implementation.
//!
//! Wire form: lowercase hex of the 32-byte encapsulated key followed by the
//! ciphertext. The `info` string pins the purpose and version; the event id
//! is the associated data, so a sealed payload cannot be replayed under a
//! different event.
//!
//! An incident alert adds the "version 2" keys of
//! `docs/DECISION_ATTENTION_INBOX.md`: `i` (incident id), `c` (category
//! code) and `x` (expiry, Unix seconds). Every payload the Mac seals says
//! `"v": 2` ([`PAYLOAD_VERSION`]), incident alerts and the older approval and
//! completion alerts alike; the owner decided on 2026-12-14 that phone builds
//! from before the incident keys no longer need to open them. Those builds
//! refuse a `v` other than 1, so they do not open anything sealed here:
//! update the phone app with or before the Mac. An incident alert still says
//! `"k": "approval"`, and a current phone words it from the category and
//! drops it after the expiry. The HPKE `info` string stays
//! `latch-attention/v1`: it pins the cipher suite and purpose, which did not
//! change, and the phone derives the same key from it.

use anyhow::{anyhow, Result};
use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, OpModeS, Serializable};
use serde::Serialize;

use super::AttentionKind;
use crate::attention::contract::AttentionCategory;

/// HPKE `info`: purpose and payload version. The phone must use the same.
pub const INFO: &[u8] = b"latch-attention/v1";

/// The `v` every payload carries, incident alerts included. A phone that
/// only accepts version 1 does not open payloads with this value; the owner
/// accepted that on 2026-12-14. Current phones accept 1 and 2.
pub const PAYLOAD_VERSION: u8 = 2;

/// Longest sealed payload a phone accepts, as hex characters
/// (`AttentionPayload.maxSealedHexLength`); the control plane allows the
/// same.
pub const MAX_SEALED_HEX: usize = 2048;

/// Longest name or title carried, in characters. Keeps the sealed payload
/// well inside APNs' 4 KiB limit whatever a session was called.
pub const MAX_LABEL_CHARS: usize = 80;

/// The only facts a notification may state.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Payload {
    /// Format version.
    pub v: u8,
    /// Session id, so a tap can open exactly this session.
    pub s: String,
    /// Session name.
    pub n: String,
    /// Session title, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub t: Option<String>,
    /// `"approval"` or `"completion"`.
    pub k: &'static str,
    /// Request classification, if the connector supplied one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r: Option<String>,
    /// Display name for a requested app, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a: Option<String>,
    /// Background tasks still running when a turn completed. Absent when
    /// none are, so the alert says the agent finished working.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<u32>,
    /// Incident id (`inc_…`) of an incident alert.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub i: Option<String>,
    /// Incident category code of an incident alert. Sealed: the control
    /// plane never sees it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub c: Option<&'static str>,
    /// Unix seconds after which the phone drops the alert unshown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<u64>,
}

impl Payload {
    /// Builds the payload, bounding the labels.
    pub fn new(session: &str, name: &str, title: Option<&str>, kind: AttentionKind) -> Self {
        Self {
            v: PAYLOAD_VERSION,
            s: session.to_owned(),
            n: truncate(name),
            t: title.map(truncate).filter(|value| !value.is_empty()),
            r: None,
            a: None,
            b: None,
            i: None,
            c: None,
            x: None,
            k: match kind {
                AttentionKind::Approval => "approval",
                AttentionKind::Completion => "completion",
            },
        }
    }
    /// Adds the bounded request label to the sealed payload.
    pub fn with_request(mut self, kind: Option<&str>, app_name: Option<&str>) -> Self {
        self.r = kind.map(truncate);
        // Keep the expanded sealed payload within the phone's hex limit,
        // even when every character in the session labels takes four bytes.
        self.a = app_name.map(|name| name.chars().take(40).collect());
        self
    }
    /// Says how many background tasks a completed turn left running.
    pub fn with_background(mut self, count: Option<u32>) -> Self {
        self.b = count.filter(|count| *count > 0);
        self
    }
    /// Names the incident an alert is about, its category, and when the
    /// alert goes stale.
    pub fn with_incident(
        mut self,
        incident_id: &str,
        category: AttentionCategory,
        expires_at: u64,
    ) -> Self {
        self.i = Some(incident_id.chars().take(MAX_LABEL_CHARS).collect());
        self.c = category_code(category);
        self.x = Some(expires_at);
        self
    }
}

/// The contract spelling of a category, or `None` for one this build does
/// not know (the phone then says "needs attention").
pub fn category_code(category: AttentionCategory) -> Option<&'static str> {
    Some(match category {
        AttentionCategory::NeedsInput => "needs_input",
        AttentionCategory::SignInRequired => "sign_in_required",
        AttentionCategory::ConnectionProblem => "connection_problem",
        AttentionCategory::RateLimited => "rate_limited",
        AttentionCategory::AgentStopped => "agent_stopped",
        AttentionCategory::PossiblyStalled => "possibly_stalled",
        AttentionCategory::Unknown => return None,
    })
}

/// Bounds a label. Control characters are dropped: JSON spells each as six
/// bytes, which would break the size bound the phone relies on.
fn truncate(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_LABEL_CHARS)
        .collect()
}

/// Seals `payload` to `recipient` (an X25519 public key) for `event_id`.
pub fn seal(recipient: &[u8; 32], event_id: &str, payload: &Payload) -> Result<String> {
    let public = <X25519HkdfSha256 as hpke::Kem>::PublicKey::from_bytes(recipient)
        .map_err(|_| anyhow!("invalid notification key"))?;
    let plaintext = serde_json::to_vec(payload)?;
    let (encapped, ciphertext) =
        hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
            &OpModeS::Base,
            &public,
            INFO,
            &plaintext,
            event_id.as_bytes(),
        )
        .map_err(|_| anyhow!("sealing failed"))?;
    let mut wire = encapped.to_bytes().to_vec();
    wire.extend_from_slice(&ciphertext);
    Ok(crate::hex::encode(&wire))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hpke::{Kem as _, OpModeR};

    use super::interop;

    fn open(
        secret: &<X25519HkdfSha256 as hpke::Kem>::PrivateKey,
        event_id: &str,
        wire: &str,
    ) -> Vec<u8> {
        let bytes: Vec<u8> = (0..wire.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&wire[i..i + 2], 16).unwrap())
            .collect();
        let (encapped, ciphertext) = bytes.split_at(32);
        let encapped = <X25519HkdfSha256 as hpke::Kem>::EncappedKey::from_bytes(encapped).unwrap();
        hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
            &OpModeR::Base,
            secret,
            &encapped,
            INFO,
            ciphertext,
            event_id.as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn background_count_is_carried_only_when_work_is_running() {
        let payload = |count| {
            serde_json::to_value(
                Payload::new("ses_1", "n", None, AttentionKind::Completion).with_background(count),
            )
            .unwrap()
        };
        assert_eq!(payload(Some(2))["b"], 2);
        assert!(payload(Some(0)).get("b").is_none());
        assert!(payload(None).get("b").is_none());
    }

    #[test]
    fn sealed_payload_opens_only_for_its_event() {
        let (secret, public) = X25519HkdfSha256::gen_keypair();
        let key: [u8; 32] = public.to_bytes().as_slice().try_into().unwrap();
        let payload = Payload::new(
            "ses_1",
            "auth-refactor",
            Some("Refactor auth"),
            AttentionKind::Approval,
        );
        let wire = seal(&key, "0123456789abcdef0123456789abcdef", &payload).unwrap();
        let opened = open(&secret, "0123456789abcdef0123456789abcdef", &wire);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&opened).unwrap(),
            serde_json::json!({"v": 2, "s": "ses_1", "n": "auth-refactor", "t": "Refactor auth", "k": "approval"})
        );

        let bytes: Vec<u8> = (0..wire.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&wire[i..i + 2], 16).unwrap())
            .collect();
        let (encapped, ciphertext) = bytes.split_at(32);
        let encapped = <X25519HkdfSha256 as hpke::Kem>::EncappedKey::from_bytes(encapped).unwrap();
        let wrong_event = hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
            &OpModeR::Base,
            &secret,
            &encapped,
            INFO,
            ciphertext,
            b"ffffffffffffffffffffffffffffffff",
        );
        assert!(wrong_event.is_err());
    }

    /// The payload as a phone decodes it, mirrored from
    /// `AttentionPayload.init(from:)` in `apps/LatchMobile`: `v` must be in
    /// the accepted set, `k` must be `approval` or `completion`, `s` and `n`
    /// are required, and keys the decoder does not know are ignored.
    #[derive(serde::Deserialize, Debug)]
    struct PhonePayload {
        v: i64,
        s: String,
        n: String,
        #[allow(dead_code)]
        t: Option<String>,
        k: String,
        i: Option<String>,
        c: Option<String>,
        x: Option<u64>,
    }

    fn phone_opens(plaintext: &[u8], accepted_versions: &[i64]) -> Option<PhonePayload> {
        let payload: PhonePayload = serde_json::from_slice(plaintext).ok()?;
        (accepted_versions.contains(&payload.v)
            && (payload.k == "approval" || payload.k == "completion"))
            .then_some(payload)
    }

    /// A build from before the incident keys: version 1 only.
    fn version_1_phone_opens(plaintext: &[u8]) -> Option<PhonePayload> {
        phone_opens(plaintext, &[1])
    }

    /// A current build: versions 1 and 2.
    fn current_phone_opens(plaintext: &[u8]) -> Option<PhonePayload> {
        phone_opens(plaintext, &[1, 2])
    }

    fn incident_payload() -> Payload {
        Payload::new(
            "ses_1",
            "auth-refactor",
            Some("Refactor auth"),
            AttentionKind::Approval,
        )
        .with_incident(
            "inc_0123456789abcdef0123456789abcdef",
            AttentionCategory::SignInRequired,
            1_800_000_600,
        )
    }

    #[test]
    fn an_incident_alert_carries_its_id_category_and_expiry_sealed() {
        let (secret, public) = X25519HkdfSha256::gen_keypair();
        let key: [u8; 32] = public.to_bytes().as_slice().try_into().unwrap();
        let event = "0123456789abcdef0123456789abcdef";
        let wire = seal(&key, event, &incident_payload()).unwrap();
        let opened = open(&secret, event, &wire);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&opened).unwrap(),
            serde_json::json!({
                "v": 2, "s": "ses_1", "n": "auth-refactor", "t": "Refactor auth",
                "k": "approval", "i": "inc_0123456789abcdef0123456789abcdef",
                "c": "sign_in_required", "x": 1_800_000_600u64,
            })
        );
        // Nothing about the incident is readable on the wire.
        for forbidden in ["sign_in", "inc_", "ses_1", "auth-refactor", "Refactor"] {
            assert!(!wire.contains(forbidden), "{forbidden} in the clear");
        }
    }

    /// Every sealed payload says version 2, not only incident alerts. A
    /// decoder that only accepts version 1 refuses the new payload (the
    /// owner's decision of 2026-12-14); one that accepts 1 and 2 opens it and
    /// reads the incident keys.
    #[test]
    fn a_version_1_only_phone_refuses_and_a_current_phone_opens_an_incident_alert() {
        let (secret, public) = X25519HkdfSha256::gen_keypair();
        let key: [u8; 32] = public.to_bytes().as_slice().try_into().unwrap();
        let event = "0123456789abcdef0123456789abcdef";
        let wire = seal(&key, event, &incident_payload()).unwrap();
        let opened = open(&secret, event, &wire);
        assert!(
            version_1_phone_opens(&opened).is_none(),
            "a version 1 only phone must refuse a version 2 payload"
        );
        let payload = current_phone_opens(&opened).expect("a current phone opens the alert");
        assert_eq!(payload.v, 2);
        assert_eq!(payload.s, "ses_1");
        assert_eq!(payload.n, "auth-refactor");
        assert_eq!(payload.k, "approval");
        assert_eq!(
            payload.i.as_deref(),
            Some("inc_0123456789abcdef0123456789abcdef")
        );
        assert_eq!(payload.c.as_deref(), Some("sign_in_required"));
        assert_eq!(payload.x, Some(1_800_000_600));

        // Approval and completion alerts without incident keys move too.
        for kind in [AttentionKind::Approval, AttentionKind::Completion] {
            let plain = Payload::new("ses_1", "n", None, kind);
            let wire = seal(&key, event, &plain).unwrap();
            let opened = open(&secret, event, &wire);
            assert!(version_1_phone_opens(&opened).is_none());
            assert_eq!(current_phone_opens(&opened).unwrap().v, 2);
        }
    }

    /// The shared vectors were sealed with version 1 plaintext, before this
    /// build moved to version 2. A current phone still opens them.
    #[test]
    fn a_current_phone_still_opens_the_version_1_vectors() {
        let unhex = |value: &str| -> Vec<u8> {
            (0..value.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&value[i..i + 2], 16).unwrap())
                .collect()
        };
        let secret =
            <X25519HkdfSha256 as hpke::Kem>::PrivateKey::from_bytes(&unhex(interop::SECRET))
                .unwrap();
        for wire in [interop::INCIDENT_WIRE, interop::WIRE] {
            let opened = open(&secret, interop::EVENT, wire);
            let payload = current_phone_opens(&opened).expect("a current phone opens version 1");
            assert_eq!(payload.v, 1);
            assert!(version_1_phone_opens(&opened).is_some());
        }
    }

    /// The fixed version 2 vector, sealed by CryptoKit: it opens here to the
    /// exact plaintext, a current phone reads `v` 2 and the incident keys,
    /// and a phone that accepts only versions 1 and 2 refuses version 3.
    #[test]
    fn the_version_2_incident_vector_opens_and_version_3_is_refused() {
        let unhex = |value: &str| -> Vec<u8> {
            (0..value.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&value[i..i + 2], 16).unwrap())
                .collect()
        };
        let secret =
            <X25519HkdfSha256 as hpke::Kem>::PrivateKey::from_bytes(&unhex(interop::SECRET))
                .unwrap();
        let opened = open(&secret, interop::EVENT, interop::INCIDENT_V2_WIRE);
        assert_eq!(opened, interop::INCIDENT_V2_PLAINTEXT.as_bytes());
        let payload = current_phone_opens(&opened).expect("a current phone opens version 2");
        assert_eq!(payload.v, 2);
        assert_eq!(payload.s, "ses_vector");
        assert_eq!(
            payload.i.as_deref(),
            Some("inc_0123456789abcdef0123456789abcdef")
        );
        assert_eq!(payload.c.as_deref(), Some("needs_input"));
        assert_eq!(payload.x, Some(1_800_000_600));
        assert!(version_1_phone_opens(&opened).is_none());

        // The same alert one version on: a current phone refuses it.
        let version_3 = interop::INCIDENT_V2_PLAINTEXT.replacen(r#""v":2"#, r#""v":3"#, 1);
        assert!(current_phone_opens(version_3.as_bytes()).is_none());

        // And the vector is bound to its event.
        let wire = unhex(interop::INCIDENT_V2_WIRE);
        let (encapped, ciphertext) = wire.split_at(32);
        assert!(
            hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
                &OpModeR::Base,
                &secret,
                &<X25519HkdfSha256 as hpke::Kem>::EncappedKey::from_bytes(encapped).unwrap(),
                INFO,
                ciphertext,
                b"another event",
            )
            .is_err()
        );
    }

    #[test]
    fn the_largest_incident_alert_fits_the_phone_limit() {
        let (_, public) = X25519HkdfSha256::gen_keypair();
        let key: [u8; 32] = public.to_bytes().as_slice().try_into().unwrap();
        // Four-byte characters and control characters in every label.
        let label = "\u{1F600}\u{0007}".repeat(400);
        let payload = Payload::new(
            &format!("ses_{}", "a".repeat(64)),
            &label,
            Some(&label),
            AttentionKind::Approval,
        )
        .with_incident(
            &format!("inc_{}", "f".repeat(80)),
            AttentionCategory::ConnectionProblem,
            u64::MAX,
        );
        let wire = seal(&key, "0123456789abcdef0123456789abcdef", &payload).unwrap();
        assert!(
            wire.len() <= MAX_SEALED_HEX,
            "{} hex characters",
            wire.len()
        );
    }

    #[test]
    fn labels_are_bounded() {
        let long = "x".repeat(500);
        let payload = Payload::new("ses_1", &long, Some(""), AttentionKind::Completion);
        assert_eq!(payload.n.chars().count(), MAX_LABEL_CHARS);
        assert_eq!(payload.t, None);
        assert_eq!(payload.k, "completion");
    }
}

/// A fixed vector shared with the phone's `AttentionPayloadTests`: the same
/// bytes must open on both sides, which is what proves the two HPKE
/// implementations agree on the suite, `info`, and associated data.
#[cfg(test)]
pub(crate) mod interop {
    /// Recipient X25519 secret key.
    pub const SECRET: &str = "896615161d5c4dab6be99bb69b180f22c86eb0ac1b8912e958ed5dd08813573b";
    /// Event id used as associated data.
    pub const EVENT: &str = "0123456789abcdef0123456789abcdef";
    /// Sealed incident alert (version 1 plaintext, from before the Mac moved
    /// to version 2), same key and event:
    /// `{"v":1,"s":"ses_vector","n":"auth-refactor","t":"Refactor auth","k":"approval","i":"inc_0123456789abcdef0123456789abcdef","c":"needs_input","x":1800000600}`.
    pub const INCIDENT_WIRE: &str = "7239545aa568996c8c6a364f1e08c4cbec8b54bd576a8c8e94627c49a6820a1aaa7e72e5ec7f798561fdaf69b6fed18abce1de05c74e5bd7d71823145beb5435115da3735c1b8fd2abe67f86cda6ce6c9b5901e45853cb31c2e2645943898abaf0914184d00a03d91c0cfaafab2258b127cddbfda95bd980aaa1da2bb7604ddf933dc8d9a3bf29670be33e1ffe07dcceb144798cd043dba64a5faddde0603071d0c86fd2a5265daefb94623eb412dfda7626761e780755bc41491979df5a95c4004504ca09bb2dd788ac38";
    /// Sealed incident alert with version 2 plaintext, the form every
    /// payload sealed here now takes, same key and event:
    /// `{"v":2,"s":"ses_vector","n":"auth-refactor","t":"Refactor auth","k":"approval","i":"inc_0123456789abcdef0123456789abcdef","c":"needs_input","x":1800000600}`.
    /// Sealed once by CryptoKit (`HPKE.Sender`, the phone's implementation),
    /// so opening it here checks the suite in the other direction.
    pub const INCIDENT_V2_WIRE: &str = "b48e3bfc681abbd5b01c87375482c6006ac1c796afb791184761ac7af06d3530670867c6b3bf6497b54282a9bfb8f494b55c6738c3abdada5ad5f9e76aea6520023346a9875367b3f4e38d31765bade36667efd094fc4d299941665eebdc40adb6981a74517ea9521a4df9fb174ed8093a2dcea41aff240883e8d36de4a68b0667bbbed0ea4db5f6a03277c01c6154c0504a3f8e507fe523094e6b5302a7d44bbe21cd6409328aa1626cb2a67235d50d5c026a79b5142d3d17326a4997f94d42a02e0216fae7a21475e934";
    /// The exact plaintext of [`INCIDENT_V2_WIRE`].
    pub const INCIDENT_V2_PLAINTEXT: &str = r#"{"v":2,"s":"ses_vector","n":"auth-refactor","t":"Refactor auth","k":"approval","i":"inc_0123456789abcdef0123456789abcdef","c":"needs_input","x":1800000600}"#;
    /// Sealed (version 1 plaintext, as above) `{"v":1,"s":"ses_vector","n":"auth-refactor","t":"Refactor auth","k":"approval"}`.
    pub const WIRE: &str = "5395375bbdd01f8bf21bdef04680cbec79f3a2f8b3c110e5d0b3186636666c448553f9cf22c79b1b6ab25b15835e5f5256bacc499ec9f868201ccbdceea3c8f61a11422f256646f245c9acb01acb68787147a91ac93d9058e19acb2071a7acdbf93308d752a83beea3bea4abd7f8d548e758c16f473d3176e61a7541985ac6";

    #[test]
    fn the_shared_vector_opens() {
        use super::*;
        use hpke::OpModeR;
        let unhex = |value: &str| -> Vec<u8> {
            (0..value.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&value[i..i + 2], 16).unwrap())
                .collect()
        };
        let secret =
            <X25519HkdfSha256 as hpke::Kem>::PrivateKey::from_bytes(&unhex(SECRET)).unwrap();
        let wire = unhex(WIRE);
        let (encapped, ciphertext) = wire.split_at(32);
        let opened = hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, X25519HkdfSha256>(
            &OpModeR::Base,
            &secret,
            &<X25519HkdfSha256 as hpke::Kem>::EncappedKey::from_bytes(encapped).unwrap(),
            INFO,
            ciphertext,
            EVENT.as_bytes(),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&opened).unwrap(),
            serde_json::json!({"v": 1, "s": "ses_vector", "n": "auth-refactor", "t": "Refactor auth", "k": "approval"})
        );
    }
}
