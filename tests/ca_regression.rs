use dev_accel::{env::ca::LocalCaBundle, gateway::tls::crypto_provider};
use rustls::{
    client::{danger::ServerCertVerifier, WebPkiServerVerifier},
    pki_types::{pem::PemObject, CertificateDer, ServerName, UnixTime},
    RootCertStore,
};
use std::{sync::Arc, time::Duration};

#[test]
fn regression_fresh_leaf_has_a_rolling_usable_lifetime() {
    let _ = crypto_provider().install_default();
    let ca = LocalCaBundle::generate().unwrap();
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(ca.root_cert_pem.as_bytes()).unwrap())
        .unwrap();
    let verifier =
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::new(crypto_provider()))
            .build()
            .unwrap();
    let intermediate = CertificateDer::from_pem_slice(ca.intermediate_cert_pem.as_bytes()).unwrap();
    // A freshly issued desktop certificate must have at least 60 days of
    // usable life. Use a rolling verification clock, not a hard-coded 2027 date.
    let now = UnixTime::now();
    let later = UnixTime::since_unix_epoch(
        Duration::from_secs(now.as_secs()) + Duration::from_secs(60 * 24 * 60 * 60),
    );
    for &host in dev_accel::gateway::github::GITHUB_WHITELIST_HOSTS {
        let (leaf, _) = ca.issue_leaf_for_host(host).unwrap();
        let leaf = CertificateDer::from_pem_slice(leaf.as_bytes()).unwrap();
        let name = ServerName::try_from(host).unwrap();
        verifier
            .verify_server_cert(&leaf, std::slice::from_ref(&intermediate), &name, &[], now)
            .expect("fresh chain must be valid now");
        verifier
            .verify_server_cert(
                &leaf,
                std::slice::from_ref(&intermediate),
                &name,
                &[],
                later,
            )
            .expect("fresh leaf must retain 60 days of usable lifetime");
    }
}

#[test]
fn leaf_validity_is_bounded_by_its_persisted_issuer() {
    let ca = LocalCaBundle::generate().unwrap();
    let intermediate = CertificateDer::from_pem_slice(ca.intermediate_cert_pem.as_bytes()).unwrap();
    let (_, issuer) = x509_parser::parse_x509_certificate(intermediate.as_ref()).unwrap();
    let (leaf, _) = ca.issue_leaf_for_host("github.com").unwrap();
    let leaf = CertificateDer::from_pem_slice(leaf.as_bytes()).unwrap();
    let (_, leaf) = x509_parser::parse_x509_certificate(leaf.as_ref()).unwrap();
    assert!(leaf.validity().not_before >= issuer.validity().not_before);
    assert!(leaf.validity().not_after <= issuer.validity().not_after);
}
