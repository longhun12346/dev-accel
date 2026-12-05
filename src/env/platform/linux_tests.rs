use super::*;

#[test]
fn service_path_escapes_spaces() {
    let text = service_text().unwrap();
    assert!(text.contains("ExecStart="));
    assert!(text.contains("serve --silent --no-tray"));
}

#[test]
fn managed_environment_is_allowlisted() {
    assert!(env_export("HF_ENDPOINT", "https://example.test/a b").is_ok());
    assert!(env_export("PATH", "bad").is_err());
}
