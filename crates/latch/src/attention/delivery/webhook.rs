//! Outbound webhooks: target rules, Standard Webhooks signing and the HTTPS
//! transport.
//!
//! **Signing** follows Standard Webhooks (<https://www.standardwebhooks.com>):
//! the key is the base64 after `whsec_` in the destination's secret, the
//! signed content is `{webhook-id}.{webhook-timestamp}.{body}`, and the
//! `webhook-signature` header is `v1,` followed by the base64 HMAC-SHA256 of
//! it. `webhook-id` is the event id (the idempotency key), `webhook-timestamp`
//! the Unix seconds of this attempt; each retry is signed again.
//!
//! **Targets.** HTTPS only, no user information in the URL, no redirects
//! followed, no proxy. Every address the host resolves to is checked and the
//! connection is pinned to exactly those addresses, so a DNS answer that
//! changes between check and connect (rebinding) cannot move it. Loopback and
//! private addresses (and plain HTTP, only towards them) are allowed only
//! with the destination's explicit local-testing flag; link-local, metadata,
//! unspecified, multicast, documentation and reserved addresses are always
//! refused.

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use hmac::{KeyInit, Mac};

use super::files::WebhookConfig;
use crate::attention::contract::AttentionDeliveryFailure;

/// Largest request body (plan §8).
pub const MAX_BODY_BYTES: usize = 16 * 1024;
/// Longest accepted URL.
pub const MAX_URL_BYTES: usize = 2048;
/// Prefix of a signing secret.
pub const SECRET_PREFIX: &str = "whsec_";
/// Random bytes in a signing key.
const KEY_BYTES: usize = 32;
/// The tolerance receivers should apply to `webhook-timestamp`.
pub const TIMESTAMP_TOLERANCE: Duration = Duration::from_secs(5 * 60);

type HmacSha256 = hmac::Hmac<sha2_hmac::Sha256>;

/// Why a webhook target is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TargetError {
    /// Not a URL.
    #[error("not a valid URL")]
    Malformed,
    /// Not `https` (or `http` with the local-testing flag).
    #[error("the URL must use https")]
    Scheme,
    /// The URL carries a user name or password.
    #[error("the URL must not carry a user name or password")]
    Credentials,
    /// Longer than [`MAX_URL_BYTES`] or has a fragment.
    #[error("the URL is too long or has a fragment")]
    Shape,
    /// The host is, or resolves to, an address that is not allowed.
    #[error("the host is {0}, which webhooks may not reach{1}")]
    Address(&'static str, &'static str),
    /// The host does not resolve.
    #[error("the host does not resolve")]
    Unresolved,
}

/// What kind of address a target resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressClass {
    /// Globally routable.
    Public,
    /// This host.
    Loopback,
    /// RFC 1918, unique local, carrier-grade NAT.
    Private,
    /// Link-local, cloud metadata, unspecified, multicast, documentation,
    /// benchmarking or reserved: never reachable.
    Forbidden(&'static str),
}

impl AddressClass {
    fn name(self) -> &'static str {
        match self {
            Self::Public => "a public address",
            Self::Loopback => "a loopback address",
            Self::Private => "a private address",
            Self::Forbidden(name) => name,
        }
    }
}

