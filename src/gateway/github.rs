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
        || headers.contains_key(hyper::header::COOKIE)
        || headers.contains_key("x-github-token")
}

/// 对发往 GitHub 白名单域名的 HTTP 请求做路由决策
pub fn decide_github_route(
    method: &hyper::Method,
    host: &str,
    path_and_query: &str,
    headers: &HeaderMap,
) -> RouteDecision {
    if has_sensitive_auth(headers) {
        return RouteDecision::Direct("sensitive-auth-header");
    }

    let host_lower = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    if !GITHUB_WHITELIST_HOSTS.contains(&host_lower.as_str()) {
        return RouteDecision::Direct("not-in-whitelist");
    }

    // 严禁代理 Git 写操作 (push)
    if path_and_query.contains("git-receive-pack") {
        return RouteDecision::Direct("git-receive-pack-push");
    }

    // Git 公开仓库 clone / fetch
    if host_lower == "github.com" {
        let is_git_info_refs = *method == hyper::Method::GET
            && path_and_query.contains("/info/refs")
            && path_and_query.contains("service=git-upload-pack");
        let is_git_upload_pack =
            *method == hyper::Method::POST && path_and_query.ends_with("/git-upload-pack");

        if is_git_info_refs || is_git_upload_pack {
            return RouteDecision::Accelerate(Capability::GitClone);
        }

        // Release / Archive / Raw 下载路径
        if *method == hyper::Method::GET || *method == hyper::Method::HEAD {
            if path_and_query.contains("/releases/download/")
                || path_and_query.contains("/archive/")
            {
                return RouteDecision::Accelerate(Capability::GithubRelease);
            }
            if path_and_query.contains("/raw/") {
                return RouteDecision::Accelerate(Capability::GithubRaw);
            }
        }
        return RouteDecision::Direct("github-web-or-api");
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

        // 公开 Git clone info/refs & POST git-upload-pack -> Accelerate(GitClone)
        assert_eq!(
            decide_github_route(
                &Method::GET,
                "github.com",
                "/octocat/Hello-World.git/info/refs?service=git-upload-pack",
                &empty
            ),
            RouteDecision::Accelerate(Capability::GitClone)
        );
        assert_eq!(
            decide_github_route(
                &Method::POST,
                "github.com",
                "/octocat/Hello-World.git/git-upload-pack",
                &empty
            ),
            RouteDecision::Accelerate(Capability::GitClone)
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
}
