use super::*;
use crate::test_support::{
    http::{body, fixture},
    process,
};
use bytes::Bytes;
use hyper::Response;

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
