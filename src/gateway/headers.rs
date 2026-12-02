//! RFC 9110 §7.6.1: connection options name additional hop-by-hop fields.
pub fn end_to_end(headers: &hyper::HeaderMap) -> hyper::HeaderMap {
    let mut clean = headers.clone();
    for value in headers.get_all(hyper::header::CONNECTION) {
        if let Ok(value) = value.to_str() {
            for option in value.split(',').map(str::trim) {
                clean.remove(option);
            }
        }
    }
    for name in [
        "connection",
        "proxy-connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "host",
        "content-length",
    ] {
        clean.remove(name);
    }
    clean
}
#[cfg(test)]
mod tests {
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
}
