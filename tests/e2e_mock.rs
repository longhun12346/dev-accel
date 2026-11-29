use bytes::Bytes;
use dev_accel::core::model::{Capability, MirrorNode, ProbeOutcome};
use dev_accel::core::probe::Prober;
use dev_accel::core::scheduler::Scheduler;
use dev_accel::gateway::server::GatewayServer;
use http_body_util::Full;
use hyper::header::{AUTHORIZATION, CONTENT_RANGE, CONTENT_TYPE, LOCATION, WWW_AUTHENTICATE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::net::TcpListener as StdTcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

fn pick_free_port() -> u16 {
    StdTcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn spawn_mock_http<F>(handler: F) -> (u16, tokio::task::JoinHandle<()>)
where
    F: Fn(Request<hyper::body::Incoming>) -> Response<Full<Bytes>> + Send + Sync + 'static,
{
    let port = pick_free_port();
    let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let handler = Arc::new(handler);

    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let io = TokioIo::new(stream);
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let svc = service_fn(move |req| {
                    let h = Arc::clone(&h);
                    async move { Ok::<_, std::convert::Infallible>(h(req)) }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    (port, task)
}

async fn wait_health(client: &reqwest::Client, port: u16) {
    let url = format!("http://127.0.0.1:{port}/health");
    for _ in 0..30 {
        if client.get(&url).send().await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("gateway on port {port} did not become healthy");
}

/// E2E 1: GitHub 镜像容灾切换（节点 A 返回 429 -> 自动切节点 B 返回 200 & 节点 A 进入冷却）
/// + Range 206 断点续传透传验证
#[tokio::test]
async fn e2e_github_failover_cooldown_and_range_streaming() {
    let hits_a = Arc::new(AtomicUsize::new(0));
    let hits_b = Arc::new(AtomicUsize::new(0));

    // Mock 节点 A：始终返回 429 限流
    let hits_a_c = Arc::clone(&hits_a);
    let (port_a, task_a) = spawn_mock_http(move |_req| {
        hits_a_c.fetch_add(1, Ordering::SeqCst);
        Response::builder()
            .status(StatusCode::TOO_MANY_REQUESTS)
            .body(Full::new(Bytes::from_static(b"rate limited")))
            .unwrap()
    })
    .await;

    // Mock 节点 B：支持 Range 206 与正常 200 下载
    let hits_b_c = Arc::clone(&hits_b);
    let (port_b, task_b) = spawn_mock_http(move |req| {
        hits_b_c.fetch_add(1, Ordering::SeqCst);
        if req.headers().contains_key(hyper::header::RANGE) {
            Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header(CONTENT_RANGE, "bytes 0-9/100")
                .header(CONTENT_TYPE, "application/octet-stream")
                .body(Full::new(Bytes::from_static(b"0123456789")))
                .unwrap()
        } else {
            Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/octet-stream")
                .body(Full::new(Bytes::from_static(b"full-release-binary-payload")))
                .unwrap()
        }
    })
    .await;

    let nodes = vec![
        MirrorNode::new(
            "mock-a",
            format!("http://127.0.0.1:{port_a}/"),
            "grp-a",
            [Capability::GithubRelease],
        ),
        MirrorNode::new(
            "mock-b",
            format!("http://127.0.0.1:{port_b}/"),
            "grp-b",
            [Capability::GithubRelease],
        ),
    ];
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(nodes, prober));

    // 注入探活评分：mock-a 延迟更低（100ms）排第一，mock-b 排第二（200ms）
    scheduler
        .apply_probe_outcome(&ProbeOutcome {
            node_id: "mock-a".into(),
            capability: Capability::GithubRelease,
            ok: true,
            latency_ms: 100,
            throughput_bps: Some(500_000),
            status_code: Some(200),
            reason: None,
        })
        .await;
    scheduler
        .apply_probe_outcome(&ProbeOutcome {
            node_id: "mock-b".into(),
            capability: Capability::GithubRelease,
            ok: true,
            latency_ms: 200,
            throughput_bps: Some(400_000),
            status_code: Some(200),
            reason: None,
        })
        .await;

    let gw_port = pick_free_port();
    let server = Arc::new(GatewayServer::new(Arc::clone(&scheduler), gw_port).unwrap());
    let gw_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run().await;
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    wait_health(&client, gw_port).await;

    // 1. 发起普通 Release 下载：应先打 mock-a (429) -> 自动容灾切到 mock-b (200)
    let target = "https://github.com/cli/cli/releases/download/v2.40.0/gh.zip";
    let resp = client
        .get(format!("http://127.0.0.1:{gw_port}/gh/{target}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), "full-release-binary-payload");
    assert_eq!(hits_a.load(Ordering::SeqCst), 1);
    assert_eq!(hits_b.load(Ordering::SeqCst), 1);

    // 2. 再次发起带 Range 请求：mock-a 已进入冷却，应直接命中 mock-b 且透传 206
    let resp2 = client
        .get(format!("http://127.0.0.1:{gw_port}/gh/{target}"))
        .header("Range", "bytes=0-9")
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), 206);
    assert_eq!(
        resp2.headers().get("content-range").unwrap().to_str().unwrap(),
        "bytes 0-9/100"
    );
    assert_eq!(resp2.text().await.unwrap(), "0123456789");
    assert_eq!(hits_a.load(Ordering::SeqCst), 1, "mock-a should remain in cooldown");
    assert_eq!(hits_b.load(Ordering::SeqCst), 2);

    gw_task.abort();
    task_a.abort();
    task_b.abort();
}

/// E2E 2: Docker Registry v2 完整协议链路（401 -> 换取 Bearer Token -> Blob 302 跳转对象存储时必须剥离 Authorization）
#[tokio::test]
async fn e2e_docker_registry_token_and_blob_redirect_strip_auth() {
    // Mock 对象存储（OSS/S3）：如果携带 Authorization 头则直接返回 403！
    let (oss_port, oss_task) = spawn_mock_http(move |req| {
        if req.headers().contains_key(AUTHORIZATION) {
            return Response::builder()
                .status(StatusCode::FORBIDDEN)
                .body(Full::new(Bytes::from_static(b"Authorization header forbidden on presigned URL")))
                .unwrap();
        }
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(Full::new(Bytes::from_static(b"docker-layer-blob-bytes")))
            .unwrap()
    })
    .await;

    // Mock Token 认证服务
    let (auth_port, auth_task) = spawn_mock_http(move |_req| {
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from_static(
                br#"{"token":"mock-bearer-tok","expires_in":300}"#,
            )))
            .unwrap()
    })
    .await;

    // Mock Docker Mirror 上游：无 Token 返回 401，带正确 Token 返回 302 指向 Mock OSS
    let (reg_port, reg_task) = spawn_mock_http(move |req| {
        let auth = req
            .headers()
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        if auth != Some("Bearer mock-bearer-tok") {
            return Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .header(
                    WWW_AUTHENTICATE,
                    format!(
                        "Bearer realm=\"http://127.0.0.1:{auth_port}/token\",service=\"mock-reg\""
                    ),
                )
                .body(Full::new(Bytes::new()))
                .unwrap();
        }
        Response::builder()
            .status(StatusCode::FOUND)
            .header(LOCATION, format!("http://127.0.0.1:{oss_port}/blob/sha256:123"))
            .body(Full::new(Bytes::new()))
            .unwrap()
    })
    .await;

    let nodes = vec![MirrorNode::new(
        "mock-docker",
        format!("http://127.0.0.1:{reg_port}"),
        "grp-docker",
        [Capability::DockerRegistry],
    )];
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(nodes, prober));
    scheduler
        .apply_probe_outcome(&ProbeOutcome {
            node_id: "mock-docker".into(),
            capability: Capability::DockerRegistry,
            ok: true,
            latency_ms: 50,
            throughput_bps: None,
            status_code: Some(200),
            reason: None,
        })
        .await;

    let gw_port = pick_free_port();
    let server = Arc::new(GatewayServer::new(scheduler, gw_port).unwrap());
    let gw_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run().await;
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    wait_health(&client, gw_port).await;

    let resp = client
        .get(format!(
            "http://127.0.0.1:{gw_port}/v2/library/hello-world/blobs/sha256:123"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), "docker-layer-blob-bytes");

    gw_task.abort();
    reg_task.abort();
    auth_task.abort();
    oss_task.abort();
}

/// E2E 3: 安全红线验证——携带敏感凭证或 git-receive-pack(push) 绝不发往公共加速站
#[tokio::test]
async fn e2e_sensitive_auth_never_leaks_to_public_mirror() {
    let mirror_hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&mirror_hits);
    let (mirror_port, mirror_task) = spawn_mock_http(move |_req| {
        hits_c.fetch_add(1, Ordering::SeqCst);
        Response::builder()
            .status(StatusCode::OK)
            .body(Full::new(Bytes::from_static(b"SHOULD_NOT_BE_CALLED")))
            .unwrap()
    })
    .await;

    let nodes = vec![MirrorNode::new(
        "mock-gh",
        format!("http://127.0.0.1:{mirror_port}/"),
        "grp-gh",
        [Capability::GithubRelease, Capability::GitClone],
    )];
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(nodes, prober));
    for cap in [Capability::GithubRelease, Capability::GitClone] {
        scheduler
            .apply_probe_outcome(&ProbeOutcome {
                node_id: "mock-gh".into(),
                capability: cap,
                ok: true,
                latency_ms: 50,
                throughput_bps: None,
                status_code: Some(200),
                reason: None,
            })
            .await;
    }

    let gw_port = pick_free_port();
    let server = Arc::new(GatewayServer::new(scheduler, gw_port).unwrap());
    let gw_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run().await;
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    wait_health(&client, gw_port).await;

    // 携带 Authorization 请求私有资源（直连可能失败或 401/404，但绝不能命中 mock-gh）
    let _ = client
        .get(format!(
            "http://127.0.0.1:{gw_port}/gh/https://github.com/org/private/releases/download/v1/secret.zip"
        ))
        .header("Authorization", "Bearer ghp_secret_token")
        .send()
        .await;

    assert_eq!(
        mirror_hits.load(Ordering::SeqCst),
        0,
        "public mirror MUST NOT receive requests with Authorization header"
    );

    gw_task.abort();
    mirror_task.abort();
}