/// Classifies one address.
pub fn classify(ip: IpAddr) -> AddressClass {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

fn classify_v4(ip: Ipv4Addr) -> AddressClass {
    let [a, b, c, _] = ip.octets();
    if ip == Ipv4Addr::new(169, 254, 169, 254) || ip == Ipv4Addr::new(100, 100, 100, 200) {
        return AddressClass::Forbidden("a cloud metadata address");
    }
    match (a, b, c) {
        (0, _, _) => AddressClass::Forbidden("an unspecified address"),
        (127, _, _) => AddressClass::Loopback,
        (10, _, _) | (192, 168, _) => AddressClass::Private,
        (172, 16..=31, _) => AddressClass::Private,
        (100, 64..=127, _) => AddressClass::Private,
        (169, 254, _) => AddressClass::Forbidden("a link-local address"),
        (192, 0, 0) => AddressClass::Forbidden("a reserved address"),
        (192, 0, 2) | (198, 51, 100) | (203, 0, 113) => {
            AddressClass::Forbidden("a documentation address")
        }
        (198, 18..=19, _) => AddressClass::Forbidden("a benchmarking address"),
        (224..=239, _, _) => AddressClass::Forbidden("a multicast address"),
        (240..=255, _, _) => AddressClass::Forbidden("a reserved address"),
        _ => AddressClass::Public,
    }
}

fn classify_v6(ip: Ipv6Addr) -> AddressClass {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return classify_v4(v4);
    }
    let segments = ip.segments();
    // NAT64 (64:ff9b::/96) carries an IPv4 address.
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        let [a, b] = segments[6].to_be_bytes();
        let [c, d] = segments[7].to_be_bytes();
        return classify_v4(Ipv4Addr::new(a, b, c, d));
    }
    if ip.is_unspecified() {
        return AddressClass::Forbidden("an unspecified address");
    }
    if ip.is_loopback() {
        return AddressClass::Loopback;
    }
    // AWS's IPv6 metadata endpoint sits inside the unique local range.
    if ip == Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254) {
        return AddressClass::Forbidden("a cloud metadata address");
    }
    match segments[0] {
        0xfe80..=0xfebf => AddressClass::Forbidden("a link-local address"),
        0xfec0..=0xfeff => AddressClass::Forbidden("a site-local address"),
        0xfc00..=0xfdff => AddressClass::Private,
        0xff00..=0xffff => AddressClass::Forbidden("a multicast address"),
        0x2001 if segments[1] == 0x0db8 => AddressClass::Forbidden("a documentation address"),
        // Everything outside 2000::/3 is unassigned or special.
        first if !(0x2000..=0x3fff).contains(&first) => {
            AddressClass::Forbidden("a reserved address")
        }
        _ => AddressClass::Public,
    }
}

fn check_address(
    ip: IpAddr,
    https: bool,
    allow_local_testing: bool,
) -> Result<AddressClass, TargetError> {
    let class = classify(ip);
    let hint = " without --allow-local-testing";
    match class {
        AddressClass::Forbidden(_) => Err(TargetError::Address(class.name(), "")),
        AddressClass::Loopback | AddressClass::Private if !allow_local_testing => {
            Err(TargetError::Address(class.name(), hint))
        }
        // Plain HTTP is for local testing: never towards a public address.
        AddressClass::Public if !https => Err(TargetError::Scheme),
        _ => Ok(class),
    }
}

/// Parses and checks a webhook URL as far as is possible without resolving
/// it. Resolution is checked again before every send.
pub fn parse_target(url: &str, allow_local_testing: bool) -> Result<reqwest::Url, TargetError> {
    if url.len() > MAX_URL_BYTES {
        return Err(TargetError::Shape);
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| TargetError::Malformed)?;
    let https = match parsed.scheme() {
        "https" => true,
        "http" if allow_local_testing => false,
        _ => return Err(TargetError::Scheme),
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(TargetError::Credentials);
    }
    if parsed.fragment().is_some() {
        return Err(TargetError::Shape);
    }
    match host_of(&parsed).ok_or(TargetError::Malformed)? {
        Host::Ip(ip) => {
            check_address(ip, https, allow_local_testing)?;
        }
        Host::Name(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            if (name == "localhost" || name.ends_with(".localhost")) && !allow_local_testing {
                return Err(TargetError::Address(
                    "a loopback address",
                    " without --allow-local-testing",
                ));
            }
        }
    }
    Ok(parsed)
}

enum Host {
    Ip(IpAddr),
    Name(String),
}

fn host_of(url: &reqwest::Url) -> Option<Host> {
    let host = url.host_str()?;
    if let Some(inner) = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        return inner
            .parse::<Ipv6Addr>()
            .ok()
            .map(|ip| Host::Ip(IpAddr::V6(ip)));
    }
    match host.parse::<Ipv4Addr>() {
        Ok(ip) => Some(Host::Ip(IpAddr::V4(ip))),
        Err(_) if host.is_empty() => None,
        Err(_) => Some(Host::Name(host.to_owned())),
    }
}

