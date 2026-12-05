use dev_accel::env::runtime::RuntimeInfo;
use std::{
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct GatewayProcess(Option<Child>);

impl Drop for GatewayProcess {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[tokio::test]
async fn startup_output_does_not_disclose_dashboard_token() {
    let home = tempfile::tempdir().unwrap();
    let mut gateway = GatewayProcess(Some(
        Command::new(env!("CARGO_BIN_EXE_dev-accel"))
            .args(["serve", "--no-tray", "--silent", "--port", "0"])
            .env("DEV_ACCEL_HOME", home.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    let info = loop {
        if let Ok(Some(info)) = RuntimeInfo::load_from(&home.path().join("runtime.json")) {
            break info;
        }
        assert!(
            gateway.0.as_mut().unwrap().try_wait().unwrap().is_none(),
            "gateway exited before startup"
        );
        assert!(Instant::now() < deadline, "gateway startup timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    // Serving HTTP starts after the banner. Don't rely on a fixed sleep.
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap();
    loop {
        if client
            .get(format!("http://127.0.0.1:{}/health", info.port))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            break;
        }
        assert!(Instant::now() < deadline, "gateway health check timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let token = reqwest::Url::parse(&info.ui_url)
        .unwrap()
        .query_pairs()
        .find(|(key, _)| key == "token")
        .unwrap()
        .1
        .into_owned();
    assert!(!token.is_empty());
    let mut child = gateway.0.take().unwrap();
    child.kill().unwrap();
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stdout.contains("dev-accel open"),
        "missing safe console instruction"
    );
    for text in [stdout, stderr] {
        assert!(!text.contains(&token), "dashboard credential was disclosed");
        assert!(!text.contains("token="), "authenticated URL was disclosed");
    }
}

#[test]
fn open_requires_a_running_gateway_without_printing_credentials() {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dev-accel"))
        .arg("open")
        .env("DEV_ACCEL_HOME", home.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("token="));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("token="));
}

#[test]
fn doctor_redacts_credentials_in_existing_git_proxy_configuration() {
    let home = tempfile::tempdir().unwrap();
    let git_config = home.path().join("gitconfig");
    let result = Command::new("git")
        .args(["config", "--file"])
        .arg(&git_config)
        .args([
            "http.https://github.com.proxy",
            "http://review-user:dummy-doctor-password@127.0.0.1:1234/?token=dummy-doctor-token",
        ])
        .status()
        .unwrap();
    assert!(result.success());
    let output = Command::new(env!("CARGO_BIN_EXE_dev-accel"))
        .arg("doctor")
        .env("DEV_ACCEL_HOME", home.path())
        .env("GIT_CONFIG_GLOBAL", git_config)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("http://127.0.0.1:1234/"));
    for secret in ["review-user", "dummy-doctor-password", "dummy-doctor-token"] {
        assert!(
            !stdout.contains(secret),
            "doctor must not print stored proxy credentials"
        );
    }
}
