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
    // O1：源站 503 只回退本次，不冷却直连——第二次公开请求仍会先试直连，再回退镜像。
    assert_eq!(direct_hits.load(Ordering::SeqCst), 2);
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
    assert_eq!(
        direct_hits.load(Ordering::SeqCst),
        3,
        "a credentialed request goes direct once and is never replayed on a mirror"
    );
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

/// 返回固定候选与固定实测结果的选路探针：选路测试不碰真实网络。
struct StaticProbe(std::net::IpAddr);

impl crate::core::github_ip::RouteProbe for StaticProbe {
    fn candidates<'a>(
        &'a self,
        _host: &'a str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Vec<(std::net::IpAddr, crate::core::github_ip::IpSource)>,
                > + Send
                + 'a,
        >,
    > {
        let ip = self.0;
        Box::pin(async move { vec![(ip, crate::core::github_ip::IpSource::Seed)] })
    }

    fn measure<'a>(
        &'a self,
        _host: &'a str,
        ip: std::net::IpAddr,
        source: crate::core::github_ip::IpSource,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Option<crate::core::github_ip::Pin>> + Send + 'a>,
    > {
        Box::pin(async move {
            Some(crate::core::github_ip::Pin {
                ip,
                source,
                connect_ms: 20,
                first_byte_ms: 60,
                throughput_bps: None,
                measured_at: std::time::Instant::now(),
            })
        })
    }

    fn measure_deep<'a>(
        &'a self,
        _host: &'a str,
        base: &'a crate::core::github_ip::Pin,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Option<crate::core::github_ip::Pin>> + Send + 'a>,
    > {
        let base = base.clone();
        Box::pin(async move {
            Some(crate::core::github_ip::Pin {
                throughput_bps: Some(4 * 1024 * 1024),
                measured_at: std::time::Instant::now(),
                ..base
            })
        })
    }
}

