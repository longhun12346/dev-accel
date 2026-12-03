//! Untrusted registry-provided URLs use reqwest's redirect and DNS hooks.
//! DNS validation happens on the exact addresses returned to the connector,
//! rather than a separate preflight lookup vulnerable to DNS rebinding.
use anyhow::{ensure, Result};
use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    Client, Url,
};
use std::{net::IpAddr, sync::Arc, time::Duration};

fn public_ip(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        other => other,
    };
    !ip.is_multicast() && ip_network::IpNetwork::from(ip).is_global()
}

#[derive(Debug)]
struct PublicDns;
impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            if addresses.is_empty() || addresses.iter().any(|a| !public_ip(a.ip())) {
                return Err(std::io::Error::other("non-public upstream DNS address").into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Only an explicitly configured numeric loopback registry may refer back to
/// its own origin. Public registries cannot opt into local-network access.
pub(crate) fn validate(url: &Url, origin: Option<&Url>) -> Result<()> {
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "invalid upstream URL"
    );
    let same_local_origin = origin.is_some_and(|base| {
        base.host_str()
            .and_then(|h| h.trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback())
            && url.origin() == base.origin()
    });
    ensure!(
        url.scheme() == "https" || (same_local_origin && url.scheme() == "http"),
        "upstream requires HTTPS"
    );
    let host = url
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("missing upstream host"))?;
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        ensure!(
            public_ip(ip) || same_local_origin,
            "non-public upstream address"
        );
    } else {
        ensure!(
            host != "localhost" && !host.ends_with(".localhost"),
            "local upstream host"
        );
    }
    Ok(())
}

/// Registry / probe client.
///
/// `read` is a **stall timeout** (maximum gap between two body chunks), not a
/// total request deadline: large layer / asset downloads legitimately take
/// minutes, and a total deadline would cut the stream mid-transfer.
pub(crate) fn client(read: Duration, origin: Option<&Url>, redirects: bool) -> Result<Client> {
    let origin = origin.cloned();
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if !redirects {
            return attempt.stop();
        }
        if attempt.previous().len() >= 10 || validate(attempt.url(), origin.as_ref()).is_err() {
            return attempt.error("blocked upstream redirect");
        }
        attempt.follow()
    });
    Ok(Client::builder()
        .no_proxy()
        .dns_resolver(Arc::new(PublicDns))
        .redirect(policy)
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(read)
        .build()?)
}

/// GitHub forwarding client (MITM + `/gh/` entry).
///
/// Unlike the registry client this keeps the user's proxy environment (corporate
/// egress proxies are common), but applies the same DNS / redirect guarding so a
/// compromised mirror cannot bounce the request into the local network.
/// `read` is again a stall timeout, never a total deadline.
pub(crate) fn forwarding_client(read: Duration) -> Result<Client> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        let same_origin = attempt
            .previous()
            .first()
            .is_some_and(|first| first.origin() == attempt.url().origin());
        if same_origin || validate(attempt.url(), None).is_ok() {
            attempt.follow()
        } else {
            attempt.error("blocked upstream redirect")
        }
    });
    let mut builder = Client::builder().redirect(policy);
    // When an egress proxy is configured the proxy host itself is usually an
    // internal name that our public resolver cannot resolve, and the proxy is
    // the component doing the outbound connection; pinning DNS there would
    // break corporate networks without adding SSRF protection.
    if !proxy_configured() {
        builder = builder.dns_resolver(Arc::new(PublicDns));
    }
    Ok(builder
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(read)
        .pool_idle_timeout(Duration::from_secs(60))
        .build()?)
}

fn proxy_configured() -> bool {
    [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
}

pub(crate) async fn bounded_bytes(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= limit,
            "upstream response too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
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
        assert!(PublicDns
            .resolve("localhost".parse().unwrap())
            .await
            .is_err());
    }
}
