//! RFC 9110 §7.6.1: connection options name additional hop-by-hop fields.
pub fn end_to_end(headers: &hyper::HeaderMap) -> hyper::HeaderMap {
    let mut clean = end_to_end_response(headers);
    clean.remove("host");
    clean.remove("content-length");
    clean
}

pub fn end_to_end_response(headers: &hyper::HeaderMap) -> hyper::HeaderMap {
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
    ] {
        clean.remove(name);
    }
    clean
}
#[cfg(test)]
#[path = "headers_tests.rs"]
mod tests;
