use crate::core::model::Capability;
use hyper::HeaderMap;

/// 白名单内允许处理的 GitHub 域名
pub const GITHUB_WHITELIST_HOSTS: &[&str] = &[
    "github.com",
    "raw.githubusercontent.com",
    "objects.githubusercontent.com",
    "codeload.github.com",
    "release-assets.githubusercontent.com",
];

/// GitHub 路径分流与安全决策结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteDecision {
    /// 命中可加速的公开只读资产，使用对应能力池加速
    Accelerate(Capability),
    /// 必须直连（携带凭证、写操作 push、或普通网页/API）
    Direct(&'static str),
}

/// 校验是否携带敏感认证头（硬性安全规则：带凭证绝不经过公共加速站）
pub fn has_sensitive_auth(headers: &HeaderMap) -> bool {
    headers.contains_key(hyper::header::AUTHORIZATION)
        || headers.contains_key(hyper::header::PROXY_AUTHORIZATION)
        || headers.contains_key(hyper::header::COOKIE)
        || headers.contains_key("x-github-token")
}

pub(crate) fn github_host(input: &str) -> Option<String> {
    let authority = input.parse::<hyper::http::uri::Authority>().ok()?;
    if authority.as_str().contains('@') || authority.port().is_some_and(|p| p.as_u16() != 443) {
        return None;
    }
    let host = authority.host().to_ascii_lowercase();
    GITHUB_WHITELIST_HOSTS
        .contains(&host.as_str())
        .then_some(host)
}

/// 对发往 GitHub 白名单域名的 HTTP 请求做路由决策
pub fn decide_github_route(
    method: &hyper::Method,
    host: &str,
    path_and_query: &str,
    headers: &HeaderMap,
) -> RouteDecision {
    decide_with_public_repositories(method, host, path_and_query, headers, &Default::default())
}

pub(crate) fn decide_with_public_repositories(
    method: &hyper::Method,
    host: &str,
    path_and_query: &str,
    headers: &HeaderMap,
    public_repositories: &std::collections::HashSet<String>,
) -> RouteDecision {
    if has_sensitive_auth(headers) {
        return RouteDecision::Direct("sensitive-auth-header");
    }

    let Some(host_lower) = github_host(host) else {
        return RouteDecision::Direct("not-in-whitelist");
    };
    let Ok(uri) = path_and_query.parse::<hyper::http::uri::PathAndQuery>() else {
        return RouteDecision::Direct("invalid-path");
    };
    let path = uri.path();
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    let public_git = parts.len() >= 2
        && public_repositories.contains(
            &format!(
                "{}/{}",
                parts[0],
                parts[1].strip_suffix(".git").unwrap_or(parts[1])
            )
            .to_ascii_lowercase(),
        );
    let read = *method == hyper::Method::GET || *method == hyper::Method::HEAD;
    if parts.last() == Some(&"git-receive-pack") {
        return RouteDecision::Direct("git-receive-pack-push");
    }
    if host_lower == "github.com"
        && matches!(parts.as_slice(), [_, _, "info", "refs"])
        && *method == hyper::Method::GET
        && uri.query() == Some("service=git-upload-pack")
    {
        return if public_git {
            RouteDecision::Accelerate(Capability::GitClone)
        } else {
            RouteDecision::Direct("git-not-explicitly-public")
        };
    }
    // Additional query parameters may contain credentials or signed download URLs.
    if uri.query().is_some() {
        return RouteDecision::Direct("query-parameters");
    }
    if host_lower == "github.com" {
        return match parts.as_slice() {
            [_, _, "git-upload-pack"] if *method == hyper::Method::POST => {
                if public_git {
                    RouteDecision::Accelerate(Capability::GitClone)
                } else {
                    RouteDecision::Direct("git-not-explicitly-public")
                }
            }
            [_, _, "releases", "download", _, _, ..] | [_, _, "archive", _, ..] if read => {
                RouteDecision::Accelerate(Capability::GithubRelease)
            }
            [_, _, "raw", _, ..] if read => RouteDecision::Accelerate(Capability::GithubRaw),
            _ if read => RouteDecision::Direct("github-web-or-api"),
            _ => RouteDecision::Direct("unsupported-method"),
        };
    }

    // raw.githubusercontent.com
    if host_lower == "raw.githubusercontent.com"
        && (*method == hyper::Method::GET || *method == hyper::Method::HEAD)
    {
        return RouteDecision::Accelerate(Capability::GithubRaw);
    }

    // objects / codeload / release-assets
    if *method == hyper::Method::GET || *method == hyper::Method::HEAD {
        return RouteDecision::Accelerate(Capability::GithubRelease);
    }

    RouteDecision::Direct("unsupported-method")
}

#[cfg(test)]
#[path = "github_tests.rs"]
mod tests;
