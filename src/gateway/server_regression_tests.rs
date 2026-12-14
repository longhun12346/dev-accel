use super::*;
use crate::{
    core::{
        model::{MirrorNode, ProbeOutcome},
        probe::Prober,
    },
    test_support::{
        http::{body, fixture},
        process,
    },
};
use std::sync::atomic::{AtomicUsize, Ordering};

macro_rules! isolate {
    ($test:ident) => {
        if process::isolated(concat!(module_path!(), "::", stringify!($test))) {
            return;
        }
    };
}

fn scheduler(nodes: Vec<MirrorNode>) -> Arc<Scheduler> {
    Arc::new(Scheduler::new(
        nodes,
        Prober::new(Duration::from_secs(1)).unwrap(),
    ))
}

async fn authenticated_direct(
    server: &GatewayServer,
    method: &Method,
    url: &str,
    payload: Bytes,
) -> Response<GatewayBody> {
    let mut headers = hyper::HeaderMap::new();
    headers.insert("authorization", "Bearer review-dummy".parse().unwrap());
    tokio::time::timeout(
        Duration::from_secs(5),
        server.route_and_forward_github(method, "github.com", "/login", url, &headers, payload),
    )
    .await
    .expect("direct-forward fixture must not hang")
}

#[tokio::test]
async fn regression_direct_forward_preserves_authentication_challenges() {
    isolate!(regression_direct_forward_preserves_authentication_challenges);
    let origin = fixture(|_| {
        Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header("www-authenticate", "Basic realm=\"private-repository\"")
            .body(body(Bytes::new()))
            .unwrap()
    })
    .await;
    let server = GatewayServer::new(scheduler(vec![]), 0).unwrap();
    let response = authenticated_direct(&server, &Method::GET, &origin.url, Bytes::new()).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.headers().get("www-authenticate"),
        Some(&HeaderValue::from_static(
            "Basic realm=\"private-repository\""
        )),
        "the Git client must receive the origin's 401 challenge"
    );
}

#[tokio::test]
async fn regression_direct_forward_preserves_all_session_cookies() {
    isolate!(regression_direct_forward_preserves_all_session_cookies);
    let origin = fixture(|_| {
        Response::builder()
            .header("set-cookie", "first=dummy; Secure; HttpOnly")
            .header("set-cookie", "second=dummy; Secure; HttpOnly")
            .header("vary", "Accept")
            .body(body(Bytes::new()))
            .unwrap()
    })
    .await;
    let server = GatewayServer::new(scheduler(vec![]), 0).unwrap();
    let response = authenticated_direct(&server, &Method::GET, &origin.url, Bytes::new()).await;
    let cookies: Vec<_> = response.headers().get_all("set-cookie").iter().collect();
    assert_eq!(
        cookies.len(),
        2,
        "all origin Set-Cookie headers must survive direct forwarding"
    );
    assert_eq!(
        response.headers().get("vary"),
        Some(&HeaderValue::from_static("Accept"))
    );
}

