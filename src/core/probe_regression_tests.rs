use super::*;
use crate::test_support::{
    http::{body, fixture},
    process,
};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::{body::Frame, Response};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

macro_rules! isolate {
    ($test:ident) => {
        if process::isolated(concat!(module_path!(), "::", stringify!($test))) {
            return;
        }
    };
}

async fn assert_redirect_cannot_access_another_local_origin(cap: Capability) {
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let payload = match cap {
        Capability::GithubRaw => Bytes::from_static(b"Hello World!"),
        Capability::GitClone => Bytes::from_static(b"001e# service=git-upload-pack\n0000"),
        Capability::GithubRelease => {
            let mut sample = vec![0; 65_536];
            sample[..2].copy_from_slice(b"MZ");
            Bytes::from(sample)
        }
        _ => unreachable!(),
    };
    let private = fixture(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Response::builder()
            .header(
                "content-type",
                "application/x-git-upload-pack-advertisement",
            )
            .body(body(payload.clone()))
            .unwrap()
    })
    .await;
    let location = format!("{}/private", private.url);
    let mirror = fixture(move |_| {
        Response::builder()
            .status(302)
            .header("location", &location)
            .body(body(Bytes::new()))
            .unwrap()
    })
    .await;
    let node = MirrorNode::new("redirect", &mirror.url, "test", [cap]);
    let outcome = Prober::new(Duration::from_secs(2))
        .unwrap()
        .probe(&node, cap)
        .await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "an untrusted mirror redirect must not contact another local origin"
    );
    assert!(
        !outcome.ok,
        "a blocked redirect must not be a successful probe"
    );
}

#[tokio::test]
async fn regression_raw_probe_blocks_private_redirects() {
    isolate!(regression_raw_probe_blocks_private_redirects);
    assert_redirect_cannot_access_another_local_origin(Capability::GithubRaw).await;
}

#[tokio::test]
async fn regression_git_probe_blocks_private_redirects() {
    isolate!(regression_git_probe_blocks_private_redirects);
    assert_redirect_cannot_access_another_local_origin(Capability::GitClone).await;
}

#[tokio::test]
async fn regression_release_probe_blocks_private_redirects() {
    isolate!(regression_release_probe_blocks_private_redirects);
    assert_redirect_cannot_access_another_local_origin(Capability::GithubRelease).await;
}

#[tokio::test]
async fn configured_loopback_raw_origin_remains_probeable() {
    isolate!(configured_loopback_raw_origin_remains_probeable);
    let mirror = fixture(|_| Response::new(body(Bytes::from_static(b"Hello World!")))).await;
    let outcome = Prober::new(Duration::from_secs(2))
        .unwrap()
        .probe(
            &MirrorNode::new("local", &mirror.url, "test", [Capability::GithubRaw]),
            Capability::GithubRaw,
        )
        .await;
    assert!(
        outcome.ok,
        "do not fix redirect guarding by rejecting every local fixture"
    );
}

#[tokio::test]
async fn configured_loopback_registry_origin_remains_probeable() {
    isolate!(configured_loopback_registry_origin_remains_probeable);
    let mirror = fixture(|request| {
        let payload = if request.uri().path() == "/v2/" {
            b"{}".as_slice()
        } else {
            b"{\"schemaVersion\":2}".as_slice()
        };
        Response::new(body(Bytes::from_static(payload)))
    })
    .await;
    let outcome = Prober::new(Duration::from_secs(2))
        .unwrap()
        .probe(
            &MirrorNode::new(
                "local-registry",
                &mirror.url,
                "test",
                [Capability::DockerRegistry],
            ),
            Capability::DockerRegistry,
        )
        .await;
    assert!(
        outcome.ok,
        "metadata deadlines must not reject healthy explicit local registries"
    );
}

