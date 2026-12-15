//! Real CONNECT -> local-CA TLS -> production dispatch -> HTTPS origin/HTTP mirror.
use super::*;
use crate::{
    core::{
        model::{MirrorNode, ProbeOutcome},
        probe::Prober,
    },
    test_support::{
        http::{body, fixture, TestBody},
        process,
    },
};
use std::sync::atomic::{AtomicUsize, Ordering};

struct ProxyFixture {
    server: Arc<GatewayServer>,
    address: SocketAddr,
    client: Client,
    gateway: tokio::task::JoinHandle<()>,
    origin: tokio::task::JoinHandle<()>,
}
impl Drop for ProxyFixture {
    fn drop(&mut self) {
        self.gateway.abort();
        self.origin.abort();
    }
}

async fn proxy_fixture(
    handler: impl Fn(Request<hyper::body::Incoming>) -> Response<TestBody> + Send + Sync + 'static,
    mirror: Option<String>,
) -> ProxyFixture {
    proxy_fixture_dropping(handler, mirror, 0).await
}

/// 同 `proxy_fixture`，但让前 `drops` 个入站连接在本端直接 RST：
/// 模拟国内链路对 github.com 的握手/首包干扰，用来验证「换 IP 重试」。
async fn proxy_fixture_dropping(
    handler: impl Fn(Request<hyper::body::Incoming>) -> Response<TestBody> + Send + Sync + 'static,
    mirror: Option<String>,
    drops: usize,
) -> ProxyFixture {
    let _ = crate::gateway::tls::crypto_provider().install_default();
    let ca = LocalCaBundle::generate().unwrap();
    let origin_root = ca.root_cert_pem.clone();
    let config = TlsCertCache::new(ca)
        .get_or_issue("raw.githubusercontent.com")
        .await
        .unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let origin_address = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    let drops_left = Arc::new(AtomicUsize::new(drops));
    let origin = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (socket, _) = accepted.unwrap();
                    // SO_LINGER(0)：关闭时直接发 RST，而不是正常 FIN，
                    // 这样客户端看到的是 ECONNRESET / WSAECONNRESET(10054)。
                    let pending = drops_left.load(Ordering::SeqCst);
                    if pending > 0
                        && drops_left
                            .compare_exchange(pending, pending - 1, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                    {
                        let _ = socket2::SockRef::from(&socket)
                            .set_linger(Some(Duration::ZERO));
                        drop(socket);
                        continue;
                    }
                    let config = config.clone();
                    let handler = handler.clone();
                    connections.spawn(async move {
                        let Ok(tls) = TlsAcceptor::from(config).accept(socket).await else { return };
                        let _ = http1::Builder::new().serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |request| {
                                let handler = handler.clone();
                                async move { Ok::<_, std::convert::Infallible>(handler(request)) }
                            })
                        ).await;
                    });
                }
                _ = connections.join_next(), if !connections.is_empty() => {}
            }
        }
    });
    let cap = Capability::GithubRaw;
    let nodes = mirror
        .into_iter()
        .map(|url| MirrorNode::new("mirror", url, "test", [cap]))
        .collect();
    let scheduler = Arc::new(Scheduler::new(
        nodes,
        Prober::new(Duration::from_secs(1)).unwrap(),
    ));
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
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut server = GatewayServer::new(scheduler, address.port()).unwrap();
    // Reqwest's official DNS override and trust store point the HTTPS origin
    // at a loopback TLS fixture. The real gateway CONNECT/CA/router remain intact.
    let source = Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(origin_root.as_bytes()).unwrap())
        .resolve("raw.githubusercontent.com", origin_address)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    server.http_client = crate::core::network::ForwardingClient::for_tests(source);
    let root = std::fs::read(default_app_data_dir().join("ca/root-ca.crt")).unwrap();
    let client = Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{address}")).unwrap())
        .add_root_certificate(reqwest::Certificate::from_pem(&root).unwrap())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let server = Arc::new(server);
    let running = server.clone();
    let gateway = tokio::spawn(async move {
        let _ = running.run_on(listener).await;
    });
    ProxyFixture {
        server,
        address,
        client,
        gateway,
        origin,
    }
}

