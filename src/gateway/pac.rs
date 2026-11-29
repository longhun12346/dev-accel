use crate::gateway::github::GITHUB_WHITELIST_HOSTS;

/// 生成仅针对白名单域名的动态 PAC 脚本，绝不做全局代理
pub fn generate_pac_script(proxy_host: &str, proxy_port: u16) -> String {
    let conditions: Vec<String> = GITHUB_WHITELIST_HOSTS
        .iter()
        .map(|h| format!("host === \"{h}\""))
        .collect();
    let expr = conditions.join(" || ");

    format!(
        r#"function FindProxyForURL(url, host) {{
    if ({expr}) {{
        return "PROXY {proxy_host}:{proxy_port}; DIRECT";
    }}
    return "DIRECT";
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pac_covers_all_whitelist_hosts_and_defaults_to_direct() {
        let pac = generate_pac_script("127.0.0.1", 18080);

        // 每个白名单域名都必须出现在 PAC 中
        for host in GITHUB_WHITELIST_HOSTS {
            assert!(
                pac.contains(&format!("host === \"{host}\"")),
                "PAC missing whitelist host {host}"
            );
        }

        // 命中白名单时走本地代理，且带 DIRECT 兜底
        assert!(pac.contains(r#"return "PROXY 127.0.0.1:18080; DIRECT";"#));
        // 未命中任何白名单时必须直连
        assert!(pac.contains(r#"return "DIRECT";"#));
    }

    #[test]
    fn test_pac_never_proxies_non_github_domains() {
        let pac = generate_pac_script("127.0.0.1", 18080);
        for forbidden in [
            "google.com",
            "npmjs.org",
            "pypi.org",
            "docker.io",
            "registry-1.docker.io",
        ] {
            assert!(
                !pac.contains(forbidden),
                "PAC must not contain non-whitelisted domain {forbidden}"
            );
        }
        // 不含任何全局通配规则
        assert!(!pac.contains("0.0.0.0"));
        assert!(!pac.contains("*"));
    }

    #[test]
    fn test_pac_is_syntactically_balanced() {
        let pac = generate_pac_script("127.0.0.1", 1234);
        assert!(pac.starts_with("function FindProxyForURL(url, host) {"));
        assert_eq!(
            pac.matches('{').count(),
            pac.matches('}').count(),
            "braces must be balanced"
        );
        // 必须包含恰好一个顶层 DIRECT-only 返回
        assert_eq!(pac.matches(r#"return "DIRECT";"#).count(), 1);
    }
}