async fn assert_probe_does_not_buffer_an_entire_large_response(cap: Capability) {
    const CHUNK_BYTES: usize = 16 * 1024;
    const CHUNKS: usize = 512; // Stream 8 MiB without allocating an 8 MiB fixture.
    const MAX_EMITTED_BYTES: usize = 512 * 1024; // Allows HTTP connector prefetch.
    let emitted = Arc::new(AtomicUsize::new(0));
    let seen = emitted.clone();
    let mut payload = vec![b'x'; CHUNK_BYTES];
    if cap == Capability::GitClone {
        let prefix = b"001e# service=git-upload-pack\n0000";
        payload[..prefix.len()].copy_from_slice(prefix);
    }
    let payload = Bytes::from(payload);
    let mirror = fixture(move |_| {
        let seen = seen.clone();
        let payload = payload.clone();
        let stream = futures_util::stream::unfold(0, move |index| {
            let seen = seen.clone();
            let payload = payload.clone();
            async move {
                if index == CHUNKS {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
                seen.fetch_add(CHUNK_BYTES, Ordering::SeqCst);
                Some((Ok::<_, std::io::Error>(Frame::data(payload)), index + 1))
            }
        });
        Response::builder()
            .header(
                "content-type",
                "application/x-git-upload-pack-advertisement",
            )
            .body(http_body_util::StreamBody::new(stream).boxed())
            .unwrap()
    })
    .await;
    let started = Instant::now();
    let outcome = Prober::new(Duration::from_secs(15))
        .unwrap()
        .probe(&MirrorNode::new("large", &mirror.url, "test", [cap]), cap)
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "bounded sampling must finish promptly, not merely wait for the request timeout"
    );
    let bytes = emitted.load(Ordering::SeqCst);
    assert!(bytes > 0, "fixture must actually deliver data");
    assert!(
        bytes <= MAX_EMITTED_BYTES,
        "metadata probe consumed {bytes} bytes instead of stopping after a bounded sample"
    );
    if cap == Capability::GithubRaw {
        assert!(
            !outcome.ok,
            "an oversized fake README cannot be a healthy raw mirror"
        );
    }
}

#[tokio::test]
async fn regression_raw_probe_has_a_response_body_budget() {
    isolate!(regression_raw_probe_has_a_response_body_budget);
    assert_probe_does_not_buffer_an_entire_large_response(Capability::GithubRaw).await;
}

#[tokio::test]
async fn regression_git_probe_has_a_response_body_budget() {
    isolate!(regression_git_probe_has_a_response_body_budget);
    assert_probe_does_not_buffer_an_entire_large_response(Capability::GitClone).await;
}

#[tokio::test]
async fn regression_registry_metadata_has_an_overall_deadline() {
    isolate!(regression_registry_metadata_has_an_overall_deadline);
    let manifests = Arc::new(AtomicUsize::new(0));
    let chunks = Arc::new(AtomicUsize::new(0));
    let manifest_seen = manifests.clone();
    let chunk_seen = chunks.clone();
    let mirror = fixture(move |request| {
        if request.uri().path() == "/v2/" {
            return Response::new(body(Bytes::from_static(b"{}")));
        }
        manifest_seen.fetch_add(1, Ordering::SeqCst);
        let parts: Vec<&'static [u8]> = vec![b"{", b"\"schemaVersion\"", b":", b"2", b"}"];
        let seen = chunk_seen.clone();
        let stream = futures_util::stream::unfold(parts.into_iter(), move |mut parts| {
            let seen = seen.clone();
            async move {
                let part = parts.next()?;
                tokio::time::sleep(Duration::from_secs(2)).await;
                seen.fetch_add(1, Ordering::SeqCst);
                Some((
                    Ok::<_, std::io::Error>(Frame::data(Bytes::from_static(part))),
                    parts,
                ))
            }
        });
        Response::new(http_body_util::StreamBody::new(stream).boxed())
    })
    .await;
    let budget = Duration::from_secs(8);
    let started = Instant::now();
    let outcome = tokio::time::timeout(
        Duration::from_secs(13),
        Prober::new(budget).unwrap().probe(
            &MirrorNode::new("slow", &mirror.url, "test", [Capability::DockerRegistry]),
            Capability::DockerRegistry,
        ),
    )
    .await
    .expect("test must not hang even when the metadata deadline is missing");
    assert_eq!(manifests.load(Ordering::SeqCst), 1);
    assert!(
        started.elapsed() <= budget + Duration::from_secs(1),
        "metadata must stop at its total deadline even while body chunks continue arriving"
    );
    assert!(
        chunks.load(Ordering::SeqCst) < 5,
        "the probe must stop before the over-budget body completes"
    );
    assert!(
        !outcome.ok,
        "metadata completed after its deadline must not be healthy"
    );
}

