use super::*;

fn der(pem_text: &str) -> rustls::pki_types::CertificateDer<'static> {
    use rustls::pki_types::pem::PemObject;
    rustls::pki_types::CertificateDer::from_pem_slice(pem_text.as_bytes())
        .expect("valid PEM certificate")
}

#[test]
fn test_scoped_ca_whitelist_enforcement() {
    let bundle = LocalCaBundle::generate().expect("generate CA");
    assert!(bundle.root_cert_pem.contains("BEGIN CERTIFICATE"));
    assert!(bundle.intermediate_cert_pem.contains("BEGIN CERTIFICATE"));

    // 白名单域名允许签发
    let (cert, key) = bundle
        .issue_leaf_for_host("github.com")
        .expect("github.com should be allowed");
    assert!(cert.contains("BEGIN CERTIFICATE"));
    assert!(key.contains("BEGIN PRIVATE KEY"));

    // 非白名单域名必须拒绝
    assert!(bundle.issue_leaf_for_host("example.com").is_err());
    assert!(bundle.issue_leaf_for_host("google.com").is_err());
}

#[test]
fn intermediate_carries_name_constraints_and_signs_leaves() {
    let bundle = LocalCaBundle::generate().expect("generate CA");
    let (leaf_pem, _) = bundle
        .issue_leaf_for_host("github.com")
        .expect("issue leaf");

    // --- 中间证书：必须带 Name Constraints，且被 Root 签名 ---
    let inter_der = der(&bundle.intermediate_cert_pem);
    let (_, inter) = x509_parser::parse_x509_certificate(inter_der.as_ref()).unwrap();
    let constraints = inter
        .name_constraints()
        .expect("parsable name constraints")
        .expect("name constraints present");
    let permitted: Vec<&str> = constraints
        .value
        .permitted_subtrees
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter_map(|subtree| match subtree.base {
            x509_parser::extensions::GeneralName::DNSName(name) => Some(name),
            _ => None,
        })
        .collect();
    assert_eq!(
        permitted.len(),
        GITHUB_WHITELIST_HOSTS.len(),
        "every whitelisted host must be a permitted DNS subtree"
    );
    for host in GITHUB_WHITELIST_HOSTS {
        assert!(permitted.contains(host), "missing constraint for {host}");
    }

    let root_der = der(&bundle.root_cert_pem);
    let (_, root) = x509_parser::parse_x509_certificate(root_der.as_ref()).unwrap();
    assert_eq!(inter.issuer().as_raw(), root.subject().as_raw());
    inter
        .verify_signature(Some(root.public_key()))
        .expect("intermediate must be signed by root");

    // --- 终端证书：issuer 必须就是磁盘上那把中间证书 ---
    let leaf_der = der(&leaf_pem);
    let (_, leaf) = x509_parser::parse_x509_certificate(leaf_der.as_ref()).unwrap();
    assert_eq!(leaf.issuer().as_raw(), inter.subject().as_raw());
    leaf.verify_signature(Some(inter.public_key()))
        .expect("leaf must be signed by the persisted intermediate key");
    assert!(leaf
        .extensions()
        .iter()
        .any(|ext| ext.oid.to_id_string() == "2.5.29.17" /* SAN */));
}

#[test]
fn leaf_validity_is_bounded_by_the_persisted_intermediate() {
    let bundle = LocalCaBundle::generate().expect("generate CA");
    let (leaf_pem, _) = bundle
        .issue_leaf_for_host("github.com")
        .expect("issue leaf");

    let inter_der = der(&bundle.intermediate_cert_pem);
    let (_, inter) = x509_parser::parse_x509_certificate(inter_der.as_ref()).unwrap();
    let leaf_der = der(&leaf_pem);
    let (_, leaf) = x509_parser::parse_x509_certificate(leaf_der.as_ref()).unwrap();

    let inter_before = inter.validity().not_before.to_datetime();
    let inter_after = inter.validity().not_after.to_datetime();
    let leaf_before = leaf.validity().not_before.to_datetime();
    let leaf_after = leaf.validity().not_after.to_datetime();
    assert!(
        leaf_before >= inter_before && leaf_after <= inter_after,
        "leaf 有效期 {leaf_before}..{leaf_after} 越出中间证书 {inter_before}..{inter_after}"
    );
    // Apple 平台要求 TLS 服务端证书不超过 825 天
    assert!(leaf_after - leaf_before <= time::Duration::days(826));
}

#[test]
fn refuses_to_issue_from_an_intermediate_without_name_constraints() {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};

    // 造一张合法但**没有** Name Constraints 的中间证书，冒充被篡改过的持久化 bundle
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    let key = KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();

    let tampered = LocalCaBundle {
        root_cert_pem: cert.pem(),
        intermediate_cert_pem: cert.pem(),
        intermediate_key_pem: key.serialize_pem(),
    };
    let err = tampered
        .issue_leaf_for_host("github.com")
        .expect_err("没有 Name Constraints 的中间证书必须被拒绝");
    assert!(
        err.to_string().contains("name constraints"),
        "报错应指明 Name Constraints 缺失，实际：{err}"
    );
}