/// F1：直连优先判定为「够快」时，流量记录的 DIRECT 行也必须带上选路命中的 IP。
#[tokio::test]
async fn direct_fast_enough_record_carries_routed_ip() {
    use crate::core::{
        github_ip::IpRouter,
        model::{MirrorNode, ProbeOutcome},
        probe::Prober,
    };
    use crate::env::config::GithubIpRouting;

    let _ = crate::gateway::tls::crypto_provider().install_default();
    let ca = LocalCaBundle::generate().unwrap();
    let root_pem = ca.root_cert_pem.clone();
    let config = TlsCertCache::new(ca)
        .get_or_issue("raw.githubusercontent.com")
        .await
        .unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin_addr = listener.local_addr().unwrap();
    let origin = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let config = config.clone();
            tokio::spawn(async move {
                let Ok(tls) = TlsAcceptor::from(config).accept(socket).await else {
                    return;
                };
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(|_: Request<hyper::body::Incoming>| async {
                            Ok::<_, std::convert::Infallible>(Response::new(full_body(
                                Bytes::from_static(b"ok"),
                            )))
                        }),
                    )
                    .await;
            });
        }
    });

    let router = IpRouter::with_probe(
        GithubIpRouting::Always,
        Arc::new(StaticProbe("140.82.112.3".parse().unwrap())),
    );
    assert!(
        router
            .ensure_fresh("raw.githubusercontent.com")
            .await
            .is_some(),
        "pin must be measured before the request"
    );
    let cap = Capability::GithubRaw;
    let scheduler = Arc::new(Scheduler::new(
        vec![MirrorNode::new(
            "mirror",
            "http://127.0.0.1:9/",
            "test",
            [cap],
        )],
        Prober::new_with_router(Duration::from_secs(1), Some(router)).unwrap(),
    ));
    scheduler
        .record_direct_probes([ProbeOutcome {
            node_id: "DIRECT".into(),
            capability: cap,
            ok: true,
            latency_ms: 10,
            throughput_bps: Some(1024 * 1024),
            status_code: Some(200),
            reason: None,
            detail: None,
        }])
        .await;

    let source = Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(root_pem.as_bytes()).unwrap())
        .resolve("raw.githubusercontent.com", origin_addr)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let mut gateway = GatewayServer::new(scheduler.clone(), 0).unwrap();
    gateway.http_client = crate::core::network::ForwardingClient::for_tests(source);
    let response = gateway
        .route_and_forward_github(
            &Method::GET,
            "raw.githubusercontent.com",
            "/file",
            "https://raw.githubusercontent.com/file",
            &hyper::HeaderMap::new(),
            Bytes::new(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let all = gateway.traffic.recent(10).await;
    origin.abort();
    assert_eq!(all[0].note, "direct-fast-enough");
    assert_eq!(
        all[0].ip.as_deref(),
        Some("140.82.112.3"),
        "direct-preferred DIRECT rows must show the routed IP"
    );
}

/// O1：直连拿到源站 429 / 5xx 时说明链路是通的，只让本次请求回退镜像，
/// 不能把直连能力判成不可用——否则源站偶发一次 502，之后二十分钟都白绕镜像。
#[tokio::test]
async fn origin_5xx_falls_back_to_mirror_without_cooling_direct() {
    use crate::core::{
        github_ip::IpRouter,
        model::{MirrorNode, ProbeOutcome},
        probe::Prober,
    };
    use crate::env::config::GithubIpRouting;

    let _ = crate::gateway::tls::crypto_provider().install_default();
    let ca = LocalCaBundle::generate().unwrap();
    let root_pem = ca.root_cert_pem.clone();
    let config = TlsCertCache::new(ca)
        .get_or_issue("raw.githubusercontent.com")
        .await
        .unwrap();
    let origin_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin_addr = origin_listener.local_addr().unwrap();
    let origin = tokio::spawn(async move {
        while let Ok((socket, _)) = origin_listener.accept().await {
            let config = config.clone();
            tokio::spawn(async move {
                let Ok(tls) = TlsAcceptor::from(config).accept(socket).await else {
                    return;
                };
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(|_: Request<hyper::body::Incoming>| async {
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(StatusCode::SERVICE_UNAVAILABLE)
                                    .body(full_body(Bytes::new()))
                                    .unwrap(),
                            )
                        }),
                    )
                    .await;
            });
        }
    });

    // 镜像正常回 200：本次请求应该回退到镜像成功。
    let mirror_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mirror_base = format!("http://{}/", mirror_listener.local_addr().unwrap());
    let mirror = tokio::spawn(async move {
        while let Ok((stream, _)) = mirror_listener.accept().await {
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(|_: Request<hyper::body::Incoming>| async {
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .body(full_body(Bytes::from_static(b"mirrored")))
                                    .unwrap(),
                            )
                        }),
                    )
                    .await;
            });
        }
    });

    let cap = Capability::GithubRaw;
    let router = IpRouter::with_probe(
        GithubIpRouting::Always,
        Arc::new(StaticProbe("140.82.112.3".parse().unwrap())),
    );
    assert!(
        router
            .ensure_fresh("raw.githubusercontent.com")
            .await
            .is_some(),
        "pin must be measured before the request"
    );
    let scheduler = Arc::new(Scheduler::new(
        vec![MirrorNode::new("mirror", mirror_base, "test", [cap])],
        Prober::new_with_router(Duration::from_secs(1), Some(router)).unwrap(),
    ));
    let healthy = ProbeOutcome {
        node_id: "mirror".into(),
        capability: cap,
        ok: true,
        latency_ms: 10,
        throughput_bps: None,
        status_code: Some(200),
        reason: None,
        detail: None,
    };
    scheduler.apply_probe_outcome(&healthy).await;
    scheduler
        .record_direct_probes([ProbeOutcome {
            node_id: "DIRECT".into(),
            throughput_bps: Some(1024 * 1024),
            ..healthy
        }])
        .await;
    assert!(scheduler.should_prefer_direct_github(cap).await);

    let source = Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(root_pem.as_bytes()).unwrap())
        .resolve("raw.githubusercontent.com", origin_addr)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let mut gateway = GatewayServer::new(scheduler.clone(), 0).unwrap();
    gateway.http_client = crate::core::network::ForwardingClient::for_tests(source);
    let response = gateway
        .route_and_forward_github(
            &Method::GET,
            "raw.githubusercontent.com",
            "/file",
            "https://raw.githubusercontent.com/file",
            &hyper::HeaderMap::new(),
            Bytes::new(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let traffic = gateway.traffic.recent(10).await;
    origin.abort();
    mirror.abort();
    assert_eq!(
        &body[..],
        b"mirrored",
        "the request itself must fall back to the mirror"
    );
    assert_eq!(traffic[0].via, "mirror");
    assert!(
        scheduler.should_prefer_direct_github(cap).await,
        "an origin 5xx must not cool down direct forwarding"
    );
}

/// O1：源站错误 + 镜像也全灭时，报错要直说是源站状态码，别把用户引去查代理 / VPN。
#[tokio::test]
async fn origin_5xx_error_text_names_origin_status_and_keeps_direct_preferred() {
    use crate::core::{
        github_ip::IpRouter,
        model::{MirrorNode, ProbeOutcome},
        probe::Prober,
    };
    use crate::env::config::GithubIpRouting;

    let _ = crate::gateway::tls::crypto_provider().install_default();
    let ca = LocalCaBundle::generate().unwrap();
    let root_pem = ca.root_cert_pem.clone();
    let config = TlsCertCache::new(ca)
        .get_or_issue("raw.githubusercontent.com")
        .await
        .unwrap();
    let origin_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin_addr = origin_listener.local_addr().unwrap();
    let origin = tokio::spawn(async move {
        while let Ok((socket, _)) = origin_listener.accept().await {
            let config = config.clone();
            tokio::spawn(async move {
                let Ok(tls) = TlsAcceptor::from(config).accept(socket).await else {
                    return;
                };
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(|_: Request<hyper::body::Incoming>| async {
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(StatusCode::TOO_MANY_REQUESTS)
                                    .body(full_body(Bytes::new()))
                                    .unwrap(),
                            )
                        }),
                    )
                    .await;
            });
        }
    });

    // 镜像也一律 503：落到 direct-and-mirrors-failed 的报错分支。
    let mirror_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mirror_base = format!("http://{}/", mirror_listener.local_addr().unwrap());
    let mirror = tokio::spawn(async move {
        while let Ok((stream, _)) = mirror_listener.accept().await {
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(|_: Request<hyper::body::Incoming>| async {
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(StatusCode::SERVICE_UNAVAILABLE)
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
    let router = IpRouter::with_probe(
        GithubIpRouting::Always,
        Arc::new(StaticProbe("140.82.112.3".parse().unwrap())),
    );
    assert!(router
        .ensure_fresh("raw.githubusercontent.com")
        .await
        .is_some());
    let scheduler = Arc::new(Scheduler::new(
        vec![MirrorNode::new("mirror", mirror_base, "test", [cap])],
        Prober::new_with_router(Duration::from_secs(1), Some(router)).unwrap(),
    ));
    let healthy = ProbeOutcome {
        node_id: "mirror".into(),
        capability: cap,
        ok: true,
        latency_ms: 10,
        throughput_bps: None,
        status_code: Some(200),
        reason: None,
        detail: None,
    };
    scheduler.apply_probe_outcome(&healthy).await;
    scheduler
        .record_direct_probes([ProbeOutcome {
            node_id: "DIRECT".into(),
            throughput_bps: Some(1024 * 1024),
            ..healthy
        }])
        .await;

    let source = Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(root_pem.as_bytes()).unwrap())
        .resolve("raw.githubusercontent.com", origin_addr)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let mut gateway = GatewayServer::new(scheduler.clone(), 0).unwrap();
    gateway.http_client = crate::core::network::ForwardingClient::for_tests(source);
    let response = gateway
        .route_and_forward_github(
            &Method::GET,
            "raw.githubusercontent.com",
            "/file",
            "https://raw.githubusercontent.com/file",
            &hyper::HeaderMap::new(),
            Bytes::new(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let text = String::from_utf8_lossy(&response.into_body().collect().await.unwrap().to_bytes())
        .to_string();
    let traffic = gateway.traffic.recent(10).await;
    origin.abort();
    mirror.abort();
    assert!(
        text.starts_with("direct forward failed: GitHub 源站返回 HTTP 429"),
        "origin status must be readable, got: {text}"
    );
    assert!(
        !text.contains("网络层失败") && !text.contains("VPN"),
        "must not send the user chasing a proxy/VPN for an origin status, got: {text}"
    );
    assert_eq!(traffic[0].note, "direct-and-mirrors-failed");
    assert!(
        scheduler.should_prefer_direct_github(cap).await,
        "origin 429 must not cool down direct forwarding"
    );
}

/// F2：直连换 IP 重试后仍然失败时，报错必须说明「换了 IP」，
/// 并采用重试那一次的原因，而不是第一次失败时的旧原因。
#[tokio::test]
async fn direct_retry_exhausted_failure_reports_second_attempt() {
    use crate::core::{
        github_ip::IpRouter,
        model::{MirrorNode, ProbeOutcome},
        probe::Prober,
    };
    use crate::env::config::GithubIpRouting;
    use std::net::SocketAddr;

    // 死端口：连接被拒 → connect-err，属于选路可重试类别。
    let closed = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let dead_addr: SocketAddr = closed.local_addr().unwrap();
    drop(closed);

    // 镜像一律 503：try_forward 把 5xx 当失败，保证落到 direct-and-mirrors-failed。
    let mirror_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mirror_base = format!("http://{}/", mirror_listener.local_addr().unwrap());
    let mirror = tokio::spawn(async move {
        while let Ok((stream, _)) = mirror_listener.accept().await {
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(|_: Request<hyper::body::Incoming>| async {
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(StatusCode::SERVICE_UNAVAILABLE)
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
        vec![MirrorNode::new("mirror", mirror_base, "test", [cap])],
        Prober::new_with_router(
            Duration::from_secs(1),
            Some(IpRouter::with_probe(
                GithubIpRouting::Always,
                Arc::new(StaticProbe("140.82.112.3".parse().unwrap())),
            )),
        )
        .unwrap(),
    ));
    let healthy = ProbeOutcome {
        node_id: "mirror".into(),
        capability: cap,
        ok: true,
        latency_ms: 10,
        throughput_bps: None,
        status_code: Some(200),
        reason: None,
        detail: None,
    };
    scheduler.apply_probe_outcome(&healthy).await;
    scheduler
        .record_direct_probes([ProbeOutcome {
            node_id: "DIRECT".into(),
            ..healthy
        }])
        .await;

    let mut gateway = GatewayServer::new(scheduler.clone(), 0).unwrap();
    // 白名单域名解析到死端口：直连必然 connect-err，两次都失败。
    gateway.http_client = crate::core::network::ForwardingClient::for_tests(
        Client::builder()
            .no_proxy()
            .resolve("raw.githubusercontent.com", dead_addr)
            .build()
            .unwrap(),
    );
    let response = gateway
        .route_and_forward_github(
            &Method::GET,
            "raw.githubusercontent.com",
            "/file",
            "https://raw.githubusercontent.com/file",
            &hyper::HeaderMap::new(),
            Bytes::new(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let text = String::from_utf8_lossy(&response.into_body().collect().await.unwrap().to_bytes())
        .to_string();
    assert!(
        text.starts_with("direct forward failed（已换 IP 重试）"),
        "a failed reroute must say it switched IP, got: {text}"
    );
    let all = gateway.traffic.recent(10).await;
    mirror.abort();
    assert_eq!(all[0].note, "direct-and-mirrors-failed");
    assert_eq!(all[0].status, 502);
}

/// 换不到别的 IP 时不能谎称换过：文案要如实写「未能换到其他 IP」。
#[tokio::test]
async fn direct_retry_without_a_new_ip_says_so() {
    use crate::core::{github_ip::IpRouter, probe::Prober};
    use crate::env::config::GithubIpRouting;
    use std::net::SocketAddr;

    let closed = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let dead_addr: SocketAddr = closed.local_addr().unwrap();
    drop(closed);

    // 探针只认一个 IP，且已 pin 的也是它：重测后仍落在同一地址。
    let router = IpRouter::with_probe(
        GithubIpRouting::Always,
        Arc::new(StaticProbe("140.82.112.3".parse().unwrap())),
    );
    let scheduler = Arc::new(Scheduler::new(
        vec![],
        Prober::new_with_router(Duration::from_secs(1), Some(router)).unwrap(),
    ));
    // 先种好 pin：重测后最优地址与它相同，才算「没换到别的 IP」。
    scheduler
        .ip_router()
        .expect("router is attached")
        .ensure_fresh("raw.githubusercontent.com")
        .await
        .expect("a pin must be measured before the request");
    let mut gateway = GatewayServer::new(scheduler, 0).unwrap();
    gateway.http_client = crate::core::network::ForwardingClient::for_tests(
        Client::builder()
            .no_proxy()
            .resolve("raw.githubusercontent.com", dead_addr)
            .build()
            .unwrap(),
    );
    let response = gateway
        .forward_raw(
            &Method::GET,
            "https://raw.githubusercontent.com/file",
            &hyper::HeaderMap::new(),
            DirectBody::Empty,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let text = String::from_utf8_lossy(&response.into_body().collect().await.unwrap().to_bytes())
        .to_string();
    assert!(
        text.starts_with("direct forward failed（已重试，未能换到其他 IP）"),
        "no new ip must be reported honestly, got: {text}"
    );
}

/// 「重测选路」的目标列表：有 pin 就重测它们，已启用但一个都没有时按白名单全量测。
#[test]
fn refresh_targets_cover_the_whole_whitelist_when_nothing_is_pinned() {
    let pins = vec![crate::core::github_ip::PinView {
        host: "github.com".into(),
        ip: "140.82.112.3".into(),
        source: "seed",
        connect_ms: 10,
        first_byte_ms: 40,
        throughput_bps: None,
        age_secs: 1,
        stale: false,
    }];
    assert_eq!(
        GatewayServer::refresh_targets(&pins, true),
        Some(vec!["github.com".to_string()])
    );
    let all = GatewayServer::refresh_targets(&[], true).expect("engaged with no pin must retest");
    assert_eq!(
        all.len(),
        crate::gateway::github::GITHUB_WHITELIST_HOSTS.len()
    );
    assert_eq!(
        GatewayServer::refresh_targets(&[], false),
        None,
        "idle routing must not be turned on by the button"
    );
}
