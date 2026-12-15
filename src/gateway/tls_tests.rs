use super::*;

#[tokio::test]
async fn test_tls_cert_cache_whitelist() {
    let _ = crypto_provider().install_default();
    let ca = LocalCaBundle::generate().unwrap();
    let cache = TlsCertCache::new(ca);

    assert!(TlsCertCache::is_mitm_allowed("github.com:443"));
    assert!(!TlsCertCache::is_mitm_allowed("example.com:443"));

    let c1 = cache.get_or_issue("github.com").await.unwrap();
    let c2 = cache.get_or_issue("github.com").await.unwrap();
    assert!(Arc::ptr_eq(&c1, &c2));
    assert!(cache.get_or_issue("example.com").await.is_err());
}

/// 端到端 TLS 握手：只信任本地 Root CA 的客户端必须能验证 leaf →
/// 中间证书 → Root 的完整 chain；证书与 SNI 绑定，换域名必须失败。
#[tokio::test]
async fn mitm_chain_validates_against_root_and_binds_sni() {
    use rustls::pki_types::ServerName;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::TlsAcceptor;

    let _ = crypto_provider().install_default();
    let ca = LocalCaBundle::generate().unwrap();
    let root_pem = ca.root_cert_pem.clone();
    let cache = Arc::new(TlsCertCache::new(ca));
    let cfg = cache.get_or_issue("github.com").await.unwrap();

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = TlsAcceptor::from(cfg);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let _ = acceptor.accept(stream).await;
            });
        }
    });

    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(root_pem.as_bytes()).unwrap())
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

    let ok = client
        .connect(
            ServerName::try_from("github.com").unwrap(),
            TcpStream::connect(addr).await.unwrap(),
        )
        .await;
    assert!(ok.is_ok(), "chain must validate against the local root CA");

    let wrong_sni = client
        .connect(
            ServerName::try_from("raw.githubusercontent.com").unwrap(),
            TcpStream::connect(addr).await.unwrap(),
        )
        .await;
    assert!(wrong_sni.is_err(), "certificate must be bound to its SNI");

    assert!(cache.get_or_issue("evil.example.com").await.is_err());
}
