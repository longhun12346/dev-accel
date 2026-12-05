use super::*;
#[tokio::test]
async fn private_realm_is_rejected_before_network_access() {
    let mut headers = HeaderMap::new();
    headers.insert(
        WWW_AUTHENTICATE,
        r#"Bearer realm="http://127.0.0.1:1/token""#.parse().unwrap(),
    );
    assert!(fetch(
        &headers,
        "repository:a/b:pull",
        "test",
        "https://registry.example"
    )
    .await
    .is_none());
}
#[test]
fn selects_bearer_and_preserves_query_fields() {
    let mut h = HeaderMap::new();
    h.append(WWW_AUTHENTICATE, "Basic realm=\"other\"".parse().unwrap());
    h.append(WWW_AUTHENTICATE, r#"bEaReR realm="https://registry.example/token?tenant=abc&scope=old",service="one,two&three""#.parse().unwrap());
    let url = token_url(&h, "repository:a/b:pull").unwrap();
    let pairs: Vec<_> = url.query_pairs().collect();
    assert_eq!(pairs.len(), 3);
    assert_eq!(pairs[0].1, "abc");
    assert_eq!(pairs[1].1, "repository:a/b:pull");
    assert_eq!(pairs[2].1, "one,two&three");
    assert!(token_url(&HeaderMap::new(), "scope").is_none());
}