/// E2E 4: 探活器防“假阳性 200”验证（48B 静态页 / 无效 Git refs / 无效 Docker JSON 必须判失败）
#[tokio::test]
async fn e2e_prober_rejects_fake_200_and_invalid_payloads() {
    let (fake_port, fake_task) = spawn_mock_http(move |_req| {
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "text/html")
            .body(Full::new(Bytes::from_static(
                b"<html>blocked or static landing page 48B</html>",
            )))
            .unwrap()
    })
    .await;

    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let fake_gh = MirrorNode::new(
        "fake-gh",
        format!("http://127.0.0.1:{fake_port}/"),
        "fake",
        [Capability::GithubRelease, Capability::GithubRaw, Capability::GitClone],
    );
    let fake_dk = MirrorNode::new(
        "fake-dk",
        format!("http://127.0.0.1:{fake_port}"),
        "fake",
        [Capability::DockerRegistry],
    );

    let r_rel = prober.probe(&fake_gh, Capability::GithubRelease).await;
    assert!(!r_rel.ok);
    assert!(r_rel.reason.as_deref().unwrap_or("").starts_with("fake-200"));

    let r_raw = prober.probe(&fake_gh, Capability::GithubRaw).await;
    assert!(!r_raw.ok);
    assert!(r_raw.reason.as_deref().unwrap_or("").starts_with("fake-200"));

    let r_git = prober.probe(&fake_gh, Capability::GitClone).await;
    assert!(!r_git.ok);
    assert_eq!(r_git.reason.as_deref(), Some("invalid-git-refs"));

    let r_dk = prober.probe(&fake_dk, Capability::DockerRegistry).await;
    assert!(!r_dk.ok);
    assert_eq!(r_dk.reason.as_deref(), Some("invalid-manifest-json"));

    fake_task.abort();
}

