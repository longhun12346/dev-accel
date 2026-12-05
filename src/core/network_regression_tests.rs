use super::*;
use crate::test_support::{
    http::{body, fixture},
    process,
};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::Response;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::{TcpListener, TcpStream};

struct Answers {
    answers: Vec<Vec<std::net::SocketAddr>>,
    calls: AtomicUsize,
}
impl Answers {
    fn private() -> Arc<Self> {
        Arc::new(Self {
            answers: vec![vec!["127.0.0.1:0".parse().unwrap()]],
            calls: AtomicUsize::new(0),
        })
    }
}
impl Resolve for Answers {
    fn resolve(&self, _: Name) -> Resolving {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let addresses = self.answers[call.min(self.answers.len() - 1)].clone();
        Box::pin(async move { Ok(Box::new(addresses.into_iter()) as Addrs) })
    }
}

#[tokio::test]
async fn dns_guard_rechecks_answers_and_rejects_mixed_or_empty_results() {
    let answers = Arc::new(Answers {
        answers: vec![
            vec!["8.8.8.8:0".parse().unwrap()],
            vec!["127.0.0.1:0".parse().unwrap()],
        ],
        calls: AtomicUsize::new(0),
    });
    let guard = PublicDns { inner: answers };
    assert!(guard.resolve("mirror.test".parse().unwrap()).await.is_ok());
    assert!(guard.resolve("mirror.test".parse().unwrap()).await.is_err());
    for addresses in [
        vec![],
        vec!["8.8.8.8:0".parse().unwrap(), "10.0.0.1:0".parse().unwrap()],
        vec![
            "[2606:4700:4700::1111]:0".parse().unwrap(),
            "[::ffff:127.0.0.1]:0".parse().unwrap(),
        ],
    ] {
        let guard = PublicDns {
            inner: Arc::new(Answers {
                answers: vec![addresses],
                calls: AtomicUsize::new(0),
            }),
        };
        assert!(guard.resolve("mirror.test".parse().unwrap()).await.is_err());
    }
}

#[test]
fn redirect_policy_validates_every_origin_and_scheme_boundary() {
    let public = Url::parse("https://mirror.example/start").unwrap();
    let local = Url::parse("http://127.0.0.1:1234/start").unwrap();
    for (target, origin, allowed) in [
        ("https://mirror.example/next", &public, true),
        ("http://mirror.example/next", &public, false),
        ("https://127.0.0.1/next", &public, false),
        ("https://localhost./next", &public, false),
        ("https://user:password@mirror.example/next", &public, false),
        ("https://mirror.example/next#fragment", &public, false),
        ("http://127.0.0.1:1234/next", &local, true),
        ("http://127.0.0.1:1235/next", &local, false),
    ] {
        assert_eq!(
            validate(&Url::parse(target).unwrap(), Some(origin)).is_ok(),
            allowed
        );
    }
}

