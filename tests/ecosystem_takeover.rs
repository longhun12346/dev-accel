use dev_accel::{
    core::ecosystem::{initial_ecosystem_list, EcosystemMirrorResult},
    env::{
        config::{default_config_path, UserConfig},
        manager::EnvManager,
        watchdog::default_state_path,
    },
};
use std::process::Command;

#[test]
fn ecosystem_restart_and_failed_pip_are_transactional() {
    const CHILD: &str = "DEV_ACCEL_ECO_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ecosystem_restart_and_failed_pip_are_transactional"
            ])
            .env(CHILD, "1")
            .env("DEV_ACCEL_HOME", dir.path())
            .env("NPM_CONFIG_USERCONFIG", dir.path().join("npmrc"))
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success());
        return;
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let manager = EnvManager::new(0);
        let mirror = "https://registry.npmmirror.com/";
        manager
            .set_ecosystem_accel("npm", true, Some(mirror))
            .await
            .unwrap();
        assert!(default_state_path().exists());
        manager.restore_on_exit().await.unwrap();
        assert!(!default_state_path().exists());
        assert!(UserConfig::load_or_default(&default_config_path())
            .enabled_ecosystems
            .contains("npm"));
        let restarted = EnvManager::new(0);
        let mut ecosystems = initial_ecosystem_list();
        ecosystems[0].best = Some(EcosystemMirrorResult {
            name: "test".into(),
            mirror_url: mirror.into(),
            ok: true,
            latency_ms: 1,
            apply_cmd: "".into(),
        });
        restarted.apply_saved_ecosystems(&ecosystems).await;
        assert!(restarted.status().await.eco_enabled["npm"]);
        restarted
            .set_ecosystem_accel("npm", false, None)
            .await
            .unwrap();
        restarted.apply_saved_ecosystems(&ecosystems).await;
        assert!(!restarted.status().await.eco_enabled["npm"]);
        assert!(!default_state_path().exists());
        // A missing pip must fail, not silently mark uv/PyPI enabled.
        std::env::set_var("PATH", "");
        let failed = EnvManager::new(0);
        assert!(failed
            .set_ecosystem_accel("pypi", true, Some("https://pypi.example/simple"))
            .await
            .is_err());
        assert!(!default_state_path().exists());
        assert!(!UserConfig::load_or_default(&default_config_path())
            .enabled_ecosystems
            .contains("pypi"));
    });
}