#[tokio::test]
async fn connect_tls_private_request_preserves_origin_auth_without_mirror_contact() {
    if process::isolated(concat!(
        module_path!(),
        "::connect_tls_private_request_preserves_origin_auth_without_mirror_contact"
    )) {
        return;
    }
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let mirror = fixture(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Response::new(body(Bytes::from_static(b"unexpected mirror")))
    })
    .await;
    let proxy = proxy_fixture(
        |request| {
            assert_eq!(
                request.headers().get("authorization").unwrap(),
                "Bearer private-dummy"
            );
            assert_eq!(
                request.headers().get("cookie").unwrap(),
                "session=private-dummy"
            );
            Response::builder()
                .status(401)
                .header("www-authenticate", "Basic realm=\"private\"")
                .header("set-cookie", "session=renewed-dummy; Secure")
                .body(body(Bytes::from_static(b"authentication required")))
                .unwrap()
        },
        Some(mirror.url.clone()),
    )
    .await;
    let response = proxy
        .client
        .get("https://raw.githubusercontent.com/o/r/main/private")
        .header("authorization", "Bearer private-dummy")
        .header("cookie", "session=private-dummy")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);
    assert_eq!(
        response.headers().get("www-authenticate").unwrap(),
        "Basic realm=\"private\""
    );
    assert!(response.headers().contains_key("set-cookie"));
    assert_eq!(
        response.bytes().await.unwrap().as_ref(),
        b"authentication required"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(proxy.server.traffic.recent(1).await[0].via, "DIRECT");
}

#[tokio::test]
async fn connect_tls_public_request_streams_range_from_the_selected_mirror() {
    if process::isolated(concat!(
        module_path!(),
        "::connect_tls_public_request_streams_range_from_the_selected_mirror"
    )) {
        return;
    }
    let origins = Arc::new(AtomicUsize::new(0));
    let count = origins.clone();
    let mirror = fixture(|request| {
        assert_eq!(request.headers().get("range").unwrap(), "bytes=0-9");
        assert!(!request.headers().contains_key("authorization"));
        Response::builder()
            .status(206)
            .header("content-range", "bytes 0-9/26")
            .header("etag", "\"fixture\"")
            .body(body(Bytes::from_static(b"abcdefghij")))
            .unwrap()
    })
    .await;
    let proxy = proxy_fixture(
        move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Response::new(body(Bytes::new()))
        },
        Some(mirror.url.clone()),
    )
    .await;
    let response = proxy
        .client
        .get("https://raw.githubusercontent.com/o/r/main/README")
        .header("range", "bytes=0-9")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 206);
    assert_eq!(
        response.headers().get("content-range").unwrap(),
        "bytes 0-9/26"
    );
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"abcdefghij");
    assert_eq!(origins.load(Ordering::SeqCst), 0);
    assert_eq!(proxy.server.traffic.recent(1).await[0].via, "mirror");
}

