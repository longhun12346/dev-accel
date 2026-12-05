use super::*;

#[test]
fn rejects_malformed_repository_in_pull_scope() {
    assert_eq!(
        extract_pull_scope("/v2/library/nginx/manifests/latest").as_deref(),
        Some("repository:library/nginx:pull")
    );
    assert_eq!(
        extract_pull_scope("/v2/Library/Nginx/manifests/latest"),
        None
    );
    assert_eq!(extract_pull_scope("/v2/bad repo/manifests/latest"), None);
    assert_eq!(extract_pull_scope("/v2/../etc/manifests/latest"), None);
    assert_eq!(extract_pull_scope("/v2//manifests/latest"), None);
}

#[test]
fn test_extract_pull_scope() {
    assert_eq!(
        extract_pull_scope("/v2/library/hello-world/manifests/latest"),
        Some("repository:library/hello-world:pull".to_string())
    );
    assert_eq!(
        extract_pull_scope("/v2/alpine/git/blobs/sha256:abcdef"),
        Some("repository:alpine/git:pull".to_string())
    );
    assert_eq!(extract_pull_scope("/v2/"), None);
}

#[test]
fn test_extract_pull_scope_edge_cases() {
    // 带查询参数时必须只取路径部分
    assert_eq!(
        extract_pull_scope("/v2/lib/img/manifests/v1?ns=docker.io"),
        Some("repository:lib/img:pull".to_string())
    );
    // tags 端点
    assert_eq!(
        extract_pull_scope("/v2/lib/img/tags/list"),
        Some("repository:lib/img:pull".to_string())
    );
    // 非 v2 前缀、空仓库名、无匹配端点都必须返回 None
    assert_eq!(extract_pull_scope("/v1/lib/img/manifests/latest"), None);
    assert_eq!(extract_pull_scope("/v2//manifests/latest"), None);
    assert_eq!(extract_pull_scope("/v2/lib/img/unknown/x"), None);
    // 深层嵌套仓库名（含多个斜杠）必须完整保留
    assert_eq!(
        extract_pull_scope("/v2/a/b/c/manifests/latest"),
        Some("repository:a/b/c:pull".to_string())
    );
}

#[test]
fn short_lived_tokens_never_outlive_the_issuer_ttl() {
    assert_eq!(cache_lifetime(Some(0)), 0);
    assert_eq!(cache_lifetime(Some(3)), 3);
    assert!(cache_lifetime(None) <= 60);
    assert!(cache_lifetime(Some(3600)) <= 600);
}
