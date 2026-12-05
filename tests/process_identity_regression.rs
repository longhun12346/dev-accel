#![cfg(target_os = "linux")]

use dev_accel::env::{
    runtime::RuntimeInfo,
    state::EnvStateSnapshot,
    watchdog::{is_process_alive_with_start, process_start_time},
};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

fn stale_snapshot(home: &Path) {
    let pid = std::process::id();
    let actual_start = process_start_time(pid).expect("Linux process start time");
    let stale_start = actual_start.wrapping_add(1);
    assert!(!is_process_alive_with_start(pid, Some(stale_start)));
    // No external entries: never revert an actual live process's configuration.
    EnvStateSnapshot {
        pid,
        pid_start: Some(stale_start),
        entries: vec![],
    }
    .save_to(&home.join("state.json"))
    .unwrap();
}

#[test]
fn regression_offline_restore_uses_pid_and_start_time() {
    let home = tempfile::tempdir().unwrap();
    stale_snapshot(home.path());
    let result = Command::new(env!("CARGO_BIN_EXE_dev-accel"))
        .arg("restore")
        .env("DEV_ACCEL_HOME", home.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "restore must not confuse a different process with the journal's original owner"
    );
    assert!(!home.path().join("state.json").exists());
}

struct GatewayProcess(Child);

impl Drop for GatewayProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn wait_for_our_gateway(gateway: &mut GatewayProcess, home: &Path) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(250))
        .build()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            gateway.0.try_wait().unwrap().is_none(),
            "startup exited before replacing metadata owned by a different process"
        );
        if let Ok(Some(info)) = RuntimeInfo::load_from(&home.join("runtime.json")) {
            if info.pid == gateway.0.id()
                && client
                    .get(format!("http://127.0.0.1:{}/health", info.port))
                    .send()
                    .await
                    .is_ok_and(|response| response.status().is_success())
            {
                break;
            }
        }
        assert!(Instant::now() < deadline, "isolated startup timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn regression_startup_recovers_a_snapshot_with_a_reused_pid() {
    let home = tempfile::tempdir().unwrap();
    stale_snapshot(home.path());
    let mut gateway = GatewayProcess(
        Command::new(env!("CARGO_BIN_EXE_dev-accel"))
            .args(["serve", "--no-tray", "--silent", "--port", "0"])
            .env("DEV_ACCEL_HOME", home.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_our_gateway(&mut gateway, home.path()).await;
    assert!(!home.path().join("state.json").exists());
}

#[tokio::test]
async fn regression_stale_runtime_does_not_identify_an_unrelated_live_process_as_gateway() {
    let home = tempfile::tempdir().unwrap();
    let reserved = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let old_port = reserved.local_addr().unwrap().port();
    drop(reserved);
    RuntimeInfo {
        pid: std::process::id(), // The test runner is alive, but is not a gateway.
        port: old_port,
        ui_url: format!("http://127.0.0.1:{old_port}/ui?token=review-dummy"),
        pid_start: None,
        instance_id: None,
    }
    .save_to(&home.path().join("runtime.json"))
    .unwrap();
    let mut gateway = GatewayProcess(
        Command::new(env!("CARGO_BIN_EXE_dev-accel"))
            .args(["serve", "--no-tray", "--silent", "--port", "0"])
            .env("DEV_ACCEL_HOME", home.path())
            // Linux openers (including WSL's powershell.exe) are PATH-resolved.
            // Prevent the buggy single-instance branch from opening a real browser.
            .env("PATH", "")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_our_gateway(&mut gateway, home.path()).await;
}