/// E2E 5: HTTPS CONNECT 非白名单域名纯 TCP 透传验证（绝不做 MITM）
#[tokio::test]
async fn e2e_connect_non_whitelist_tcp_passthrough() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // 启动一个本地 TCP Echo 服务模拟非白名单目标
    let echo_port = pick_free_port();
    let echo_listener = TcpListener::bind(("127.0.0.1", echo_port)).await.unwrap();
    let echo_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = echo_listener.accept().await {
            let mut buf = [0u8; 64];
            if let Ok(n) = sock.read(&mut buf).await {
                let _ = sock.write_all(&buf[..n]).await;
            }
        }
    });

    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(vec![], prober));
    let gw_port = pick_free_port();
    let server = Arc::new(GatewayServer::new(scheduler, gw_port).unwrap());
    let gw_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run().await;
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    wait_health(&client, gw_port).await;

    // 向网关发起 CONNECT 127.0.0.1:<echo_port>
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", gw_port))
        .await
        .unwrap();
    let req = format!(
        "CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();

    let mut hdr_buf = [0u8; 256];
    let n = stream.read(&mut hdr_buf).await.unwrap();
    let hdr_str = String::from_utf8_lossy(&hdr_buf[..n]);
    assert!(hdr_str.contains("200"), "expected 200 OK for CONNECT, got: {hdr_str}");

    // 隧道建立后发送明文负载，应原样回显（证明未进行 TLS MITM）
    stream.write_all(b"ping-passthrough").await.unwrap();
    let mut echo_buf = [0u8; 32];
    let m = stream.read(&mut echo_buf).await.unwrap();
    assert_eq!(&echo_buf[..m], b"ping-passthrough");

    gw_task.abort();
    echo_task.abort();
}

