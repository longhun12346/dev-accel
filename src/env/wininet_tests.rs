use super::*;
#[test]
fn same_subject_certificates_have_distinct_store_selectors() {
    let path = std::env::temp_dir().join(format!("dev-accel-cert-{}.pem", rand::random::<u64>()));
    let write_cert = || {
        let ca = crate::env::ca::LocalCaBundle::generate().unwrap();
        std::fs::write(&path, ca.root_cert_pem).unwrap();
        root_thumbprint(&path).unwrap()
    };
    let first = write_cert();
    assert_eq!(first.len(), 40);
    assert_ne!(first, write_cert());
    std::fs::remove_file(path).unwrap();
}