/// `scheme://host[:port]/path`, without user information or query: safe
/// to print and log.
pub fn redact_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(parsed) => {
            let host = parsed.host_str().unwrap_or("?");
            let port = parsed
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            let query = if parsed.query().is_some() { "?…" } else { "" };
            format!("{}://{host}{port}{}{query}", parsed.scheme(), parsed.path())
        }
        Err(_) => "<invalid url>".to_owned(),
    }
}

/// A new signing secret: `whsec_` and the base64 of 32 random bytes.
pub fn new_secret() -> std::io::Result<String> {
    let bytes = crate::util::random_bytes(KEY_BYTES)?;
    Ok(format!("{SECRET_PREFIX}{}", BASE64.encode(bytes)))
}

fn secret_key(secret: &str) -> Option<Vec<u8>> {
    BASE64
        .decode(secret.strip_prefix(SECRET_PREFIX)?)
        .ok()
        .filter(|key| !key.is_empty())
}

/// The `webhook-signature` header value: `v1,` and the base64 HMAC-SHA256
/// of `{id}.{timestamp}.{body}` under the secret's key.
pub fn sign(secret: &str, id: &str, timestamp: u64, body: &[u8]) -> Option<String> {
    let key = secret_key(secret)?;
    let mut mac = HmacSha256::new_from_slice(&key).ok()?;
    mac.update(id.as_bytes());
    mac.update(b".");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    Some(format!("v1,{}", BASE64.encode(mac.finalize().into_bytes())))
}

/// One signed request.
#[derive(Debug, Clone)]
pub struct Outgoing {
    /// `webhook-id`: the event id.
    pub id: String,
    /// `webhook-timestamp`: Unix seconds of this attempt.
    pub timestamp: u64,
    /// The JSON body.
    pub body: Vec<u8>,
    /// `X-MCP-Subscription-Id`, for an MCP Events delivery.
    pub subscription_id: Option<String>,
}

/// The header that names the MCP Events subscription a delivery is for.
pub const SUBSCRIPTION_HEADER: &str = "X-MCP-Subscription-Id";

/// Turns a host name into addresses. Injectable so tests can make a name
/// resolve anywhere without a DNS server.
pub trait Resolver: Send + Sync + 'static {
    /// Every address `host` resolves to, with `port`.
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>>;
}

/// The system resolver.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move { Ok(tokio::net::lookup_host((host, port)).await?.collect()) })
    }
}

/// Sends signed webhook requests.
#[derive(Clone)]
pub struct HttpTransport {
    timeout: Duration,
    resolver: Arc<dyn Resolver>,
}

impl HttpTransport {
    /// A transport with a request timeout and a resolver.
    pub fn new(timeout: Duration, resolver: Arc<dyn Resolver>) -> Self {
        Self { timeout, resolver }
    }

    /// Resolves and checks the target, then sends one request pinned to the
    /// checked addresses. The response body is never read.
    pub async fn send(
        &self,
        config: &WebhookConfig,
        outgoing: &Outgoing,
    ) -> Result<u16, SendFailure> {
        self.exchange(config, outgoing, 0)
            .await
            .map(|(status, _)| status)
    }

    /// Like [`Self::send`], and reads at most `limit` bytes of a successful
    /// answer (the MCP Events verification echo).
    pub async fn send_reading(
        &self,
        config: &WebhookConfig,
        outgoing: &Outgoing,
        limit: usize,
    ) -> Result<(u16, Vec<u8>), SendFailure> {
        self.exchange(config, outgoing, limit).await
    }