/// E2E 6: 转发必须保留 Content-Encoding 与 Cache-Control（否则浏览器拿 gzip 字节当 HTML 解析会全乱码）
#[tokio::test]
async fn e2e_forward_preserves_content_encoding() {
    let (mirror_port, mirror_task) = spawn_mock_http(move |_req| {
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "text/html; charset=utf-8")
            .header("Content-Encoding", "gzip")
            .header("Cache-Control", "max-age=60")
            .body(Full::new(Bytes::from_static(b"\x1f\x8b\x08\x00fake-gzip")))
            .unwrap()
    })
    .await;

    let nodes = vec![MirrorNode::new(
        "mock-gh",
        format!("http://127.0.0.1:{mirror_port}/"),
        "grp-gh",
        [Capability::GithubRaw],
    )];
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(nodes, prober));
    scheduler
        .apply_probe_outcome(&ProbeOutcome {
            node_id: "mock-gh".into(),
            capability: Capability::GithubRaw,
            ok: true,
            latency_ms: 30,
            throughput_bps: None,
            status_code: Some(200),
            reason: None,
        })
        .await;

    let gw_port = pick_free_port();
    let server = Arc::new(GatewayServer::new(scheduler, gw_port).unwrap());
    let gw_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run().await;
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    wait_health(&client, gw_port).await;

    let resp = client
        .get(format!(
            "http://127.0.0.1:{gw_port}/gh/https://raw.githubusercontent.com/octocat/Hello-World/master/README"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("content-encoding")
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "Content-Encoding must be preserved, otherwise browsers render gzip bytes as garbled HTML"
    );
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("max-age=60")
    );

    gw_task.abort();
    mirror_task.abort();
}

