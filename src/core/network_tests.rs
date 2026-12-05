use super::*;
#[test]
fn rejects_private_literal_and_redirect_destinations() {
    for host in [
        "127.0.0.1",
        "10.0.0.1",
        "169.254.169.254",
        "192.168.1.1",
        "localhost",
        "[::1]",
        "[::ffff:127.0.0.1]",
        "[fc00::1]",
        "[fe80::1]",
        "[ff02::1]",
        "[::ffff:10.0.0.1]",
    ] {
        assert!(
            validate(&Url::parse(&format!("https://{host}/token")).unwrap(), None).is_err(),
            "{host}"
        );
    }
    assert!(validate(&Url::parse("http://example.com/token").unwrap(), None).is_err());
    assert!(validate(&Url::parse("https://example.com/token").unwrap(), None).is_ok());
    let origin = Url::parse("http://127.0.0.1:1234/v2/").unwrap();
    assert!(validate(&origin.join("/token").unwrap(), Some(&origin)).is_ok());
    assert!(validate(
        &Url::parse("http://127.0.0.1:1235/token").unwrap(),
        Some(&origin)
    )
    .is_err());
}
#[tokio::test]
async fn redirects_cannot_escape_explicit_local_origin() {
    use hyper::{server::conn::http1, service::service_fn, Request, Response};
    use hyper_util::rt::TokioIo;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let url = Url::parse(&format!("http://{}/token", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        http1::Builder::new()
            .serve_connection(
                TokioIo::new(stream),
                service_fn(|_: Request<hyper::body::Incoming>| async {
                    Ok::<_, std::convert::Infallible>(
                        Response::builder()
                            .status(302)
                            .header("location", "http://127.0.0.1:1/private")
                            .body(http_body_util::Full::new(bytes::Bytes::new()))
                            .unwrap(),
                    )
                }),
            )
            .await
            .unwrap();
    });
    assert!(client(Duration::from_secs(2), Some(&url), true)
        .unwrap()
        .get(url)
        .send()
        .await
        .is_err());
    task.await.unwrap();
}
#[tokio::test]
async fn rejects_private_dns_resolution() {
    assert!(PublicDns::default()
        .resolve("localhost".parse().unwrap())
        .await
        .is_err());
}
