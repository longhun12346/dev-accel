use dev_accel::core::builtins::default_nodes;
use dev_accel::core::probe::Prober;
use dev_accel::core::scheduler::Scheduler;
use dev_accel::gateway::server::GatewayServer;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

fn pick_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn test_gateway_http_endpoints_and_csrf_token_guard() {
    let port = pick_free_port();
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let scheduler = Arc::new(Scheduler::new(default_nodes(), prober));
    let server = Arc::new(GatewayServer::new(scheduler, port).unwrap());
    let valid_token = server.api_token().to_string();

    let server_task = tokio::spawn({
        let s = Arc::clone(&server);
        async move {
            let _ = s.run().await;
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

    // 4. /api/status 返回结构化 JSON
    let st = client.get(format!("{base}/api/status")).send().await.unwrap();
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

    server_task.abort();
}
