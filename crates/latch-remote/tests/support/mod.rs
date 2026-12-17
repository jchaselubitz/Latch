//! Test certificates shared by the WSS relay harnesses.
#![allow(dead_code)]

use openssl::{pkcs12::Pkcs12, pkey::PKey, stack::Stack, x509::X509};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair};
use tokio_native_tls::TlsAcceptor;

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|value| format!("{value:02x}")).collect()
}

pub fn decode(value: &str) -> Vec<u8> {
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
        .collect()
}

/// A TLS acceptor for a leaf certificate named `subject`, plus the CA's PEM.
///
/// `label` names the CA ("Latch {label} CA") and the PKCS#12 bundle
/// ("latch-{label}"); keep it distinct per caller.
pub fn test_certificates(subject: &str, label: &str) -> (TlsAcceptor, String) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    // rcgen gives every certificate the same default subject; OpenSSL then
    // sees a leaf whose issuer equals its own subject and treats it as
    // self-signed, so the Linux CI run rejected the chain that
    // Security.framework accepted. Distinct names keep both verifiers honest.
    ca_params
        .distinguished_name
        .push(DnType::CommonName, format!("Latch {label} CA"));
    let ca = ca_params.self_signed(&ca_key).unwrap();

    let leaf_key = KeyPair::generate().unwrap();
    let mut leaf_params = CertificateParams::new(vec![subject.to_owned()]).unwrap();
    leaf_params
        .distinguished_name
        .push(DnType::CommonName, subject);
    let leaf = leaf_params.signed_by(&leaf_key, &ca, &ca_key).unwrap();
    let leaf_x509 = X509::from_pem(leaf.pem().as_bytes()).unwrap();
    let ca_x509 = X509::from_pem(ca.pem().as_bytes()).unwrap();
    let pkey = PKey::private_key_from_pem(leaf_key.serialize_pem().as_bytes()).unwrap();
    let mut chain = Stack::new().unwrap();
    chain.push(ca_x509).unwrap();
    let mut bundle = Pkcs12::builder();
    bundle
        .name(&format!("latch-{label}"))
        .pkey(&pkey)
        .cert(&leaf_x509)
        .ca(chain);
    let der = bundle.build2("latch-test").unwrap().to_der().unwrap();
    let identity = native_tls::Identity::from_pkcs12(&der, "latch-test").unwrap();
    (
        TlsAcceptor::from(native_tls::TlsAcceptor::new(identity).unwrap()),
        ca.pem(),
    )
}
