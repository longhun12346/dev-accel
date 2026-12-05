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
#[path = "pac_tests.rs"]
mod tests;
