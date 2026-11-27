use crate::env::ca::LocalCaBundle;
use crate::gateway::github::GITHUB_WHITELIST_HOSTS;
use anyhow::Result;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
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
        let host_lower = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
        GITHUB_WHITELIST_HOSTS.contains(&host_lower.as_str())
    }

    pub async fn get_or_issue(&self, host: &str) -> Result<Arc<ServerConfig>> {
        let host_lower = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
        if let Some(cfg) = self.cache.read().await.get(&host_lower) {
            return Ok(Arc::clone(cfg));
        }

        let (leaf_pem, key_pem) = self.ca.issue_leaf_for_host(&host_lower)?;
        let chain_pem = format!("{leaf_pem}\n{}", self.ca.intermediate_cert_pem);

        let mut cert_reader = Cursor::new(chain_pem.as_bytes());
        let certs: Vec<CertificateDer<'static>> =
            rustls_pemfile::certs(&mut cert_reader).collect::<std::result::Result<Vec<_>, _>>()?;

        let mut key_reader = Cursor::new(key_pem.as_bytes());
        let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_reader)?
            .ok_or_else(|| anyhow::anyhow!("missing private key in PEM"))?;

        let cfg = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs, key)?;
        let cfg = Arc::new(cfg);

        self.cache.write().await.insert(host_lower, Arc::clone(&cfg));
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
}
