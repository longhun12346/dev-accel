use dev_accel::env::{platform, state::EnvStateSnapshot, watchdog};
use std::process::Command;

#[test]
fn git_takeover_round_trip() {
    // Isolate Git and the recovery journal from both the user and parallel tests.
    const CHILD: &str = "DEV_ACCEL_GIT_ROUND_TRIP_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "git_takeover_round_trip"])
            .env(CHILD, "1")
            .env("GIT_CONFIG_GLOBAL", dir.path().join("gitconfig"))
            .env("DEV_ACCEL_HOME", dir.path())
            .status()
            .unwrap()
            .success());
        return;
    }
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let key = "http.https://github.com.proxy";
    git(&["config", "--global", key, ""]);
    let path = watchdog::default_state_path();
    let ca = path.with_file_name("example-ca.crt");
    std::fs::write(&ca, []).unwrap();
    let mut state = EnvStateSnapshot::default();
    platform::apply_git(&mut state, "http://localhost:1", &ca).unwrap();
    let mut journal = EnvStateSnapshot::load_from(&path).unwrap().unwrap();
    assert_eq!(journal.entries.len(), if cfg!(windows) { 1 } else { 2 });
    assert!(journal
        .entries
        .iter()
        .all(|entry| platform::git_key(&entry.key)));
    if !cfg!(windows) {
        let ca_key = "http.https://github.com.sslCAInfo";
        assert_eq!(
            git(&["config", "--global", "--get", ca_key]).trim(),
            ca.canonicalize().unwrap().to_str().unwrap()
        );
        git(&["config", "--global", ca_key, "user-edited"]);
        platform::apply_git(&mut state, "http://localhost:1", &ca).unwrap();
    }
    watchdog::restore_snapshot(&mut journal, &path).unwrap();
    assert_eq!(git(&["config", "--global", "--null", "--get", key]), "\0");
    if !cfg!(windows) {
        assert_eq!(
            git(&[
                "config",
                "--global",
                "--get",
                "http.https://github.com.sslCAInfo"
            ])
            .trim(),
            "user-edited"
        );
    }
    assert!(!path.exists());
}
