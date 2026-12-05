use dev_accel::{
    core::model::{Capability, MirrorNode},
    env::{
        config::{default_mirrors_path, load_merged_nodes},
        manager::EnvManager,
        watchdog::default_state_path,
    },
};

#[path = "support/process.rs"]
mod test_process;

fn home() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("DEV_ACCEL_HOME").unwrap())
}

fn native_npm_cli() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        which::which("npm.cmd")
            .unwrap()
            .parent()
            .unwrap()
            .join("node_modules/npm/bin/npm-cli.js")
    }
    #[cfg(not(windows))]
    {
        which::which("npm").unwrap().canonicalize().unwrap()
    }
}

fn prepend_path(directory: &std::path::Path) {
    let mut paths = vec![directory.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
}

fn mock_npm() {
    let native = native_npm_cli();
    std::env::set_var("DEV_ACCEL_NATIVE_NPM_CLI", native);
    let directory = home().join("mock-bin");
    std::fs::create_dir_all(&directory).unwrap();
    #[cfg(windows)]
    {
        std::fs::write(directory.join("npm.cmd"), "test shim, never executed").unwrap();
        let script = directory.join("node_modules/npm/bin/npm-cli.js");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(script, include_str!("support/npm-cli.cjs")).unwrap();
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = directory.join("npm");
        let node = which::which("node").unwrap();
        std::fs::write(
            &script,
            format!(
                "#!{}\n{}",
                node.display(),
                include_str!("support/npm-cli.cjs")
            ),
        )
        .unwrap();
        std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    prepend_path(&directory);
}

#[test]
fn regression_npm_environment_override_does_not_leave_a_user_mirror() {
    if test_process::isolated("regression_npm_environment_override_does_not_leave_a_user_mirror") {
        return;
    }
    let npmrc = std::path::PathBuf::from(std::env::var_os("NPM_CONFIG_USERCONFIG").unwrap());
    let original = "registry=https://original.example/\n";
    std::fs::write(&npmrc, original).unwrap();
    std::env::set_var("NPM_CONFIG_REGISTRY", "https://environment.example/");
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let manager = EnvManager::new(0);
        manager
            .set_ecosystem_accel("npm", true, Some("https://registry.npmmirror.com/"))
            .await
            .unwrap();
        manager
            .set_ecosystem_accel("npm", false, None)
            .await
            .unwrap();
    });
    assert!(
        std::fs::read_to_string(npmrc)
            .unwrap()
            .contains(original.trim()),
        "disabling must restore the user file, not compare the environment-masked effective value"
    );
    assert!(
        !default_state_path().exists(),
        "a completed restore must clear the journal"
    );
}

#[test]
fn npm_user_registry_without_an_environment_override_round_trips() {
    if test_process::isolated("npm_user_registry_without_an_environment_override_round_trips") {
        return;
    }
    let npmrc = std::path::PathBuf::from(std::env::var_os("NPM_CONFIG_USERCONFIG").unwrap());
    std::fs::write(&npmrc, "registry=https://original.example/\nfund=false\n").unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let manager = EnvManager::new(0);
        manager
            .set_ecosystem_accel("npm", true, Some("https://registry.npmmirror.com/"))
            .await
            .unwrap();
        manager
            .set_ecosystem_accel("npm", false, None)
            .await
            .unwrap();
    });
    let restored = std::fs::read_to_string(npmrc).unwrap();
    assert!(restored.contains("registry=https://original.example/"));
    assert!(
        restored.contains("fund=false"),
        "unrelated npm options must survive"
    );
    assert!(!default_state_path().exists());
}

#[test]
fn regression_rejected_mirror_urls_never_log_credentials() {
    if test_process::isolated("regression_rejected_mirror_urls_never_log_credentials") {
        return;
    }
    let nodes = [
        MirrorNode::new(
            "userinfo",
            "https://review-user:dummy-review-password@mirror.example/",
            "test",
            [Capability::GithubRaw],
        ),
        MirrorNode::new(
            "query",
            "https://mirror.example/?token=dummy-review-token",
            "test",
            [Capability::GithubRaw],
        ),
        MirrorNode::new(
            "parse-error",
            "https://review-user:dummy-review-password@mirror.example:bad-port/",
            "test",
            [Capability::GithubRaw],
        ),
        MirrorNode::new(
            "fragment",
            "https://mirror.example/#dummy-review-fragment",
            "test",
            [Capability::GithubRaw],
        ),
    ];
    std::fs::write(default_mirrors_path(), serde_json::to_vec(&nodes).unwrap()).unwrap();
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(log.reopen().unwrap()))
        .finish();
    let merged = tracing::subscriber::with_default(subscriber, || load_merged_nodes(vec![]));
    assert!(merged.is_empty(), "invalid nodes must still be rejected");
    let logged = std::fs::read_to_string(log.path()).unwrap();
    assert!(logged.contains("dropping invalid mirror node"));
    for secret in [
        "review-user",
        "dummy-review-password",
        "dummy-review-token",
        "dummy-review-fragment",
    ] {
        assert!(
            !logged.contains(secret),
            "rejected mirror credentials must not enter diagnostic logs"
        );
    }
}

