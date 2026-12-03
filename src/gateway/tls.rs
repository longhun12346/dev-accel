use crate::env::ca::LocalCaBundle;
use crate::gateway::github::github_host;
use anyhow::Result;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 为白名单 GitHub 域名动态签发并缓存 `rustls::ServerConfig`，供 HTTPS CONNECT 透明 MITM 隧道使用
pub struct TlsCertCache {
    ca: LocalCaBundle,
    cache: RwLock<HashMap<String, Arc<ServerConfig>>>,
}

impl TlsCertCache {
    pub fn new(ca: LocalCaBundle) -> Self {
        Self {
            ca,
            cache: RwLock::new(HashMap::new()),
        }
    }

    pub fn is_mitm_allowed(host: &str) -> bool {
        github_host(host).is_some()
    }

    pub async fn get_or_issue(&self, host: &str) -> Result<Arc<ServerConfig>> {
        let host_lower =
            github_host(host).ok_or_else(|| anyhow::anyhow!("host outside TLS allowlist"))?;
        if let Some(cfg) = self.cache.read().await.get(&host_lower) {
            return Ok(Arc::clone(cfg));
        }

        let (leaf_pem, key_pem) = self.ca.issue_leaf_for_host(&host_lower)?;
        let chain_pem = format!("{leaf_pem}\n{}", self.ca.intermediate_cert_pem);

        let cert_reader = Cursor::new(chain_pem.as_bytes());
        let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_reader_iter(cert_reader)
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let key_reader = Cursor::new(key_pem.as_bytes());
        let key: PrivateKeyDer<'static> = PrivateKeyDer::from_pem_reader(key_reader)?;

        let cfg = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs, key)?;
        let cfg = Arc::new(cfg);

        self.cache
            .write()
            .await
            .insert(host_lower, Arc::clone(&cfg));
        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_tls_cert_cache_whitelist() {
        let _ = rustls::crypto::ring::default_provider().install_default();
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

        let _ = rustls::crypto::ring::default_provider().install_default();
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
            rustls::ClientConfig::builder()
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
}