#[tokio::test]
async fn proxy_matching_keeps_no_proxy_and_protocol_mismatch_on_guarded_dns() {
    if process::isolated(concat!(
        module_path!(),
        "::proxy_matching_keeps_no_proxy_and_protocol_mismatch_on_guarded_dns"
    )) {
        return;
    }
    for no_proxy in ["raw.githubusercontent.com", ".githubusercontent.com", "*"] {
        std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:1");
        std::env::set_var("NO_PROXY", no_proxy);
        let dns = Answers::private();
        let client = forwarding_client(Duration::from_secs(1))
            .unwrap()
            .with_dns_for_tests(dns.clone());
        assert!(client
            .get("https://raw.githubusercontent.com/a", true)
            .unwrap()
            .send()
            .await
            .is_err());
        assert_eq!(dns.calls.load(Ordering::SeqCst), 1);
    }
    let dns = Answers::private();
    let mut client = forwarding_client(Duration::from_secs(1))
        .unwrap()
        .with_dns_for_tests(dns.clone());
    client.matcher = Arc::new(
        hyper_util::client::proxy::matcher::Matcher::builder()
            .http("http://127.0.0.1:1")
            .build(),
    );
    assert!(client
        .get("https://raw.githubusercontent.com/a", true)
        .unwrap()
        .send()
        .await
        .is_err());
    assert_eq!(dns.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn trusted_origin_uses_the_configured_proxy_but_community_mirrors_do_not() {
    if process::isolated(concat!(
        module_path!(),
        "::trusted_origin_uses_the_configured_proxy_but_community_mirrors_do_not"
    )) {
        return;
    }
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let proxy = fixture(move |request| {
        seen.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request.method(), hyper::Method::CONNECT);
        assert_eq!(
            request.headers().get("proxy-authorization").unwrap(),
            "Basic cHJveHktdXNlcjpwcm94eS1wYXNzd29yZA=="
        );
        Response::builder()
            .status(407)
            .body(body(Bytes::new()))
            .unwrap()
    })
    .await;
    let proxy_url = proxy
        .url
        .replace("127.0.0.1", "proxy-user:proxy-password@localhost");
    let dns = Answers::private();
    let mut client = forwarding_client(Duration::from_secs(2))
        .unwrap()
        .with_dns_for_tests(dns.clone());
    client.matcher = Arc::new(
        hyper_util::client::proxy::matcher::Matcher::builder()
            .all(proxy_url)
            .build(),
    );
    assert!(client
        .get("https://raw.githubusercontent.com/a", true)
        .unwrap()
        .send()
        .await
        .is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        dns.calls.load(Ordering::SeqCst),
        0,
        "proxy host must use trusted proxy resolution"
    );
    assert!(client
        .get("https://mirror.example/a", true)
        .unwrap()
        .send()
        .await
        .is_err());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "never grant a community mirror enterprise proxy routing"
    );
    assert_eq!(dns.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn regression_no_proxy_keeps_private_dns_redirects_blocked() {
    if process::isolated(concat!(
        module_path!(),
        "::regression_no_proxy_keeps_private_dns_redirects_blocked"
    )) {
        return;
    }
    let private = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = private.local_addr().unwrap().port();
    let (contacted, mut contacts) = tokio::sync::mpsc::unbounded_channel();
    let observer = tokio::spawn(async move {
        while let Ok((socket, _)) = private.accept().await {
            contacted.send(()).unwrap();
            drop(socket);
        }
    });
    // Verify that this host really resolves locally. Otherwise a failed DNS
    // lookup would accidentally make a broken security policy look correct.
    let socket = tokio::time::timeout(
        Duration::from_secs(3),
        TcpStream::connect(("localhost.", port)),
    )
    .await
    .unwrap()
    .expect("localhost. must resolve to the test listener");
    drop(socket);
    tokio::time::timeout(Duration::from_secs(1), contacts.recv())
        .await
        .unwrap()
        .unwrap();

    let destination = format!("https://localhost.:{port}/private");
    let mirror = fixture(move |_| {
        Response::builder()
            .status(302)
            .header("location", &destination)
            .body(body(Bytes::new()))
            .unwrap()
    })
    .await;
    std::env::set_var("HTTP_PROXY", "http://127.0.0.1:1");
    std::env::set_var("NO_PROXY", "127.0.0.1,localhost.");
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        forwarding_client(Duration::from_secs(2))
            .unwrap()
            .get(&mirror.url, true)
            .unwrap()
            .send(),
    )
    .await
    .expect("forwarding regression must finish within its test budget");
    observer.abort();
    assert!(result.is_err(), "private redirects must be rejected");
    assert!(
        contacts.try_recv().is_err(),
        "NO_PROXY bypassed PublicDns and contacted a private TLS endpoint"
    );
}

#[tokio::test]
async fn progressing_download_outlives_its_stall_timeout() {
    if process::isolated(concat!(
        module_path!(),
        "::progressing_download_outlives_its_stall_timeout"
    )) {
        return;
    }
    let origin = fixture(|_| {
        let stream = futures_util::stream::unfold(0, |index| async move {
            if index == 10 {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            Some((
                Ok::<_, std::io::Error>(hyper::body::Frame::data(Bytes::from_static(b"x"))),
                index + 1,
            ))
        });
        Response::new(http_body_util::StreamBody::new(stream).boxed())
    })
    .await;
    let stall = Duration::from_millis(250);
    let started = std::time::Instant::now();
    let client = forwarding_client(stall).unwrap();
    let bytes = tokio::time::timeout(Duration::from_secs(3), async {
        client
            .get(&origin.url, true)
            .unwrap()
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
    })
    .await
    .expect("progressing download must finish");
    assert_eq!(bytes.as_ref(), b"xxxxxxxxxx");
    assert!(
        started.elapsed() > stall,
        "fixture must exceed the stall budget in total duration"
    );
}