#[tokio::test]
async fn connect_tls_rejects_a_certificate_name_mismatch_before_http_dispatch() {
    if process::isolated(concat!(
        module_path!(),
        "::connect_tls_rejects_a_certificate_name_mismatch_before_http_dispatch"
    )) {
        return;
    }
    use rustls::pki_types::{pem::PemObject, CertificateDer, ServerName};
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let proxy = proxy_fixture(
        move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Response::new(body(Bytes::new()))
        },
        None,
    )
    .await;
    let (mut sender, connection) = hyper::client::conn::http1::handshake::<_, Full<Bytes>>(
        TokioIo::new(TcpStream::connect(proxy.address).await.unwrap()),
    )
    .await
    .unwrap();
    let connection = tokio::spawn(async move {
        let _ = connection.with_upgrades().await;
    });
    let response = sender
        .send_request(
            Request::builder()
                .method(Method::CONNECT)
                .uri("raw.githubusercontent.com:443")
                .header("host", "raw.githubusercontent.com:443")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let tunnel = hyper::upgrade::on(response).await.unwrap();
    let root = std::fs::read(default_app_data_dir().join("ca/root-ca.crt")).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(&root).unwrap())
        .unwrap();
    let client = tokio_rustls::TlsConnector::from(Arc::new(
        rustls::ClientConfig::builder_with_provider(Arc::new(
            crate::gateway::tls::crypto_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth(),
    ));
    let result = client
        .connect(
            ServerName::try_from("github.com").unwrap(),
            TokioIo::new(tunnel),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    connection.abort();
}

#[tokio::test]
async fn connect_tls_propagates_an_origin_body_failure_instead_of_successful_eof() {
    if process::isolated(concat!(
        module_path!(),
        "::connect_tls_propagates_an_origin_body_failure_instead_of_successful_eof"
    )) {
        return;
    }
    let proxy = proxy_fixture(
        |_| {
            let stream = futures_util::stream::iter([
                Ok(Frame::data(Bytes::from_static(b"part"))),
                Err(std::io::Error::other("fixture interrupted")),
            ]);
            Response::builder()
                .header("content-length", "100")
                .body(StreamBody::new(stream).boxed())
                .unwrap()
        },
        None,
    )
    .await;
    let result = proxy
        .client
        .get("https://raw.githubusercontent.com/o/r/main/file?signed=dummy")
        .send()
        .await;
    // Either headers cannot be delivered or the advertised body is incomplete.
    if let Ok(response) = result {
        if response.status().is_success() {
            assert!(response.bytes().await.is_err());
        } else {
            assert!(response.status().is_server_error());
        }
    }
}

/// 直连第一次被 RST、第二次正常：网关必须自己换一次连接，
/// 而不是把 502 直接甩给浏览器（对应本机实测的 10054 报错）。
#[tokio::test]
async fn direct_recovers_from_one_reset_without_surfacing_502() {
    if process::isolated(concat!(
        module_path!(),
        "::direct_recovers_from_one_reset_without_surfacing_502"
    )) {
        return;
    }
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let proxy = proxy_fixture_dropping(
        move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Response::new(body(Bytes::from_static(b"page")))
        },
        None,
        1,
    )
    .await;
    let response = proxy
        .client
        .get("https://raw.githubusercontent.com/o/r")
        // 带凭证强制走直连分支，正是浏览器打开普通页面时的路径。
        .header("authorization", "Bearer dummy")
        .send()
        .await
        .expect("the retry must produce a real response");
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), "page");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "origin must serve exactly one request (the dropped connection never reached the handler)"
    );
}

/// 非幂等请求不能重放：POST 遇到 RST 必须原样返回 502，不能重试。
#[tokio::test]
async fn direct_never_retries_a_post() {
    if process::isolated(concat!(module_path!(), "::direct_never_retries_a_post")) {
        return;
    }
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let proxy = proxy_fixture_dropping(
        move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Response::new(body(Bytes::from_static(b"page")))
        },
        None,
        1,
    )
    .await;
    let response = proxy
        .client
        .post("https://raw.githubusercontent.com/o/r")
        .header("authorization", "Bearer dummy")
        .body("payload")
        .send()
        .await
        .expect("gateway answers with its own 502 instead of dying");
    assert_eq!(response.status(), 502);
    assert!(response
        .text()
        .await
        .unwrap()
        .starts_with("direct forward failed"));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

/// 选路未启用时，「重测选路」必须明确告知而不是假装刷新成功。
#[tokio::test]
async fn ip_refresh_api_reports_when_routing_is_disabled() {
    if process::isolated(concat!(
        module_path!(),
        "::ip_refresh_api_reports_when_routing_is_disabled"
    )) {
        return;
    }
    let proxy = proxy_fixture(|_| Response::new(body(Bytes::from_static(b"ok"))), None).await;
    let token = proxy.server.api_token.clone();
    let response = Client::new()
        .post(format!(
            "http://127.0.0.1:{}/api/github-ip/refresh",
            proxy.address.port()
        ))
        .header("x-dev-accel-token", token)
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let payload: serde_json::Value = response.json().await.unwrap();
    assert_eq!(payload["reason"], "routing-disabled");
    assert_eq!(payload["refreshed"].as_array().unwrap().len(), 0);
}
