use super::*;
use crate::test_support::{
    http::{body, fixture},
    process,
};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::Response;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

fn runtime_for(endpoint: &str, instance_id: Option<&str>) -> RuntimeInfo {
    RuntimeInfo {
        pid: std::process::id(),
        port: reqwest::Url::parse(endpoint).unwrap().port().unwrap(),
        ui_url: format!("{endpoint}/ui?token=legacy-dummy"),
        pid_start: crate::env::watchdog::process_start_time(std::process::id()),
        instance_id: instance_id.map(str::to_owned),
    }
}

#[tokio::test]
async fn live_pid_requires_the_matching_endpoint_identity() {
    let endpoint = fixture(|_| {
        Response::new(body(Bytes::from_static(
            br#"{"status":"ok","instance_id":"matching"}"#,
        )))
    })
    .await;
    let url = reqwest::Url::parse(&endpoint.url).unwrap();
    let mut info = RuntimeInfo {
        pid: std::process::id(),
        port: url.port().unwrap(),
        ui_url: format!("{}/ui?token=dummy", endpoint.url),
        pid_start: crate::env::watchdog::process_start_time(std::process::id()),
        instance_id: Some("matching".into()),
    };
    assert!(info.is_running().await.unwrap());
    info.instance_id = Some("not-this-instance".into());
    assert!(!info.is_running().await.unwrap());
    info.pid_start = info.pid_start.map(|value| value.wrapping_add(1));
    assert!(!info.is_running().await.unwrap());
}