#[tokio::test]
async fn probe_payload_and_http_failure_matrix_is_content_aware() {
    isolate!(probe_payload_and_http_failure_matrix_is_content_aware);
    for cap in [
        Capability::GithubRelease,
        Capability::GithubRaw,
        Capability::GitClone,
    ] {
        let valid = match cap {
            Capability::GithubRelease => {
                let mut bytes = vec![0; 65_536];
                bytes[..2].copy_from_slice(b"MZ");
                bytes
            }
            Capability::GithubRaw => b"Hello World!\n".to_vec(),
            Capability::GitClone => b"001e# service=git-upload-pack\n0000".to_vec(),
            _ => unreachable!(),
        };
        for (code, bytes, content_type, expected, reason) in [
            (
                200,
                valid.clone(),
                "application/x-git-upload-pack-advertisement",
                true,
                "",
            ),
            (429, valid.clone(), "text/plain", false, "rate-limited"),
            (503, valid.clone(), "text/plain", false, "http-"),
            (
                200,
                b"fake success".to_vec(),
                "text/plain",
                false,
                if cap == Capability::GitClone {
                    "invalid-git"
                } else {
                    "fake-200"
                },
            ),
        ] {
            let mirror = fixture(move |_| {
                Response::builder()
                    .status(code)
                    .header("content-type", content_type)
                    .body(body(Bytes::from(bytes.clone())))
                    .unwrap()
            })
            .await;
            let outcome = Prober::new(Duration::from_secs(2))
                .unwrap()
                .probe(&MirrorNode::new("matrix", &mirror.url, "test", [cap]), cap)
                .await;
            assert_eq!(outcome.ok, expected);
            if !expected {
                assert!(outcome.reason.unwrap().starts_with(reason));
            }
        }
        let invalid = MirrorNode::new("invalid", "ftp://not-an-upstream", "test", [cap]);
        assert!(
            !Prober::new(Duration::from_secs(1))
                .unwrap()
                .probe(&invalid, cap)
                .await
                .ok
        );
    }
}

#[tokio::test]
async fn registry_probe_authentication_and_manifest_failure_matrix() {
    isolate!(registry_probe_authentication_and_manifest_failure_matrix);
    for (v2, manifest, token, expected) in [
        (200, 200, true, true),
        (401, 200, true, true),
        (401, 200, false, false),
        (429, 200, true, false),
        (503, 200, true, false),
        (302, 200, true, false),
        (200, 429, true, false),
        (200, 503, true, false),
        (200, 200, false, false),
    ] {
        let origin = Arc::new(std::sync::Mutex::new(String::new()));
        let base = origin.clone();
        let mirror = fixture(move |request| {
            let mut response = Response::builder();
            let payload = match request.uri().path() {
                "/v2/" => {
                    response = response.status(v2);
                    if v2 == 401 {
                        response = response.header(
                            "www-authenticate",
                            format!(
                                "Bearer realm=\"{}/token\",service=\"fixture\"",
                                base.lock().unwrap()
                            ),
                        );
                    }
                    b"{}".as_slice()
                }
                "/token" => {
                    if token {
                        b"{\"token\":\"fixture-token\"}".as_slice()
                    } else {
                        b"{}".as_slice()
                    }
                }
                _ => {
                    if v2 == 401 {
                        assert_eq!(
                            request.headers().get("authorization").unwrap(),
                            "Bearer fixture-token"
                        );
                    }
                    response = response.status(manifest);
                    if token {
                        b"{\"schemaVersion\":2}".as_slice()
                    } else {
                        b"{\"not-a-manifest\":true}".as_slice()
                    }
                }
            };
            response.body(body(Bytes::from_static(payload))).unwrap()
        })
        .await;
        *origin.lock().unwrap() = mirror.url.clone();
        let outcome = Prober::new(Duration::from_secs(2))
            .unwrap()
            .probe(
                &MirrorNode::new(
                    "registry",
                    &mirror.url,
                    "test",
                    [Capability::DockerRegistry],
                ),
                Capability::DockerRegistry,
            )
            .await;
        assert_eq!(outcome.ok, expected);
    }
}

#[tokio::test]
async fn request_failures_are_classified_without_echoing_sensitive_urls() {
    isolate!(request_failures_are_classified_without_echoing_sensitive_urls);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let endpoint = format!("https://{}", listener.local_addr().unwrap());
    // Accept then close during TLS negotiation, rather than relying on the
    // OS/firewall timing of a SYN to an unused port.
    let rejecting = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            drop(socket);
        }
    });
    for cap in [
        Capability::GithubRelease,
        Capability::GithubRaw,
        Capability::GitClone,
        Capability::DockerRegistry,
    ] {
        let outcome = Prober::new(Duration::from_secs(2))
            .unwrap()
            .probe(&MirrorNode::new("closed", &endpoint, "test", [cap]), cap)
            .await;
        assert!(!outcome.ok);
        assert_eq!(outcome.reason.as_deref(), Some("connect-err"));
    }
    rejecting.abort();
    let error = reqwest::Client::new()
        .get("not a URL")
        .send()
        .await
        .unwrap_err();
    assert_eq!(short_err(&error), "request-err");
    struct SlowDns;
    impl reqwest::dns::Resolve for SlowDns {
        fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Err(std::io::Error::other("fixture timeout").into())
            })
        }
    }
    let error = reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(Arc::new(SlowDns))
        .timeout(Duration::from_millis(10))
        .build()
        .unwrap()
        .get("https://timeout.invalid/")
        .send()
        .await
        .unwrap_err();
    assert_eq!(short_err(&error), "timeout");
}
