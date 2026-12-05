//! Tests that change process-wide environment run in an isolated child, not beside other tests.
use std::process::Command;

pub(crate) fn isolated(test_name: &str) -> bool {
    const CHILD_CASE: &str = "DEV_ACCEL_REGRESSION_CASE";
    // Unit test names omit the crate prefix; integration callers pass their exact test name.
    let test_name = test_name.strip_prefix("dev_accel::").unwrap_or(test_name);
    if std::env::var(CHILD_CASE).as_deref() == Ok(test_name) {
        return false;
    }

    let home = tempfile::tempdir().expect("isolated regression home");
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test_name, "--nocapture"])
        .env(CHILD_CASE, test_name)
        .env("DEV_ACCEL_HOME", home.path())
        .env("NPM_CONFIG_USERCONFIG", home.path().join("npmrc"))
        .env("NPM_CONFIG_GLOBALCONFIG", home.path().join("global-npmrc"))
        .env("NPM_CONFIG_CACHE", home.path().join("npm-cache"))
        .env("NPM_CONFIG_LOCATION", "user")
        .env("NPM_CONFIG_GLOBAL", "false")
        .current_dir(home.path());
    for name in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
        "NPM_CONFIG_REGISTRY",
        "npm_config_registry",
        "NODE_OPTIONS",
        "PYTHONPATH",
    ] {
        command.env_remove(name);
    }
    // Bypass any OS-level egress proxy for the fixtures without changing system settings.
    command.env("NO_PROXY", "127.0.0.1,localhost,localhost.,::1");
    assert!(
        command
            .status()
            .expect("spawn isolated regression")
            .success(),
        "isolated regression {test_name} failed; see the child assertion above"
    );
    true
}