/// E2E 7: 断点续传与下载语义响应头必须完整透传（Content-Range / Accept-Ranges / Content-Disposition）
#[tokio::test]
async fn e2e_forward_preserves_download_semantics() {
    let (mirror_port, mirror_task) = spawn_mock_http(move |_req| {
        Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_RANGE, "bytes 0-1023/1048576")
            .header("Accept-Ranges", "bytes")
            .header("Content-Disposition", "attachment; filename=\"gh.zip\"")
            .body(Full::new(Bytes::from(vec![b'x'; 1024])))
            .unwrap()
    })
    .await;

    let nodes = vec![MirrorNode::new(
        "mock-rel",
        format!("http://127.0.0.1:{mirror_port}/"),
        "grp-rel",
        [Capability::GithubRelease],
    )];
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(nodes, prober));
    for cap in [Capability::GithubRelease, Capability::GithubRaw] {
        scheduler
            .apply_probe_outcome(&ProbeOutcome {
                node_id: "mock-rel".into(),
                capability: cap,
                ok: true,
                latency_ms: 40,
                throughput_bps: Some(1_000_000),
                status_code: Some(200),
                reason: None,
            })
            .await;
    }

    let gw_port = pick_free_port();
    let server = Arc::new(GatewayServer::new(scheduler, gw_port).unwrap());
    let gw_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run().await;
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    wait_health(&client, gw_port).await;

    let resp = client
        .get(format!(
            "http://127.0.0.1:{gw_port}/gh/https://github.com/cli/cli/releases/download/v2.40.0/gh.zip"
        ))
        .header("Range", "bytes=0-1023")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 206);
    assert_eq!(
        resp.headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok()),
        Some("bytes 0-1023/1048576"),
        "Content-Range must be preserved for resumable downloads"
    );
    assert_eq!(
        resp.headers()
            .get("accept-ranges")
            .and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    assert!(
        resp.headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .contains("gh.zip"),
        "Content-Disposition must be preserved for correct filename"
    );
    assert_eq!(resp.bytes().await.unwrap().len(), 1024);

    gw_task.abort();
    mirror_task.abort();
}

/// E2E 8: 全节点失败时必须回退直连，且失败节点进入冷却
#[tokio::test]
async fn e2e_all_mirrors_failed_falls_back_and_logs() {
    let (mirror_port, mirror_task) = spawn_mock_http(move |_req| {
        Response::builder()
            .status(StatusCode::SERVICE_UNAVAILABLE)
            .body(Full::new(Bytes::from_static(b"upstream down")))
            .unwrap()
    })
    .await;

    let nodes = vec![MirrorNode::new(
        "mock-dead",
        format!("http://127.0.0.1:{mirror_port}/"),
        "grp-dead",
        [Capability::GithubRaw],
    )];
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(nodes, prober));
    scheduler
        .apply_probe_outcome(&ProbeOutcome {
            node_id: "mock-dead".into(),
            capability: Capability::GithubRaw,
            ok: true,
            latency_ms: 20,
            throughput_bps: None,
            status_code: Some(200),
            reason: None,
        })
        .await;

    let gw_port = pick_free_port();
    let server = Arc::new(GatewayServer::new(scheduler, gw_port).unwrap());
    let gw_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run().await;
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    wait_health(&client, gw_port).await;

    // 先命中 mock-dead（503）后回退直连真实 raw.githubusercontent.com
    let resp = client
        .get(format!(
            "http://127.0.0.1:{gw_port}/gh/https://raw.githubusercontent.com/octocat/Hello-World/master/README"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "should fall back to direct and still succeed"
    );

    // 失败节点必须已进入冷却
    let st: serde_json::Value = client
        .get(format!("http://127.0.0.1:{gw_port}/api/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dead_cap = st["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["capability"] == "github-raw")
        .unwrap();
    let dead_node = &dead_cap["nodes"].as_array().unwrap()[0];
    assert_eq!(
        dead_node["in_cooldown"], true,
        "failed node must enter cooldown"
    );

    gw_task.abort();
    mirror_task.abort();
}

/// E2E 9: 携带 Cookie 的请求绝不发往公共镜像（第二道凭证防线）
#[tokio::test]
async fn e2e_cookie_request_never_hits_public_mirror() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);
    let (mirror_port, mirror_task) = spawn_mock_http(move |_req| {
        hits_c.fetch_add(1, Ordering::SeqCst);
        Response::builder()
            .status(StatusCode::OK)
            .body(Full::new(Bytes::from_static(b"MUST_NOT_HAPPEN")))
            .unwrap()
    })
    .await;

    let nodes = vec![MirrorNode::new(
        "mock-gh",
        format!("http://127.0.0.1:{mirror_port}/"),
        "grp-gh",
        [Capability::GithubRelease],
    )];
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(nodes, prober));
    scheduler
        .apply_probe_outcome(&ProbeOutcome {
            node_id: "mock-gh".into(),
            capability: Capability::GithubRelease,
            ok: true,
            latency_ms: 10,
            throughput_bps: Some(9_999_999),
            status_code: Some(200),
            reason: None,
        })
        .await;

    let gw_port = pick_free_port();
    let server = Arc::new(GatewayServer::new(scheduler, gw_port).unwrap());
    let gw_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run().await;
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    wait_health(&client, gw_port).await;

    let _ = client
        .get(format!(
            "http://127.0.0.1:{gw_port}/gh/https://github.com/org/private/releases/download/v1/a.zip"
        ))
        .header("Cookie", "user_session=secret")
        .send()
        .await;

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "Cookie-bearing request must never be forwarded to a public mirror"
    );

    gw_task.abort();
    mirror_task.abort();
}

