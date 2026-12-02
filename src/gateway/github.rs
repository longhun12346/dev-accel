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
mod tests {
    use super::*;
    use hyper::header::{HeaderValue, AUTHORIZATION, COOKIE};
    use hyper::Method;

    #[test]
    fn routing_uses_path_segments_and_keeps_signed_queries_direct() {
        let empty = HeaderMap::new();
        for path in [
            "/a/b/issues?next=/archive/x",
            "/a/b/releases/download/v1/x?signature=example",
            "/a/b/info/refs?other=service=git-upload-pack",
        ] {
            assert!(matches!(
                decide_github_route(&Method::GET, "github.com", path, &empty),
                RouteDecision::Direct(_)
            ));
        }
    }

    #[test]
    fn test_route_security_and_classification() {
        let empty = HeaderMap::new();

        // 公开 Release 下载 -> Accelerate(GithubRelease)
        assert_eq!(
            decide_github_route(
                &Method::GET,
                "github.com",
                "/cli/cli/releases/download/v2.40.0/gh.zip",
                &empty
            ),
            RouteDecision::Accelerate(Capability::GithubRelease)
        );

        // Git must be explicitly opted into public mirror trust.
        assert_eq!(
            decide_github_route(
                &Method::GET,
                "github.com",
                "/octocat/Hello-World.git/info/refs?service=git-upload-pack",
                &empty
            ),
            RouteDecision::Direct("git-not-explicitly-public")
        );
        assert_eq!(
            decide_github_route(
                &Method::POST,
                "github.com",
                "/octocat/Hello-World.git/git-upload-pack",
                &empty
            ),
            RouteDecision::Direct("git-not-explicitly-public")
        );

        // Git push (git-receive-pack) -> 强制直连
        assert_eq!(
            decide_github_route(
                &Method::POST,
                "github.com",
                "/octocat/Hello-World.git/git-receive-pack",
                &empty
            ),
            RouteDecision::Direct("git-receive-pack-push")
        );

        // 携带 Authorization 或 Cookie -> 强制直连
        let mut with_auth = HeaderMap::new();
        with_auth.insert(AUTHORIZATION, HeaderValue::from_static("Bearer secret"));
        assert_eq!(
            decide_github_route(
                &Method::POST,
                "github.com",
                "/org/private.git/git-upload-pack",
                &with_auth
            ),
            RouteDecision::Direct("sensitive-auth-header")
        );

        let mut with_cookie = HeaderMap::new();
        with_cookie.insert(COOKIE, HeaderValue::from_static("user_session=abc"));
        assert_eq!(
            decide_github_route(
                &Method::GET,
                "github.com",
                "/org/repo/releases/download/v1/a.exe",
                &with_cookie
            ),
            RouteDecision::Direct("sensitive-auth-header")
        );

        // 普通网页 -> 直连
        assert_eq!(
            decide_github_route(&Method::GET, "github.com", "/octocat/Hello-World", &empty),
            RouteDecision::Direct("github-web-or-api")
        );
    }

    #[test]
    fn public_git_opt_in_never_overrides_credentials_or_other_repositories() {
        let repositories = ["octocat/hello-world".to_owned()].into_iter().collect();
        let mut headers = HeaderMap::new();
        let path = "/octocat/Hello-World.git/info/refs?service=git-upload-pack";
        assert_eq!(
            decide_with_public_repositories(
                &Method::GET,
                "github.com",
                path,
                &headers,
                &repositories
            ),
            RouteDecision::Accelerate(Capability::GitClone)
        );
        assert_eq!(
            decide_with_public_repositories(
                &Method::GET,
                "github.com",
                "/org/private.git/info/refs?service=git-upload-pack",
                &headers,
                &repositories
            ),
            RouteDecision::Direct("git-not-explicitly-public")
        );
        headers.insert("proxy-authorization", "Basic secret".parse().unwrap());
        assert_eq!(
            decide_with_public_repositories(
                &Method::GET,
                "github.com",
                path,
                &headers,
                &repositories
            ),
            RouteDecision::Direct("sensitive-auth-header")
        );
    }

