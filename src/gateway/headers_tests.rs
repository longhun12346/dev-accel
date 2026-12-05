use super::*;
#[test]
fn removes_proxy_credentials_and_connection_named_fields() {
    let mut headers = hyper::HeaderMap::new();
    headers.insert("proxy-authorization", "Basic secret".parse().unwrap());
    headers.insert("connection", "keep-alive, x-private".parse().unwrap());
    headers.insert("x-private", "secret".parse().unwrap());
    headers.insert("range", "bytes=0-3".parse().unwrap());
    let cleaned = end_to_end(&headers);
    assert_eq!(cleaned.len(), 1);
    assert!(cleaned.contains_key("range"));
}
