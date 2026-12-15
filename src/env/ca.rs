use crate::gateway::github::GITHUB_WHITELIST_HOSTS;
use anyhow::{ensure, Context, Result};
use rcgen::{
    date_time_ymd, BasicConstraints, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    NameConstraints, SanType,
};
use std::path::Path;

/// 两级本地 CA（Root CA + 带 Name Constraints 的 Intermediate CA）
/// 严格锁死中间 CA 仅能签发白名单 GitHub 域名，从密码学层面杜绝越权签发其他网站证书。
pub struct LocalCaBundle {
    pub root_cert_pem: String,
    pub intermediate_cert_pem: String,
    pub intermediate_key_pem: String,
}

impl LocalCaBundle {
    /// 生成全新的两级本地 CA
    pub fn generate() -> Result<Self> {
        // 1. Root CA
        let mut root_params = CertificateParams::default();
        root_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
        root_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        root_params.not_before = date_time_ymd(2025, 1, 1);
        root_params.not_after = date_time_ymd(2045, 1, 1);
        root_params.use_authority_key_identifier_extension = true;
        let mut root_dn = DistinguishedName::new();
        root_dn.push(DnType::CommonName, "dev-accel Local Root CA");
        root_dn.push(DnType::OrganizationName, "dev-accel");
        root_params.distinguished_name = root_dn;

        let root_key = KeyPair::generate()?;
        let root_cert = root_params.self_signed(&root_key)?;
        // rcgen 0.14 起签发者在 Issuer 里，证书本身不再能当签发者用
        let root_issuer = Issuer::new(root_params, root_key);

        // 2. Intermediate CA with Name Constraints locked to GITHUB_WHITELIST_HOSTS
        let mut inter_params = CertificateParams::default();
        inter_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        inter_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        inter_params.not_before = date_time_ymd(2025, 1, 1);
        inter_params.not_after = date_time_ymd(2045, 1, 1);
        inter_params.use_authority_key_identifier_extension = true;
        let mut inter_dn = DistinguishedName::new();
        inter_dn.push(
            DnType::CommonName,
            "dev-accel GitHub Scoped Intermediate CA",
        );
        inter_dn.push(DnType::OrganizationName, "dev-accel");
        inter_params.distinguished_name = inter_dn;

        let permitted_subtrees: Vec<GeneralSubtree> = GITHUB_WHITELIST_HOSTS
            .iter()
            .map(|host| GeneralSubtree::DnsName((*host).to_string()))
            .collect();
        inter_params.name_constraints = Some(NameConstraints {
            permitted_subtrees,
            excluded_subtrees: vec![],
        });

        let inter_key = KeyPair::generate()?;
        let inter_cert = inter_params.signed_by(&inter_key, &root_issuer)?;

        Ok(Self {
            root_cert_pem: root_cert.pem(),
            intermediate_cert_pem: inter_cert.pem(),
            intermediate_key_pem: inter_key.serialize_pem(),
        })
    }