#[test]
fn journal_failure_never_mutates_the_npm_user_file() {
    if test_process::isolated("journal_failure_never_mutates_the_npm_user_file") {
        return;
    }
    let npmrc = std::path::PathBuf::from(std::env::var_os("NPM_CONFIG_USERCONFIG").unwrap());
    let original = "registry=https://original.example/\n";
    std::fs::write(&npmrc, original).unwrap();
    std::fs::create_dir(default_state_path()).unwrap(); // cannot atomically replace a directory with the journal
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        assert!(EnvManager::new(0)
            .set_ecosystem_accel("npm", true, Some("https://registry.npmmirror.com/"))
            .await
            .is_err());
    });
    assert_eq!(std::fs::read_to_string(npmrc).unwrap(), original);
}

#[test]
fn partially_failed_npm_write_is_compensated_using_the_recorded_file() {
    if test_process::isolated("partially_failed_npm_write_is_compensated_using_the_recorded_file") {
        return;
    }
    mock_npm();
    let npmrc = std::path::PathBuf::from(std::env::var_os("NPM_CONFIG_USERCONFIG").unwrap());
    std::fs::write(&npmrc, "registry=https://original.example/\n").unwrap();
    std::env::set_var("DEV_ACCEL_FAIL_AFTER_WRITE", "1");
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        assert!(EnvManager::new(0)
            .set_ecosystem_accel("npm", true, Some("https://registry.npmmirror.com/"))
            .await
            .is_err());
    });
    assert!(std::fs::read_to_string(npmrc)
        .unwrap()
        .contains("https://original.example/"));
    assert!(!default_state_path().exists());
}

#[test]
fn failed_compensation_retains_the_journal_and_can_be_retried() {
    if test_process::isolated("failed_compensation_retains_the_journal_and_can_be_retried") {
        return;
    }
    mock_npm();
    let npmrc = std::path::PathBuf::from(std::env::var_os("NPM_CONFIG_USERCONFIG").unwrap());
    std::fs::write(&npmrc, "registry=https://original.example/\n").unwrap();
    std::env::set_var("DEV_ACCEL_FAIL_AFTER_WRITE", "1");
    std::env::set_var("DEV_ACCEL_FAIL_RESTORE", "1");
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let manager = EnvManager::new(0);
        assert!(manager
            .set_ecosystem_accel("npm", true, Some("https://registry.npmmirror.com/"))
            .await
            .is_err());
        let journal = dev_accel::env::state::EnvStateSnapshot::load_from(&default_state_path())
            .unwrap()
            .unwrap();
        assert_eq!(journal.entries.len(), 1);
        assert_eq!(journal.entries[0].target.as_deref(), npmrc.to_str());
        std::env::remove_var("DEV_ACCEL_FAIL_RESTORE");
        manager.restore_on_exit().await.unwrap();
    });
    assert!(std::fs::read_to_string(npmrc)
        .unwrap()
        .contains("https://original.example/"));
    assert!(!default_state_path().exists());
}

#[test]
fn npm_restore_keeps_the_original_scope_after_userconfig_changes() {
    if test_process::isolated("npm_restore_keeps_the_original_scope_after_userconfig_changes") {
        return;
    }
    let first = std::path::PathBuf::from(std::env::var_os("NPM_CONFIG_USERCONFIG").unwrap());
    let other = home().join("other-npmrc");
    std::fs::write(&first, "registry=https://original.example/?a=1&b=2\n").unwrap();
    std::fs::write(&other, "registry=https://other.example/\n").unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let manager = EnvManager::new(0);
        manager
            .set_ecosystem_accel("npm", true, Some("https://registry.npmmirror.com/"))
            .await
            .unwrap();
        std::env::set_var("NPM_CONFIG_USERCONFIG", &other);
        manager
            .set_ecosystem_accel("npm", false, None)
            .await
            .unwrap();
    });
    assert!(std::fs::read_to_string(first)
        .unwrap()
        .contains("https://original.example/?a=1&b=2"));
    assert_eq!(
        std::fs::read_to_string(other).unwrap(),
        "registry=https://other.example/\n"
    );
}