/// E2E 10: git-receive-pack（push）必须强制直连，绝不发往公共镜像
#[tokio::test]
async fn e2e_never_hits_public_mirror() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);
    let (mirror_port, mirror_task) = spawn_mock_http(move |_req| {
        hits_c.fetch_add(1, Ordering::SeqCst);
        Response::builder()
            .status(StatusCode::OK)
            .body(Full::new(Bytes::from_static(b"MUST_NOT_HAPPEN")))
            .unwrap()
    })
    .await;

    let nodes = vec![MirrorNode::new(
        "mock-git",
        format!("http://127.0.0.1:{mirror_port}/"),
        "grp-git",
        [Capability::GitClone],
    )];
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(nodes, prober));
    scheduler
        .apply_probe_outcome(&ProbeOutcome {
            node_id: "mock-git".into(),
            capability: Capability::GitClone,
            ok: true,
            latency_ms: 10,
            throughput_bps: None,
            status_code: Some(200),
            reason: None,
        })
        .await;

    let gw_port = pick_free_port();
    let server = Arc::new(GatewayServer::new(scheduler, gw_port).unwrap());
    let gw_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run().await;
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    wait_health(&client, gw_port).await;

    // 模拟 git push 请求
    let _ = client
        .post(format!(
            "http://127.0.0.1:{gw_port}/gh/https://github.com/org/repo.git/git-receive-pack"
        ))
        .body("push payload")
        .send()
        .await;

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "git-receive-pack (push) must never be forwarded to a public mirror"
    );

    gw_task.abort();
    mirror_task.abort();
}

/// E2E 11: 公开 Git clone 的 info/refs 与 git-upload-pack 必须能走加速节点
#[tokio::test]
async fn e2e_git_clone_routes_to_mirror() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);
    let (mirror_port, mirror_task) = spawn_mock_http(move |_req| {
        hits_c.fetch_add(1, Ordering::SeqCst);
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/x-git-upload-pack-advertisement")
            .body(Full::new(Bytes::from_static(
                b"001e# service=git-upload-pack\n0000",
            )))
            .unwrap()
    })
    .await;

    let nodes = vec![MirrorNode::new(
        "mock-git",
        format!("http://127.0.0.1:{mirror_port}/"),
        "grp-git",
        [Capability::GitClone],
    )];
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(nodes, prober));
    scheduler
        .apply_probe_outcome(&ProbeOutcome {
            node_id: "mock-git".into(),
            capability: Capability::GitClone,
            ok: true,
            latency_ms: 10,
            throughput_bps: None,
            status_code: Some(200),
            reason: None,
        })
        .await;

    let gw_port = pick_free_port();
    let server = Arc::new(GatewayServer::new(scheduler, gw_port).unwrap());
    let gw_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run().await;
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    wait_health(&client, gw_port).await;

    let resp = client
        .get(format!(
            "http://127.0.0.1:{gw_port}/gh/https://github.com/octocat/Hello-World.git/info/refs?service=git-upload-pack"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "public git clone must be accelerated through the mirror"
    );

    gw_task.abort();
    mirror_task.abort();
}