    /// 持久化 CA 证书到指定目录（仅保存 Root 公钥与 Intermediate 证书/私钥，Root 私钥不落盘）
    pub fn save_to_dir(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join("root-ca.crt"), &self.root_cert_pem)?;
        std::fs::write(dir.join("intermediate-ca.crt"), &self.intermediate_cert_pem)?;
        crate::env::state::atomic_write(
            &dir.join("intermediate-ca.key"),
            self.intermediate_key_pem.as_bytes(),
        )?;
        Ok(())
    }

    /// 从目录加载已持久化的 CA；若不存在则自动生成并保存
    pub fn load_or_generate(dir: &Path) -> Result<Self> {
        let root_path = dir.join("root-ca.crt");
        let inter_cert_path = dir.join("intermediate-ca.crt");
        let inter_key_path = dir.join("intermediate-ca.key");

        if root_path.exists() && inter_cert_path.exists() && inter_key_path.exists() {
            return Ok(Self {
                root_cert_pem: std::fs::read_to_string(root_path)?,
                intermediate_cert_pem: std::fs::read_to_string(inter_cert_path)?,
                intermediate_key_pem: std::fs::read_to_string(inter_key_path)?,
            });
        }

        let bundle = Self::generate()?;
        bundle.save_to_dir(dir)?;
        Ok(bundle)
    }

    /// 为白名单内的指定域名签发终端证书（拒绝白名单外的任意域名）
    pub fn issue_leaf_for_host(&self, host: &str) -> Result<(String, String)> {
        let host_lower = host.to_ascii_lowercase();
        if !GITHUB_WHITELIST_HOSTS.contains(&host_lower.as_str()) {
            anyhow::bail!("refusing to issue certificate for non-whitelisted host: {host}");
        }

        let inter_key = KeyPair::from_pem(&self.intermediate_key_pem)?;

        // 用磁盘上那把真正带 Name Constraints 的中间证书作为签发者，
        // 而不是现场自签一个"空壳 CA"：这样 leaf 的 issuer / AKI / 有效期
        // 都与最终下发给客户端的 chain 完全一致，约束不再依赖代码里的白名单检查。
        //
        // rcgen 0.14 的 `Issuer` 只保留 DN / key usages / key id，不再暴露有效期与
        // Name Constraints，所以这两项安全检查改为直接解析持久化的那张证书。
        let (issuer_not_before, issuer_not_after) =
            persisted_issuer_window(&self.intermediate_cert_pem)?;
        let now = time::OffsetDateTime::now_utc();
        ensure!(
            issuer_not_before <= now && now < issuer_not_after,
            "persisted intermediate CA is not currently valid; renew the local trust bundle"
        );
        let not_before = (now - time::Duration::days(1)).max(issuer_not_before);
        let not_after = (now + time::Duration::days(365)).min(issuer_not_after);
        let inter_issuer = Issuer::from_ca_cert_pem(&self.intermediate_cert_pem, inter_key)
            .context("persisted intermediate CA is not a valid CA certificate")?;

        let mut leaf_params = CertificateParams::default();
        leaf_params.is_ca = IsCa::NoCa;
        leaf_params.not_before = not_before;
        // Apple 平台要求 TLS 服务器证书有效期不超过 825 天，同时 RFC 5280
        // 要求非自签证书带 AuthorityKeyIdentifier。
        leaf_params.not_after = not_after;
        leaf_params.use_authority_key_identifier_extension = true;
        leaf_params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        leaf_params.subject_alt_names = vec![SanType::DnsName(host_lower.clone().try_into()?)];
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, host_lower);
        leaf_params.distinguished_name = dn;

        let leaf_key = KeyPair::generate()?;
        let leaf_cert = leaf_params.signed_by(&leaf_key, &inter_issuer)?;
        Ok((leaf_cert.pem(), leaf_key.serialize_pem()))
    }
}

/// 解析持久化的中间证书，取出它自己的有效期，并确认 Name Constraints 仍在。
///
/// rcgen 0.14 的 `Issuer` 不再暴露这两项，而它们是"中间 CA 只能签白名单域名且
/// 叶证书不得越过其有效期"的密码学依据，所以这里用 `x509-parser` 直接读——
/// 该 crate 本来就在 rcgen 的依赖树里，不额外引入新包。
fn persisted_issuer_window(pem_text: &str) -> Result<(time::OffsetDateTime, time::OffsetDateTime)> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(pem_text.as_bytes())
        .map_err(|e| anyhow::anyhow!("persisted intermediate CA is not valid PEM: {e}"))?;
    let cert = pem.parse_x509().map_err(|e| {
        anyhow::anyhow!("persisted intermediate CA is not a valid certificate: {e}")
    })?;

    let constraints = cert.name_constraints().map_err(|e| {
        anyhow::anyhow!("persisted intermediate CA has unreadable name constraints: {e}")
    })?;
    ensure!(
        constraints.is_some(),
        "persisted intermediate CA lost its name constraints; refusing to issue"
    );

    let validity = cert.validity();
    Ok((
        validity.not_before.to_datetime(),
        validity.not_after.to_datetime(),
    ))
}

#[cfg(test)]
#[path = "ca_tests.rs"]
mod tests;