    async fn exchange(
        &self,
        config: &WebhookConfig,
        outgoing: &Outgoing,
        limit: usize,
    ) -> Result<(u16, Vec<u8>), SendFailure> {
        if outgoing.body.len() > MAX_BODY_BYTES {
            return Err(SendFailure::new(
                AttentionDeliveryFailure::PayloadTooLarge,
                "body over 16 KiB",
            ));
        }
        let url = parse_target(&config.url, config.allow_local_testing).map_err(|error| {
            SendFailure::new(
                AttentionDeliveryFailure::ConnectionFailed,
                error.to_string(),
            )
        })?;
        let https = url.scheme() == "https";
        let port = url.port_or_known_default().unwrap_or(443);
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(self.timeout)
            .connect_timeout(self.timeout)
            .https_only(!config.allow_local_testing)
            .user_agent("latch-attention/1");
        if let Some(Host::Name(name)) = host_of(&url) {
            let addresses = tokio::time::timeout(self.timeout, self.resolver.resolve(&name, port))
                .await
                .map_err(|_| SendFailure::new(AttentionDeliveryFailure::Timeout, "dns timeout"))?
                .map_err(|_| {
                    SendFailure::new(
                        AttentionDeliveryFailure::ConnectionFailed,
                        TargetError::Unresolved.to_string(),
                    )
                })?;
            if addresses.is_empty() {
                return Err(SendFailure::new(
                    AttentionDeliveryFailure::ConnectionFailed,
                    TargetError::Unresolved.to_string(),
                ));
            }
            // Every address must pass: a mixed answer is refused whole.
            for address in &addresses {
                check_address(address.ip(), https, config.allow_local_testing).map_err(
                    |error| {
                        SendFailure::new(
                            AttentionDeliveryFailure::ConnectionFailed,
                            error.to_string(),
                        )
                    },
                )?;
            }
            builder = builder.resolve_to_addrs(&name, &addresses);
        }
        let client = builder.build().map_err(|_| {
            SendFailure::new(AttentionDeliveryFailure::ConnectionFailed, "client setup")
        })?;
        let signature = sign(
            &config.secret,
            &outgoing.id,
            outgoing.timestamp,
            &outgoing.body,
        )
        .ok_or_else(|| {
            SendFailure::new(AttentionDeliveryFailure::ConnectionFailed, "invalid secret")
        })?;
        let mut request = client
            .post(url)
            .header("content-type", "application/json")
            .header("webhook-id", &outgoing.id)
            .header("webhook-timestamp", outgoing.timestamp.to_string())
            .header("webhook-signature", signature);
        if let Some(subscription) = &outgoing.subscription_id {
            request = request.header(SUBSCRIPTION_HEADER, subscription);
        }
        let response = request
            .body(outgoing.body.clone())
            .send()
            .await
            .map_err(|error| {
                let class = if error.is_timeout() {
                    AttentionDeliveryFailure::Timeout
                } else {
                    AttentionDeliveryFailure::ConnectionFailed
                };
                SendFailure::new(
                    class,
                    if error.is_timeout() {
                        "timeout"
                    } else {
                        "connection"
                    },
                )
            })?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        if limit > 0 && (200..=299).contains(&status) {
            let mut response = response;
            while body.len() < limit {
                match response.chunk().await {
                    Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                    _ => break,
                }
            }
            body.truncate(limit);
        } else {
            drop(response);
        }
        match status {
            200..=299 => Ok((status, body)),
            401 | 403 => Err(SendFailure::status(
                AttentionDeliveryFailure::Unauthorized,
                status,
            )),
            413 => Err(SendFailure::status(
                AttentionDeliveryFailure::PayloadTooLarge,
                status,
            )),
            429 => Err(SendFailure::status(
                AttentionDeliveryFailure::RateLimited,
                status,
            )),
            408 | 504 => Err(SendFailure::status(
                AttentionDeliveryFailure::Timeout,
                status,
            )),
            _ => Err(SendFailure::status(
                AttentionDeliveryFailure::Rejected,
                status,
            )),
        }
    }
}

/// A failed send: its contract class and a short reason for the owner's
/// log (never a response body, URL or secret).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendFailure {
    /// The contract's failure class.
    pub class: AttentionDeliveryFailure,
    /// A short reason.
    pub reason: String,
}

impl SendFailure {
    /// The HTTP status the receiver answered with, when it answered.
    pub fn http_status(&self) -> Option<u16> {
        self.reason.strip_prefix("HTTP ")?.parse().ok()
    }

    fn new(class: AttentionDeliveryFailure, reason: impl Into<String>) -> Self {
        Self {
            class,
            reason: reason.into(),
        }
    }

