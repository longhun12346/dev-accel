use super::*;
#[test]
fn launch_agent_roundtrip_escapes_paths() {
    let agent = LaunchAgent {
        label: "test".into(),
        program_arguments: vec!["/Users/A&B/dev-accel".into()],
        run_at_load: true,
    };
    let mut bytes = Vec::new();
    plist::to_writer_xml(&mut bytes, &agent).unwrap();
    assert_eq!(plist::from_bytes::<LaunchAgent>(&bytes).unwrap(), agent);
}

#[test]
fn generated_chain_validates_with_apple_tls_policy() {
    use security_framework::{
        policy::SecPolicy, secure_transport::SslProtocolSide, trust::SecTrust,
    };
    let ca = crate::env::ca::LocalCaBundle::generate().unwrap();
    let (leaf, _) = ca.issue_leaf_for_host("github.com").unwrap();
    let chain = [
        parse_cert(leaf.as_bytes()).unwrap(),
        parse_cert(ca.intermediate_cert_pem.as_bytes()).unwrap(),
    ];
    let root = parse_cert(ca.root_cert_pem.as_bytes()).unwrap();
    for (host, expected) in [("github.com", true), ("example.org", false)] {
        let policy = SecPolicy::create_ssl(SslProtocolSide::SERVER, Some(host));
        let mut trust = SecTrust::create_with_certificates(&chain, &[policy]).unwrap();
        trust
            .set_anchor_certificates(std::slice::from_ref(&root))
            .unwrap();
        trust.set_trust_anchor_certificates_only(true).unwrap();
        trust.set_network_fetch_allowed(false).unwrap();
        let result = trust.evaluate_with_error();
        assert_eq!(result.is_ok(), expected, "{host}: {result:?}");
    }
}
#[test]
fn shell_loader_preserves_paths_and_user_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("A &' B");
    prepare_shell(&dir).unwrap();
    let variable = dir.join("env.d/HF_ENDPOINT");
    let value = "https://example.org/?a='b'&c=$(false)";
    atomic_write(
        &variable,
        shell_export("HF_ENDPOINT", value).unwrap().as_bytes(),
    )
    .unwrap();
    let script = dir.join("env.sh");
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", ". \"$1\" && printf '%s' \"$HF_ENDPOINT\"", "sh"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, value.as_bytes());
    std::fs::write(&script, "# my edits").unwrap();
    assert!(prepare_shell(&dir).is_err());
    assert_eq!(std::fs::read_to_string(script).unwrap(), "# my edits");
    assert!(shell_export("PATH", value).is_err());
}
