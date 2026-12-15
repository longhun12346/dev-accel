use crate::env::ca::LocalCaBundle;
use crate::gateway::github::github_host;
use anyhow::Result;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 进程内统一使用的 rustls `CryptoProvider`。
///
/// rustls 0.23.48 起把 `ring` provider 标为 deprecated（它不支持后量子密钥交换）。
/// 这里仍然留在 `ring`：`aws-lc-rs` 需要 cmake/nasm 才能构建，会给四个平台的
/// 构建矩阵平添 C 工具链依赖，而本项目是回环地址上的本地 MITM 网关，不做
/// 面向公网的服务端，PQ 协商没有收益。等 rustls 真正移除 ring 再评估迁移，
/// 因此把这个 `allow(deprecated)` 收敛在此一处，调用点不再各自散落。
///
/// 公开（而非 crate 内可见）是因为 `tests/ca_regression.rs` 这类集成测试
/// 属于独立 crate，拿不到 `pub(crate)`，又必须用同一个 provider。
#[allow(deprecated)]
pub fn crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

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

        let cfg = ServerConfig::builder_with_provider(Arc::new(crypto_provider()))
            .with_safe_default_protocol_versions()?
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
#[path = "tls_tests.rs"]
mod tests;