#[tokio::test]
async fn regression_direct_redirect_is_returned_to_the_calling_client() {
    isolate!(regression_direct_redirect_is_returned_to_the_calling_client);
    let landing_hits = Arc::new(AtomicUsize::new(0));
    let seen = landing_hits.clone();
    let origin = fixture(move |request| {
        if request.uri().path() == "/landing" {
            seen.fetch_add(1, Ordering::SeqCst);
            Response::new(body(Bytes::new()))
        } else {
            Response::builder()
                .status(StatusCode::TEMPORARY_REDIRECT)
                .header("location", "/landing")
                .body(body(Bytes::new()))
                .unwrap()
        }
    })
    .await;
    let server = GatewayServer::new(scheduler(vec![]), 0).unwrap();
    let response = authenticated_direct(
        &server,
        &Method::POST,
        &origin.url,
        Bytes::from_static(b"private request body"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        response.headers().get("location"),
        Some(&HeaderValue::from_static("/landing"))
    );
    assert_eq!(
        landing_hits.load(Ordering::SeqCst),
        0,
        "direct proxy must not replay the redirect itself"
    );
}

#[tokio::test]
async fn direct_forward_still_removes_response_hop_by_hop_headers() {
    isolate!(direct_forward_still_removes_response_hop_by_hop_headers);
    let origin = fixture(|_| {
        Response::builder()
            .header("connection", "x-response-hop")
            .header("x-response-hop", "must-not-leak")
            .header("etag", "\"origin-etag\"")
            .body(body(Bytes::new()))
            .unwrap()
    })
    .await;
    let server = GatewayServer::new(scheduler(vec![]), 0).unwrap();
    let response = authenticated_direct(&server, &Method::GET, &origin.url, Bytes::new()).await;
    assert!(!response.headers().contains_key("connection"));
    assert!(!response.headers().contains_key("x-response-hop"));
    assert_eq!(
        response.headers().get("etag"),
        Some(&HeaderValue::from_static("\"origin-etag\""))
    );
}

#[tokio::test]
async fn regression_all_mirror_cache_misses_fall_back_to_origin() {
    isolate!(regression_all_mirror_cache_misses_fall_back_to_origin);
    let origin_hits = Arc::new(AtomicUsize::new(0));
    let seen = origin_hits.clone();
    let upstream = fixture(move |request| {
        let status = if request.uri().path().starts_with("/missing-a/") {
            StatusCode::NOT_FOUND
        } else if request.uri().path().starts_with("/missing-b/") {
            StatusCode::GONE
        } else {
            seen.fetch_add(1, Ordering::SeqCst);
            StatusCode::OK
        };
        Response::builder()
            .status(status)
            .body(body(Bytes::from_static(b"asset")))
            .unwrap()
    })
    .await;
    let cap = Capability::GithubRaw;
    let scheduler = scheduler(vec![
        MirrorNode::new(
            "missing-a",
            format!("{}/missing-a", upstream.url),
            "a",
            [cap],
        ),
        MirrorNode::new(
            "missing-b",
            format!("{}/missing-b", upstream.url),
            "b",
            [cap],
        ),
    ]);
    for (node_id, latency_ms) in [("missing-a", 40), ("missing-b", 80)] {
        scheduler
            .apply_probe_outcome(&ProbeOutcome {
                node_id: node_id.into(),
                capability: cap,
                ok: true,
                latency_ms,
                throughput_bps: None,
                status_code: Some(200),
                reason: None,
                detail: None,
            })
            .await;
    }
    let server = GatewayServer::new(scheduler.clone(), 0).unwrap();
    // Supply a loopback origin to the internal router instead of contacting GitHub.
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        server.route_and_forward_github(
            &Method::GET,
            "raw.githubusercontent.com",
            "/o/r/main/README",
            &format!("{}/origin", upstream.url),
            &hyper::HeaderMap::new(),
            Bytes::new(),
        ),
    )
    .await
    .expect("cache-miss failover fixture must not hang");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(origin_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        scheduler.select_candidates(cap, 2).await.len(),
        2,
        "cache misses must not cool entire healthy nodes"
    );
}

#[tokio::test]
async fn verification_checks_the_complete_payload_not_just_http_200() {
    isolate!(verification_checks_the_complete_payload_not_just_http_200);
    for (payload, expected) in [
        (Bytes::from_static(b"Hello World!\n"), StatusCode::OK),
        (
            Bytes::from_static(b"<html>fake success</html>"),
            StatusCode::BAD_GATEWAY,
        ),
        (Bytes::from(vec![b'x'; 65 * 1024]), StatusCode::BAD_GATEWAY),
    ] {
        let mirror = fixture(move |_| Response::new(body(payload.clone()))).await;
        let cap = Capability::GithubRaw;
        let scheduler = scheduler(vec![MirrorNode::new("mirror", &mirror.url, "test", [cap])]);
        scheduler
            .apply_probe_outcome(&ProbeOutcome {
                node_id: "mirror".into(),
                capability: cap,
                ok: true,
                latency_ms: 10,
                throughput_bps: None,
                status_code: Some(200),
                reason: None,
                detail: None,
            })
            .await;
        let server = GatewayServer::new(scheduler, 0).unwrap();
        assert_eq!(server.handle_verify_api().await.status(), expected);
    }
}

#[tokio::test]
async fn verification_route_is_not_taken_from_a_concurrent_traffic_record() {
    isolate!(verification_route_is_not_taken_from_a_concurrent_traffic_record);
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = release.clone();
    let mirror = fixture(move |_| {
        let gate = gate.clone();
        let stream = futures_util::stream::once(async move {
            gate.notified().await;
            Ok::<_, std::io::Error>(Frame::data(Bytes::from_static(b"Hello World!")))
        });
        Response::new(StreamBody::new(stream).boxed())
    })
    .await;
    let cap = Capability::GithubRaw;
    let scheduler = scheduler(vec![MirrorNode::new("mirror", &mirror.url, "test", [cap])]);
    scheduler
        .apply_probe_outcome(&ProbeOutcome {
            node_id: "mirror".into(),
            capability: cap,
            ok: true,
            latency_ms: 10,
            throughput_bps: None,
            status_code: Some(200),
            reason: None,
            detail: None,
        })
        .await;
    let server = Arc::new(GatewayServer::new(scheduler, 0).unwrap());
    let verifying = server.clone();
    let task = tokio::spawn(async move { verifying.handle_verify_api().await });
    tokio::time::timeout(Duration::from_secs(3), async {
        while server.traffic.recent(1).await.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    server
        .traffic
        .push(
            "GET",
            "/another-request",
            "another-route",
            false,
            200,
            "concurrent",
        )
        .await;
    release.notify_one();
    let response = task.await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(result["verification"]["via"], "mirror");
}