#[test]
fn pip_restore_ignores_effective_environment_and_configuration_file_changes() {
    if test_process::isolated(
        "pip_restore_ignores_effective_environment_and_configuration_file_changes",
    ) {
        return;
    }
    let first = home().join("pip.ini");
    let other = home().join("other-pip.ini");
    std::fs::write(
        &first,
        "[global]\nindex-url = https://original.example/simple\n[install]\ntimeout = 42\n",
    )
    .unwrap();
    std::fs::write(
        &other,
        "[global]\nindex-url = https://other.example/simple\n",
    )
    .unwrap();
    std::env::set_var("PIP_CONFIG_FILE", &first);
    std::env::set_var("PIP_INDEX_URL", "https://environment.example/simple");
    let entry = dev_accel::env::user_env::apply_pip_index("https://mirror.example/simple").unwrap();
    std::env::set_var("PIP_CONFIG_FILE", &other);
    assert!(dev_accel::env::user_env::restore_pip_index(&entry).unwrap());
    let restored = std::fs::read_to_string(first).unwrap();
    assert!(restored.contains("https://original.example/simple"));
    assert!(restored.contains("timeout = 42"));
    assert!(std::fs::read_to_string(other)
        .unwrap()
        .contains("https://other.example/simple"));
}

#[test]
fn pip_restore_preserves_an_absent_original_index() {
    if test_process::isolated("pip_restore_preserves_an_absent_original_index") {
        return;
    }
    let file = home().join("pip.ini");
    std::fs::write(&file, "[install]\ntimeout = 42\n").unwrap();
    std::env::set_var("PIP_CONFIG_FILE", &file);
    let entry = dev_accel::env::user_env::apply_pip_index("https://mirror.example/simple").unwrap();
    assert!(entry.original_value.is_none());
    dev_accel::env::user_env::restore_pip_index(&entry).unwrap();
    assert!(!std::fs::read_to_string(file).unwrap().contains("index-url"));
}

#[test]
fn go_restore_uses_persistent_goenv_not_the_effective_environment() {
    if test_process::isolated("go_restore_uses_persistent_goenv_not_the_effective_environment") {
        return;
    }
    if which::which("go").is_err() {
        assert!(
            std::env::var_os("DEV_ACCEL_REQUIRE_GO").is_none(),
            "CI requires the actual Go SDK"
        );
        let directory = home().join("go-mock");
        std::fs::create_dir_all(&directory).unwrap();
        let node = which::which("node").unwrap();
        let executable = directory.join(if cfg!(windows) { "go.exe" } else { "go" });
        std::fs::hard_link(&node, &executable)
            .or_else(|_| std::fs::copy(&node, &executable).map(|_| ()))
            .unwrap();
        let script = directory.join("go-cli.cjs");
        std::fs::write(&script, include_str!("support/go-cli.cjs")).unwrap();
        std::env::set_var("DEV_ACCEL_NATIVE_NPM_CLI", native_npm_cli());
        std::env::set_var(
            "NODE_OPTIONS",
            format!(
                "--require={}",
                serde_json::to_string(&script.to_string_lossy()).unwrap()
            ),
        );
        prepend_path(&directory);
    }
    let first = home().join("goenv");
    let other = home().join("other-goenv");
    std::fs::write(&first, "GOPROXY=https://original.example/,direct\n").unwrap();
    std::fs::write(&other, "GOPROXY=https://other.example/,direct\n").unwrap();
    std::env::set_var("GOENV", &first);
    std::env::set_var("GOPROXY", "https://environment.example/,direct");
    let entry = dev_accel::env::user_env::apply_goproxy("https://mirror.example/").unwrap();
    std::env::set_var("GOENV", &other);
    dev_accel::env::user_env::restore_goproxy(&entry).unwrap();
    assert!(std::fs::read_to_string(first)
        .unwrap()
        .contains("https://original.example/,direct"));
    assert!(std::fs::read_to_string(other)
        .unwrap()
        .contains("https://other.example/,direct"));
}

#[test]
fn invalid_preferences_never_overwrite_the_original_or_leave_a_tool_takeover() {
    if test_process::isolated(
        "invalid_preferences_never_overwrite_the_original_or_leave_a_tool_takeover",
    ) {
        return;
    }
    let npmrc = std::path::PathBuf::from(std::env::var_os("NPM_CONFIG_USERCONFIG").unwrap());
    let preferences = dev_accel::env::config::default_config_path();
    std::fs::write(&npmrc, "registry=https://original.example/\n").unwrap();
    std::fs::write(&preferences, "{broken preferences").unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        assert!(EnvManager::new(0)
            .set_ecosystem_accel("npm", true, Some("https://registry.npmmirror.com/"))
            .await
            .is_err());
    });
    assert_eq!(
        std::fs::read_to_string(preferences).unwrap(),
        "{broken preferences"
    );
    assert!(std::fs::read_to_string(npmrc)
        .unwrap()
        .contains("https://original.example/"));
    assert!(!default_state_path().exists());
}