    #[test]
    fn test_host_whitelist_and_port_normalization() {
        let empty = HeaderMap::new();

        // 带端口的主机必须能被正确归一化后匹配白名单
        assert_eq!(
            decide_github_route(
                &Method::GET,
                "github.com:443",
                "/a/b/releases/download/v1/x.zip",
                &empty
            ),
            RouteDecision::Accelerate(Capability::GithubRelease)
        );
        // 大小写不敏感
        assert_eq!(
            decide_github_route(&Method::GET, "GitHub.COM", "/a/b/archive/main.zip", &empty),
            RouteDecision::Accelerate(Capability::GithubRelease)
        );
        // 非白名单（含相似钓鱼域名）必须直连
        for host in [
            "evil-github.com",
            "github.com.evil.io",
            "gist.github.com",
            "api.github.com",
        ] {
            assert_eq!(
                decide_github_route(&Method::GET, host, "/a/b/releases/download/v1/x", &empty),
                RouteDecision::Direct("not-in-whitelist"),
                "host {host} must not be accelerated"
            );
        }
    }

    #[test]
    fn test_raw_and_codeload_classification() {
        let empty = HeaderMap::new();

        // raw 域名归 github-raw
        assert_eq!(
            decide_github_route(
                &Method::GET,
                "raw.githubusercontent.com",
                "/o/r/main/README.md",
                &empty
            ),
            RouteDecision::Accelerate(Capability::GithubRaw)
        );
        // github.com 的 /raw/ 路径归 github-raw
        assert_eq!(
            decide_github_route(&Method::GET, "github.com", "/o/r/raw/main/a.txt", &empty),
            RouteDecision::Accelerate(Capability::GithubRaw)
        );
        // codeload 与 release-assets 归 github-release
        for host in [
            "codeload.github.com",
            "release-assets.githubusercontent.com",
            "objects.githubusercontent.com",
        ] {
            assert_eq!(
                decide_github_route(&Method::GET, host, "/anything/here", &empty),
                RouteDecision::Accelerate(Capability::GithubRelease)
            );
        }
    }

    #[test]
    fn test_head_method_allowed_but_write_methods_direct() {
        let empty = HeaderMap::new();

        // HEAD 与 GET 等价，允许加速
        assert_eq!(
            decide_github_route(
                &Method::HEAD,
                "github.com",
                "/a/b/releases/download/v1/x.zip",
                &empty
            ),
            RouteDecision::Accelerate(Capability::GithubRelease)
        );
        // PUT / DELETE 等写方法必须直连
        for m in [Method::PUT, Method::DELETE, Method::PATCH] {
            assert_eq!(
                decide_github_route(&m, "github.com", "/a/b/archive/main.zip", &empty),
                RouteDecision::Direct("unsupported-method"),
                "method {m} must be direct"
            );
        }
    }

    #[test]
    fn test_github_api_paths_never_accelerated() {
        let empty = HeaderMap::new();
        // GitHub API 与网页路径不得进入加速池
        for path in [
            "/api/v3/repos/o/r",
            "/login",
            "/settings/tokens",
            "/o/r/issues/1",
            "/o/r/pulls",
        ] {
            let decision = decide_github_route(&Method::GET, "github.com", path, &empty);
            assert!(
                matches!(decision, RouteDecision::Direct(_)),
                "path {path} must be direct, got {decision:?}"
            );
        }
    }

    #[test]
    fn test_x_github_token_header_forces_direct() {
        let mut headers = HeaderMap::new();
        headers.insert("x-github-token", HeaderValue::from_static("tok"));
        assert_eq!(
            decide_github_route(
                &Method::GET,
                "github.com",
                "/o/private/releases/download/v1/a.zip",
                &headers
            ),
            RouteDecision::Direct("sensitive-auth-header")
        );
    }
}