    fn status(class: AttentionDeliveryFailure, status: u16) -> Self {
        Self::new(class, format!("HTTP {status}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_4231_vectors_hold_for_the_hmac() {
        // Test case 2 of RFC 4231: key "Jefe".
        let mut mac = HmacSha256::new_from_slice(b"Jefe").unwrap();
        mac.update(b"what do ya want for nothing?");
        assert_eq!(
            crate::hex::encode(&mac.finalize().into_bytes()),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn the_standard_webhooks_example_signature_is_reproduced() {
        // The example in the Standard Webhooks specification.
        let signature = sign(
            "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw",
            "msg_p5jXN8AQM9LWM0D4loKWxJek",
            1_614_265_330,
            br#"{"test": 2432232314}"#,
        );
        assert_eq!(
            signature.as_deref(),
            Some("v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=")
        );
        assert_eq!(sign("not-a-secret", "id", 1, b"x"), None);
        let secret = new_secret().unwrap();
        assert!(secret.starts_with(SECRET_PREFIX));
        assert_eq!(secret_key(&secret).unwrap().len(), 32);
    }

    #[test]
    fn addresses_are_classified() {
        let class = |text: &str| classify(text.parse().unwrap());
        assert_eq!(class("93.184.216.34"), AddressClass::Public);
        assert_eq!(class("2606:4700::1111"), AddressClass::Public);
        assert_eq!(class("127.0.0.1"), AddressClass::Loopback);
        assert_eq!(class("::1"), AddressClass::Loopback);
        assert_eq!(class("::ffff:127.0.0.1"), AddressClass::Loopback);
        for private in [
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "100.64.0.1",
            "fd12::1",
        ] {
            assert_eq!(class(private), AddressClass::Private, "{private}");
        }
        for forbidden in [
            "169.254.169.254",
            "169.254.1.1",
            "100.100.100.200",
            "fd00:ec2::254",
            "fe80::1",
            "0.0.0.0",
            "::",
            "224.0.0.1",
            "255.255.255.255",
            "192.0.2.1",
            "64:ff9b::a9fe:a9fe",
            "::ffff:169.254.169.254",
            "2001:db8::1",
            "ff02::1",
        ] {
            assert!(
                matches!(class(forbidden), AddressClass::Forbidden(_)),
                "{forbidden}"
            );
        }
        assert_eq!(class("172.32.0.1"), AddressClass::Public);
    }

    #[test]
    fn targets_follow_the_scheme_and_address_rules() {
        assert!(parse_target("https://hooks.example.com/latch?x=1", false).is_ok());
        assert_eq!(
            parse_target("http://hooks.example.com/latch", false),
            Err(TargetError::Scheme)
        );
        assert_eq!(
            parse_target("ftp://hooks.example.com/latch", true),
            Err(TargetError::Scheme)
        );
        assert_eq!(
            parse_target("https://user:pw@hooks.example.com/", false),
            Err(TargetError::Credentials)
        );
        assert_eq!(
            parse_target("https://hooks.example.com/#frag", false),
            Err(TargetError::Shape)
        );
        for local in [
            "https://127.0.0.1/",
            "https://[::1]:8443/",
            "https://10.0.0.5/",
            "https://localhost/",
            "https://app.localhost/",
        ] {
            assert!(
                matches!(parse_target(local, false), Err(TargetError::Address(..))),
                "{local}"
            );
            assert!(parse_target(local, true).is_ok(), "{local}");
        }
        assert!(parse_target("http://127.0.0.1:9/hook", true).is_ok());
        // Plain HTTP is never for a public address, flag or not.
        assert_eq!(
            parse_target("http://93.184.216.34/", true),
            Err(TargetError::Scheme)
        );
        for never in [
            "https://169.254.169.254/latest/meta-data",
            "https://[fe80::1]/",
            "https://[fd00:ec2::254]/",
            "https://0.0.0.0/",
        ] {
            assert!(
                matches!(parse_target(never, true), Err(TargetError::Address(..))),
                "{never}"
            );
        }
        assert_eq!(
            redact_url("https://hooks.example.com:8443/a/b?token=secret"),
            "https://hooks.example.com:8443/a/b?…"
        );
    }
}
