use dev_accel::core::builtins::default_nodes;
use dev_accel::core::probe::Prober;
use dev_accel::core::scheduler::Scheduler;
use dev_accel::gateway::server::GatewayServer;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

async fn bind_listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

#[tokio::test]
async fn test_gateway_http_endpoints_and_csrf_token_guard() {
    let (listener, port) = bind_listener().await;
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(default_nodes(), prober));
    let server = Arc::new(GatewayServer::new(scheduler, port).unwrap());
    let valid_token = server.api_token().to_string();

    let server_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run_on(listener).await;
        }
    });

    // 等待监听就绪
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    for _ in 0..20 {
        if client.get(format!("{base}/health")).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 1. /health
    let health = client.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(health.status(), 200);
    let body: serde_json::Value = health.json().await.unwrap();
    assert_eq!(body["status"], "ok");

    // 2. /pac 仅包含白名单域名
    let pac = client.get(format!("{base}/pac")).send().await.unwrap();
    assert_eq!(pac.status(), 200);
    let pac_text = pac.text().await.unwrap();
    assert!(pac_text.contains("github.com"));
    assert!(pac_text.contains(&format!("127.0.0.1:{port}")));
    assert!(pac_text.contains("return \"DIRECT\""));

    // 3. /ui 返回控制台 HTML
    let ui = client.get(format!("{base}/ui")).send().await.unwrap();
    assert_eq!(ui.status(), 200);
    let html = ui.text().await.unwrap();
    assert!(html.contains("dev-accel 控制台"));
    assert!(html.contains("本机网络"));

    // 4. /api/status 返回结构化 JSON
    let no_status_token = client
        .get(format!("{base}/api/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(no_status_token.status(), 403);

    let st = client
        .get(format!("{base}/api/status"))
        .header("X-Dev-Accel-Token", &valid_token)
        .send()
        .await
        .unwrap();
    assert_eq!(st.status(), 200);
    let st_json: serde_json::Value = st.json().await.unwrap();
    assert!(st_json["capabilities"].is_array());
    assert!(st_json["env"].is_object());
    assert!(st_json["traffic"].is_array());

    // 5. 控制类 POST API 无 Token / 错误 Token 必须返回 403
    let no_tok = client
        .post(format!("{base}/api/env/restore"))
        .send()
        .await
        .unwrap();
    assert_eq!(no_tok.status(), 403);

    let bad_tok = client
        .post(format!("{base}/api/env/restore"))
        .header("X-Dev-Accel-Token", "wrong-token")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_tok.status(), 403);

    // 6. 正确 Token 允许访问（未知 API 返回 404 而非 403）
    let ok_tok = client
        .post(format!("{base}/api/unknown"))
        .header("X-Dev-Accel-Token", &valid_token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_tok.status(), 404);

    let oversized = client
        .post(format!("{base}/api/env/github"))
        .header("X-Dev-Accel-Token", &valid_token)
        .body(vec![b' '; 65_537])
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), 413);

    // 6b. 控制 API 参数校验：缺少 enabled 字段返回 400
    let bad_body = client
        .post(format!("{base}/api/env/github"))
        .header("X-Dev-Accel-Token", &valid_token)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_body.status(), 400);

    // 6c. Cargo 开关安全拒绝（不自动改写 config.toml）
    let cargo_reject = client
        .post(format!("{base}/api/env/eco"))
        .header("X-Dev-Accel-Token", &valid_token)
        .json(&serde_json::json!({"id": "cargo", "enabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(cargo_reject.status(), 500);

    // 7. Docker /v2/ 直接返回 200 OK
    let v2 = client.get(format!("{base}/v2/")).send().await.unwrap();
    assert_eq!(v2.status(), 200);

    // 8. Docker /v2/ 必须携带 Registry v2 API 版本头
    assert_eq!(
        v2.headers()
            .get("docker-distribution-api-version")
            .and_then(|v| v.to_str().ok()),
        Some("registry/2.0")
    );

    // 9. /pac 的 MIME 类型必须正确（浏览器才会当作 PAC 解析）
    let pac_resp = client.get(format!("{base}/pac")).send().await.unwrap();
    assert_eq!(
        pac_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/x-ns-proxy-autoconfig")
    );

    // 10. /gh/ 缺少 https:// 前缀必须返回 400，而不是盲目转发
    let bad_gh = client
        .get(format!("{base}/gh/http://github.com/a/b"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_gh.status(), 400);

    // 11. /gh/ 无路径（无斜杠）必须返回 400
    let bad_gh2 = client
        .get(format!("{base}/gh/https://github.com"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_gh2.status(), 400);

    // 12. 未定义路由返回 404
    let unknown = client
        .get(format!("{base}/definitely-not-a-route"))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);

    // 13. POST /api/env/eco 缺少 id 字段返回 400
    let no_eco_id = client
        .post(format!("{base}/api/env/eco"))
        .header("X-Dev-Accel-Token", &valid_token)
        .json(&serde_json::json!({"enabled": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(no_eco_id.status(), 400);

    // 14. 未装 CA 时开启 Git 加速必须被拒绝（返回 500 + 明确错误信息）
    if !client
        .get(format!("{base}/api/status"))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap()["env"]["ca_installed"]
        .as_bool()
        .unwrap_or(false)
    {
        let git_guard = client
            .post(format!("{base}/api/env/git"))
            .header("X-Dev-Accel-Token", &valid_token)
            .json(&serde_json::json!({"enabled": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(git_guard.status(), 500);
        let err_json: serde_json::Value = git_guard.json().await.unwrap();
        assert!(
            err_json["error"].as_str().unwrap_or("").contains("根证书"),
            "error message should mention 根证书, got {err_json}"
        );
    }

    server_task.abort();
}

/// GET /api/status 的结构契约测试：字段缺失会直接破坏 Web 面板
#[tokio::test]
async fn test_status_api_response_contract() {
    let (listener, port) = bind_listener().await;
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(default_nodes(), prober));
    let server = Arc::new(GatewayServer::new(scheduler, port).unwrap());

    let server_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run_on(listener).await;
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    for _ in 0..30 {
        if client.get(format!("{base}/health")).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let st: serde_json::Value = client
        .get(format!("{base}/api/status"))
        .header("X-Dev-Accel-Token", server.api_token())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // 顶层契约
    for key in ["capabilities", "ecosystems", "env", "traffic"] {
        assert!(
            st.get(key).is_some(),
            "status JSON missing top-level key {key}"
        );
    }

    // env 契约（Web 面板会直接读取这些字段）
    for key in [
        "ca_installed",
        "autostart_enabled",
        "global_proxy_enabled",
        "github_accel_enabled",
        "git_accel_enabled",
        "docker_mirror_url",
        "winget_downloader",
        "pac_url",
        "git_proxy",
        "log_path",
        "mirrors_path",
        "eco_enabled",
    ] {
        assert!(
            st["env"].get(key).is_some(),
            "status.env missing field {key}"
        );
    }

    let platform = &st["env"]["platform"];
    assert_eq!(platform["os"], std::env::consts::OS);
    assert_eq!(platform["winget"], cfg!(windows));
    assert_eq!(
        platform["system_proxy"],
        cfg!(any(windows, target_os = "macos"))
    );

    // 四大能力必须齐全
    let caps: Vec<String> = st["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["capability"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "github-release",
        "github-raw",
        "git-clone",
        "docker-registry",
    ] {
        assert!(
            caps.contains(&expected.to_string()),
            "missing capability {expected}"
        );
    }

    // 每个节点必须带 throughput_bps 字段（用于展示下载速度）
    for cap in st["capabilities"].as_array().unwrap() {
        assert!(
            cap.get("direct").is_some(),
            "capability missing direct probe field"
        );
        for node in cap["nodes"].as_array().unwrap() {
            assert!(
                node.get("throughput_bps").is_some(),
                "node missing throughput_bps field"
            );
            assert!(node.get("score").is_some());
            assert!(node.get("in_cooldown").is_some());
        }
    }

    // 六大米生态必须齐全且带 supports_toggle 标志
    let eco_ids: Vec<String> = st["ecosystems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_string())
        .collect();
    for expected in ["npm", "pypi", "cargo", "go", "hf", "rustup"] {
        assert!(
            eco_ids.contains(&expected.to_string()),
            "missing ecosystem {expected}"
        );
    }
    for eco in st["ecosystems"].as_array().unwrap() {
        assert!(eco.get("supports_toggle").is_some());
        // Cargo 必须标记为不支持一键开关（安全边界）
        if eco["id"] == "cargo" {
            assert_eq!(
                eco["supports_toggle"], false,
                "cargo must not be auto-toggled"
            );
        }
    }

    server_task.abort();
}
