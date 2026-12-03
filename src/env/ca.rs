use crate::gateway::github::GITHUB_WHITELIST_HOSTS;
use anyhow::{ensure, Context, Result};
use rcgen::{
    date_time_ymd, BasicConstraints, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, KeyPair, KeyUsagePurpose, NameConstraints,
    SanType,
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
        let inter_cert = inter_params.signed_by(&inter_key, &root_cert, &root_key)?;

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
        let inter_params = CertificateParams::from_ca_cert_pem(&self.intermediate_cert_pem)
            .context("persisted intermediate CA is not a valid CA certificate")?;
        ensure!(
            inter_params.name_constraints.is_some(),
            "persisted intermediate CA lost its name constraints; refusing to issue"
        );
        let inter_cert = inter_params.self_signed(&inter_key)?;

        let mut leaf_params = CertificateParams::default();
        leaf_params.is_ca = IsCa::NoCa;
        leaf_params.not_before = date_time_ymd(2025, 1, 1);
        // Apple 平台要求 TLS 服务器证书有效期不超过 825 天，同时 RFC 5280
        // 要求非自签证书带 AuthorityKeyIdentifier。
        leaf_params.not_after = date_time_ymd(2027, 1, 1);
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
        let leaf_cert = leaf_params.signed_by(&leaf_key, &inter_cert, &inter_key)?;
        Ok((leaf_cert.pem(), leaf_key.serialize_pem()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn der(pem_text: &str) -> rustls::pki_types::CertificateDer<'static> {
        use rustls::pki_types::pem::PemObject;
        rustls::pki_types::CertificateDer::from_pem_slice(pem_text.as_bytes())
            .expect("valid PEM certificate")
    }

    #[test]
    fn test_scoped_ca_whitelist_enforcement() {
        let bundle = LocalCaBundle::generate().expect("generate CA");
        assert!(bundle.root_cert_pem.contains("BEGIN CERTIFICATE"));
        assert!(bundle.intermediate_cert_pem.contains("BEGIN CERTIFICATE"));

        // 白名单域名允许签发
        let (cert, key) = bundle
            .issue_leaf_for_host("github.com")
            .expect("github.com should be allowed");
        assert!(cert.contains("BEGIN CERTIFICATE"));
        assert!(key.contains("BEGIN PRIVATE KEY"));

        // 非白名单域名必须拒绝
        assert!(bundle.issue_leaf_for_host("example.com").is_err());
        assert!(bundle.issue_leaf_for_host("google.com").is_err());
    }

    #[test]
    fn intermediate_carries_name_constraints_and_signs_leaves() {
        let bundle = LocalCaBundle::generate().expect("generate CA");
        let (leaf_pem, _) = bundle
            .issue_leaf_for_host("github.com")
            .expect("issue leaf");

        // --- 中间证书：必须带 Name Constraints，且被 Root 签名 ---
        let inter_der = der(&bundle.intermediate_cert_pem);
        let (_, inter) = x509_parser::parse_x509_certificate(inter_der.as_ref()).unwrap();
        let constraints = inter
            .name_constraints()
            .expect("parsable name constraints")
            .expect("name constraints present");
        let permitted: Vec<&str> = constraints
            .value
            .permitted_subtrees
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter_map(|subtree| match subtree.base {
                x509_parser::extensions::GeneralName::DNSName(name) => Some(name),
                _ => None,
            })
            .collect();
        assert_eq!(
            permitted.len(),
            GITHUB_WHITELIST_HOSTS.len(),
            "every whitelisted host must be a permitted DNS subtree"
        );
        for host in GITHUB_WHITELIST_HOSTS {
            assert!(permitted.contains(host), "missing constraint for {host}");
        }

        let root_der = der(&bundle.root_cert_pem);
        let (_, root) = x509_parser::parse_x509_certificate(root_der.as_ref()).unwrap();
        assert_eq!(inter.issuer().as_raw(), root.subject().as_raw());
        inter
            .verify_signature(Some(root.public_key()))
            .expect("intermediate must be signed by root");

        // --- 终端证书：issuer 必须就是磁盘上那把中间证书 ---
        let leaf_der = der(&leaf_pem);
        let (_, leaf) = x509_parser::parse_x509_certificate(leaf_der.as_ref()).unwrap();
        assert_eq!(leaf.issuer().as_raw(), inter.subject().as_raw());
        leaf.verify_signature(Some(inter.public_key()))
            .expect("leaf must be signed by the persisted intermediate key");
        assert!(leaf
            .extensions()
            .iter()
            .any(|ext| ext.oid.to_id_string() == "2.5.29.17" /* SAN */));
    }
}
