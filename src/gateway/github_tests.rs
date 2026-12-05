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
        decide_with_public_repositories(&Method::GET, "github.com", path, &headers, &repositories),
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
        decide_with_public_repositories(&Method::GET, "github.com", path, &headers, &repositories),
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