#[tokio::test]
async fn legacy_runtime_is_checked_through_authenticated_status() {
    let endpoint = fixture(|request| {
        assert_eq!(request.uri().path(), "/api/status");
        assert_eq!(
            request.headers().get("x-dev-accel-token").unwrap(),
            "legacy-dummy"
        );
        Response::new(body(Bytes::from_static(br#"{"capabilities":[],"env":{}}"#)))
    })
    .await;
    let info = RuntimeInfo {
        pid: std::process::id(),
        port: reqwest::Url::parse(&endpoint.url).unwrap().port().unwrap(),
        ui_url: format!("{}/ui?token=legacy-dummy", endpoint.url),
        pid_start: None,
        instance_id: None,
    };
    assert!(info.is_running().await.unwrap());
}

#[test]
fn instance_lock_is_exclusive_and_released_on_drop() {
    if process::isolated(concat!(
        module_path!(),
        "::instance_lock_is_exclusive_and_released_on_drop"
    )) {
        return;
    }
    let first = try_lock_instance().unwrap().unwrap();
    assert!(try_lock_instance().unwrap().is_none());
    drop(first);
    assert!(try_lock_instance().unwrap().is_some());
}

#[tokio::test]
async fn invalid_runtime_metadata_never_contacts_an_endpoint() {
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let endpoint = fixture(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Response::new(body(Bytes::from_static(br#"{"instance_id":"matching"}"#)))
    })
    .await;
    let mut info = runtime_for(&endpoint.url, Some("matching"));
    for url in [
        "not a URL".to_owned(),
        format!("https://127.0.0.1:{}/ui", info.port),
        format!("http://localhost:{}/ui", info.port),
        format!("http://user:password@127.0.0.1:{}/ui", info.port),
        format!("http://127.0.0.1:{}/ui", info.port.wrapping_add(1)),
    ] {
        info.ui_url = url;
        assert!(info.is_running().await.is_err(), "{}", info.ui_url);
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn legacy_runtime_without_a_nonempty_token_never_sends_a_request() {
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let endpoint = fixture(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Response::new(body(Bytes::from_static(br#"{"capabilities":[],"env":{}}"#)))
    })
    .await;
    let mut info = runtime_for(&endpoint.url, None);
    for suffix in ["/ui", "/ui?token=", "/ui?other=value"] {
        info.ui_url = format!("{}{suffix}", endpoint.url);
        let error = info.is_running().await.unwrap_err();
        assert!(error.to_string().contains("authentication token"));
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn endpoint_status_and_json_must_prove_the_expected_instance() {
    for (status, payload, instance, expected) in [
        (
            401,
            r#"{"instance_id":"matching"}"#,
            Some("matching"),
            false,
        ),
        (
            500,
            r#"{"instance_id":"matching"}"#,
            Some("matching"),
            false,
        ),
        (200, r#"{}"#, Some("matching"), false),
        (200, r#"{"instance_id":42}"#, Some("matching"), false),
        (200, r#"{"capabilities":{},"env":{}}"#, None, false),
        (200, r#"{"capabilities":[],"env":[]}"#, None, false),
        (200, r#"{"capabilities":[]}"#, None, false),
        (200, r#"{"capabilities":[],"env":{}}"#, None, true),
    ] {
        let endpoint = fixture(move |_| {
            Response::builder()
                .status(status)
                .body(body(Bytes::from_static(payload.as_bytes())))
                .unwrap()
        })
        .await;
        let info = runtime_for(&endpoint.url, instance);
        assert_eq!(info.is_running().await.unwrap(), expected, "{payload}");
    }
}

#[tokio::test]
async fn malformed_and_oversized_identity_responses_fail_closed() {
    for payload in [b"not JSON".to_vec(), vec![b' '; 256 * 1024 + 1]] {
        let payload = Bytes::from(payload);
        let endpoint = fixture(move |_| Response::new(body(payload.clone()))).await;
        let info = runtime_for(&endpoint.url, Some("matching"));
        assert!(info.is_running().await.is_err());
    }
}

#[tokio::test]
async fn unavailable_identity_endpoint_never_confirms_a_running_gateway() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let info = runtime_for(
        &format!("http://{}", listener.local_addr().unwrap()),
        Some("matching"),
    );
    drop(listener);
    // Windows can report a refused loopback connection only after the request
    // deadline. That uncertainty must remain a safe retry error, not "running".
    match info.is_running().await {
        Ok(running) => assert!(!running),
        Err(error) => assert!(error.to_string().contains("无法确认现有实例状态")),
    }
}

#[tokio::test]
async fn stalled_identity_body_respects_the_confirmation_deadline() {
    let endpoint = fixture(|_| {
        Response::new(
            http_body_util::StreamBody::new(futures_util::stream::pending::<
                Result<hyper::body::Frame<Bytes>, std::io::Error>,
            >())
            .boxed(),
        )
    })
    .await;
    let info = runtime_for(&endpoint.url, Some("matching"));
    let result = tokio::time::timeout(std::time::Duration::from_secs(4), info.is_running())
        .await
        .expect("runtime confirmation must not hang on a stalled response");
    assert!(result.is_err());
}

#[test]
fn runtime_persistence_round_trips_and_does_not_overwrite_on_path_errors() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("nested/runtime.json");
    assert!(RuntimeInfo::load_from(&path).unwrap().is_none());
    let info = runtime_for("http://127.0.0.1:12345", Some("persisted"));
    info.save_to(&path).unwrap();
    let loaded = RuntimeInfo::load_from(&path).unwrap().unwrap();
    assert_eq!(loaded.pid, info.pid);
    assert_eq!(loaded.pid_start, info.pid_start);
    assert_eq!(loaded.instance_id, info.instance_id);
    assert_eq!(loaded.port, info.port);
    assert_eq!(loaded.ui_url, info.ui_url);
    std::fs::write(&path, b"broken JSON").unwrap();
    assert!(RuntimeInfo::load_from(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"broken JSON");
    assert!(info.save_to(&path.join("runtime.json")).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"broken JSON");
    assert!(RuntimeInfo::load_from(home.path()).is_err());

    let legacy: RuntimeInfo =
        serde_json::from_str(r#"{"pid":1,"port":12345,"ui_url":"http://127.0.0.1:12345/ui"}"#)
            .unwrap();
    assert!(legacy.pid_start.is_none());
    assert!(legacy.instance_id.is_none());
}

#[cfg(windows)]
#[test]
fn explicit_app_home_takes_precedence_over_local_app_data() {
    if process::isolated(concat!(
        module_path!(),
        "::explicit_app_home_takes_precedence_over_local_app_data"
    )) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let explicit = home.path().join("explicit");
    let platform = home.path().join("platform");
    unsafe {
        std::env::set_var("DEV_ACCEL_HOME", &explicit);
        std::env::set_var("LOCALAPPDATA", &platform);
    }
    assert_eq!(default_app_data_dir(), explicit);
    assert_eq!(default_runtime_path(), explicit.join("runtime.json"));
    unsafe { std::env::remove_var("DEV_ACCEL_HOME") };
    assert_eq!(default_app_data_dir(), platform.join("dev-accel"));
}
