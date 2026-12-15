use super::*;
#[tokio::test]
async fn mirror_4xx_retries_and_strips_connection_extensions() {
    use crate::core::{
        model::{MirrorNode, ProbeOutcome},
        probe::Prober,
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fixture = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(|request: Request<hyper::body::Incoming>| async move {
                            assert!(!request.headers().contains_key("x-hop-secret"));
                            let status = if request.uri().path().starts_with("/bad/") {
                                // 403 should trigger failover; a 404 cache miss should
                                // also try another source, without cooling the whole node.
                                StatusCode::FORBIDDEN
                            } else {
                                StatusCode::OK
                            };
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(status)
                                    .body(full_body(Bytes::new()))
                                    .unwrap(),
                            )
                        }),
                    )
                    .await;
            });
        }
    });
    let cap = Capability::GithubRaw;
    let scheduler = Arc::new(Scheduler::new(
        vec![
            MirrorNode::new("bad", format!("{base}/bad"), "a", [cap]),
            MirrorNode::new("good", format!("{base}/good"), "b", [cap]),
        ],
        Prober::new(Duration::from_secs(1)).unwrap(),
    ));
    for (id, ms) in [("bad", 50), ("good", 100)] {
        scheduler
            .apply_probe_outcome(&ProbeOutcome {
                node_id: id.into(),
                capability: cap,
                ok: true,
                latency_ms: ms,
                throughput_bps: None,
                status_code: Some(200),
                reason: None,
                detail: None,
            })
            .await;
    }
    let gateway = GatewayServer::new(scheduler.clone(), 0).unwrap();
    let mut headers = hyper::HeaderMap::new();
    headers.insert("connection", "x-hop-secret".parse().unwrap());
    headers.insert("x-hop-secret", "secret".parse().unwrap());
    let response = gateway
        .route_and_forward_github(
            &Method::GET,
            "raw.githubusercontent.com",
            "/a",
            "https://raw.githubusercontent.com/a",
            &headers,
            Bytes::new(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(scheduler.select_candidates(cap, 2).await[0].node.id, "good");
    fixture.abort();
}

#[tokio::test]
async fn regression_mirror_cache_miss_tries_other_healthy_nodes() {
    if crate::test_support::process::isolated(concat!(
        module_path!(),
        "::regression_mirror_cache_miss_tries_other_healthy_nodes"
    )) {
        return;
    }
    use crate::core::{
        model::{MirrorNode, ProbeOutcome},
        probe::Prober,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let available_hits = Arc::new(AtomicUsize::new(0));
    let origin_hits = Arc::new(AtomicUsize::new(0));
    let observed = (available_hits.clone(), origin_hits.clone());
    let fixture = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let observed = observed.clone();
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(move |request: Request<hyper::body::Incoming>| {
                            let status = if request.uri().path().starts_with("/missing/") {
                                StatusCode::NOT_FOUND
                            } else if request.uri().path().starts_with("/available/") {
                                observed.0.fetch_add(1, Ordering::SeqCst);
                                StatusCode::OK
                            } else {
                                observed.1.fetch_add(1, Ordering::SeqCst);
                                StatusCode::NOT_FOUND
                            };
                            async move {
                                Ok::<_, std::convert::Infallible>(
                                    Response::builder()
                                        .status(status)
                                        .body(full_body(Bytes::new()))
                                        .unwrap(),
                                )
                            }
                        }),
                    )
                    .await;
            });
        }
    });
    let cap = Capability::GithubRaw;
    let scheduler = Arc::new(Scheduler::new(
        vec![
            MirrorNode::new("missing", format!("{base}/missing"), "a", [cap]),
            MirrorNode::new("available", format!("{base}/available"), "b", [cap]),
        ],
        Prober::new(Duration::from_secs(1)).unwrap(),
    ));
    for (node_id, latency_ms) in [("missing", 40), ("available", 80)] {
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
    let gateway = GatewayServer::new(scheduler.clone(), 0).unwrap();
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        gateway.route_and_forward_github(
            &Method::GET,
            "raw.githubusercontent.com",
            "/missing",
            &format!("{base}/origin"),
            &hyper::HeaderMap::new(),
            Bytes::new(),
        ),
    )
    .await
    .expect("mirror failover fixture must not hang");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a mirror cache miss must not hide an asset available on another healthy mirror"
    );
    assert_eq!(available_hits.load(Ordering::SeqCst), 1);
    assert_eq!(origin_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        scheduler.select_candidates(cap, 2).await[0].node.id,
        "missing",
        "a 404 response must not put a healthy mirror into cooldown"
    );
    fixture.abort();
}

