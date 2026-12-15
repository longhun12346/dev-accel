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
    let origin = tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (socket, _) = accepted.unwrap();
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