#[tokio::test]
async fn preferred_direct_failure_retries_only_public_requests_on_mirror() {
    use crate::core::{
        model::{MirrorNode, ProbeOutcome},
        probe::Prober,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let direct_hits = Arc::new(AtomicUsize::new(0));
    let mirror_hits = Arc::new(AtomicUsize::new(0));
    let hits = (direct_hits.clone(), mirror_hits.clone());
    let mock = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (direct, mirror) = hits.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let status = if req.uri().path().starts_with("/mirror/") {
                        mirror.fetch_add(1, Ordering::SeqCst);
                        StatusCode::OK
                    } else {
                        direct.fetch_add(1, Ordering::SeqCst);
                        StatusCode::SERVICE_UNAVAILABLE
                    };
                    async move {
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(status)
                                .body(full_body(Bytes::new()))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    let cap = Capability::GithubRaw;
    let probe = ProbeOutcome {
        node_id: "mock".into(),
        capability: cap,
        ok: true,
        latency_ms: 10,
        throughput_bps: None,
        status_code: Some(200),
        reason: None,
        detail: None,
    };
    let node = MirrorNode::new("mock", format!("{origin}/mirror/"), "mock", [cap]);
    let scheduler = Arc::new(Scheduler::new(
        vec![node],
        Prober::new(Duration::from_secs(1)).unwrap(),
    ));
    scheduler.record_direct_probes([probe.clone()]).await;
    scheduler.apply_probe_outcome(&probe).await;
    let mut gateway = GatewayServer::new(scheduler.clone(), 0).unwrap();
    gateway.http_client = crate::core::network::ForwardingClient::for_tests(
        Client::builder().no_proxy().build().unwrap(),
    );
    let target = format!("{origin}/file");
    let mut headers = hyper::HeaderMap::new();
    for _ in 0..2 {
        let response = gateway
            .route_and_forward_github(
                &Method::GET,
                "raw.githubusercontent.com",
                "/file",
                &target,
                &headers,
                Bytes::new(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    assert_eq!(direct_hits.load(Ordering::SeqCst), 1);
    assert_eq!(mirror_hits.load(Ordering::SeqCst), 2);
    headers.insert(
        hyper::header::AUTHORIZATION,
        HeaderValue::from_static("test"),
    );
    let response = gateway
        .route_and_forward_github(
            &Method::GET,
            "raw.githubusercontent.com",
            "/file",
            &target,
            &headers,
            Bytes::new(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(direct_hits.load(Ordering::SeqCst), 2);
    assert_eq!(mirror_hits.load(Ordering::SeqCst), 2);
    mock.abort();
}

#[tokio::test]
async fn large_git_body_streams_to_origin_in_full() {
    let origin = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}/upload", origin.local_addr().unwrap());
    let fixture = tokio::spawn(async move {
        let (io, _) = origin.accept().await.unwrap();
        http1::Builder::new()
            .keep_alive(false)
            .serve_connection(
                TokioIo::new(io),
                service_fn(|request: Request<hyper::body::Incoming>| async move {
                    let mut bytes = 0usize;
                    let mut body = request.into_body();
                    while let Some(frame) = body.frame().await {
                        if let Ok(chunk) = frame.unwrap().into_data() {
                            bytes += chunk.len();
                        }
                    }
                    Ok::<_, std::convert::Infallible>(Response::new(full_body(Bytes::from(
                        bytes.to_string(),
                    ))))
                }),
            )
            .await
            .unwrap();
    });
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let scheduler = Scheduler::new(
        vec![],
        crate::core::probe::Prober::new(Duration::from_secs(1)).unwrap(),
    );
    let mut server = GatewayServer::new(Arc::new(scheduler), 0)
        .unwrap()
        .with_public_git_repositories(["o/r".into()]);
    let client = Client::builder().no_proxy().build().unwrap();
    server.http_client = crate::core::network::ForwardingClient::for_tests(client.clone());
    let proxy = tokio::spawn(async move {
        let (io, _) = listener.accept().await.unwrap();
        let server = &server;
        let url = &url;
        http1::Builder::new()
            .keep_alive(false)
            .serve_connection(
                TokioIo::new(io),
                service_fn(move |request: Request<hyper::body::Incoming>| async move {
                    let (parts, body) = request.into_parts();
                    Ok::<_, std::convert::Infallible>(
                        server
                            .forward_incoming(
                                &parts.method,
                                "github.com",
                                "/o/r/git-upload-pack",
                                url,
                                &parts.headers,
                                body,
                            )
                            .await,
                    )
                }),
            )
            .await
            .unwrap();
        assert_eq!(server.traffic.recent(1).await[0].note, "streaming-direct");
    });
    let size = 16 * 1024 * 1024 + 1;
    let received = client
        .post(format!("http://{address}/upload"))
        .body(vec![0; size])
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(received, size.to_string());
    fixture.await.unwrap();
    proxy.await.unwrap();
}

#[test]
fn test_parse_host_and_path_normal() {
    assert_eq!(
        parse_host_and_path("https://github.com/a/b/releases/download/v1/x.zip"),
        Some((
            "github.com".to_string(),
            "/a/b/releases/download/v1/x.zip".to_string()
        ))
    );
    // 带查询参数必须完整保留
    assert_eq!(
        parse_host_and_path("https://github.com/o/r.git/info/refs?service=git-upload-pack"),
        Some((
            "github.com".to_string(),
            "/o/r.git/info/refs?service=git-upload-pack".to_string()
        ))
    );
}

#[test]
fn test_parse_host_and_path_rejects_invalid() {
    // 非 https 必须拒绝
    assert_eq!(parse_host_and_path("http://github.com/a/b"), None);
    // 缺少路径分隔符必须拒绝
    assert_eq!(parse_host_and_path("https://github.com"), None);
    // 完全非法输入
    assert_eq!(parse_host_and_path("not-a-url"), None);
    assert_eq!(parse_host_and_path(""), None);
}

#[test]
fn test_stream_and_full_body_constructors() {
    // 构造器必须能正常生成响应体（含空体）
    let b1 = full_body(Bytes::from_static(b"hello"));
    let b2 = full_body(Bytes::new());
    // 只要不 panic 即通过；额外确认类型可被 Response 使用
    let resp = Response::builder().status(200).body(b1).unwrap();
    assert_eq!(resp.status(), 200);
    drop(resp);
    drop(b2);
}

#[test]
fn api_token_is_32_hex_chars_and_random_per_call() {
    let token = generate_api_token();
    assert_eq!(token.len(), 32, "16 字节应编码成 32 个十六进制字符");
    // 断言消息里不要带 token 本身：带凭据的 panic 文案会被 code scanning
    // 判成 rust/cleartext-logging
    assert!(
        token
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "token 必须是小写十六进制"
    );
    assert!(token.bytes().any(|b| b != b'0'), "token 不应是全零");
    assert_ne!(token, generate_api_token(), "两次生成不应相同");
}
