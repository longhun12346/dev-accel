//! Untrusted registry-provided URLs use reqwest's redirect and DNS hooks.
//! DNS validation happens on the exact addresses returned to the connector,
//! rather than a separate preflight lookup vulnerable to DNS rebinding.
use anyhow::{ensure, Result};
use reqwest::{
    dns::{Addrs, Name, Resolve, Resolving},
    Client, Url,
};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use super::github_ip::IpRouter;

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
struct SystemDns;
impl Resolve for SystemDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

struct PublicDns {
    inner: Arc<dyn Resolve>,
}
impl Default for PublicDns {
    fn default() -> Self {
        Self {
            inner: Arc::new(SystemDns),
        }
    }
}
impl PublicDns {
    /// 白名单 GitHub 域名优先走选路得到的固定 IP，其余域名仍走系统 DNS。
    /// 外层 `public_ip` 校验保持不变，选路结果同样要过这一关。
    fn routed(router: Arc<IpRouter>) -> Self {
        Self {
            inner: Arc::new(RouteDns { router }),
        }
    }
}
impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        let inner = self.inner.clone();
        Box::pin(async move {
            let addresses: Vec<_> = inner.resolve(name).await?.collect();
            if addresses.is_empty() || addresses.iter().any(|a| !public_ip(a.ip())) {
                return Err(std::io::Error::other("non-public upstream DNS address").into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// 选路解析器：命中 pin 就用固定 IP，否则原样交回系统 DNS。
///
/// 只替换 `PublicDns` 的 `inner`，所以"任一地址非公网即拒绝"的校验
/// 对选路结果同样生效；非白名单域名在 `IpRouter::pin` 首行就被挡掉。
struct RouteDns {
    router: Arc<IpRouter>,
}

impl Resolve for RouteDns {
    fn resolve(&self, name: Name) -> Resolving {
        let router = self.router.clone();
        let fallback = SystemDns;
        Box::pin(async move {
            if let Some(ip) = router.pin(name.as_str()).await {
                // 端口由 reqwest 的 connector 按 URL 补齐，这里与 SystemDns 保持一致
                let addr = SocketAddr::new(ip, 0);
                return Ok(Box::new(std::iter::once(addr)) as Addrs);
            }
            fallback.resolve(name).await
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
        let host = host.trim_end_matches('.');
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
    client_with_router(read, origin, redirects, None)
}

/// 同 [`client`]，但可以挂上 GitHub 选路解析器（镜像与仓库仍走系统 DNS）
pub(crate) fn client_with_router(
    read: Duration,
    origin: Option<&Url>,
    redirects: bool,
    router: Option<Arc<IpRouter>>,
) -> Result<Client> {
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
    let builder = Client::builder()
        .no_proxy()
        .redirect(policy)
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(read);
    let builder = match router {
        Some(router) => builder.dns_resolver(Arc::new(PublicDns::routed(router))),
        None => builder.dns_resolver(Arc::new(PublicDns::default())),
    };
    Ok(builder.build()?)
}

/// GitHub forwarding client (MITM + `/gh/` entry).
///
/// Unlike the registry client this keeps the user's proxy environment (corporate
/// egress proxies are common), but applies the same DNS / redirect guarding so a
/// compromised mirror cannot bounce the request into the local network.
/// `read` is again a stall timeout, never a total deadline.
pub(crate) fn forwarding_client(read: Duration) -> Result<ForwardingClient> {
    forwarding_client_with_router(read, None)
}

/// 同 [`forwarding_client`]，挂上 GitHub 选路解析器。
/// 命中可信出口代理的请求仍然完全绕过它（代理自己做解析）。
pub(crate) fn forwarding_client_with_router(
    read: Duration,
    router: Option<Arc<IpRouter>>,
) -> Result<ForwardingClient> {
    ForwardingClient::new(read, router)
}

#[derive(Clone, Eq, PartialEq, Hash)]
struct ProxyKey {
    uri: String,
    auth: Option<reqwest::header::HeaderValue>,
    redirects: bool,
}

/// Use the official proxy matcher (the same infrastructure reqwest uses).
/// A request which actually bypasses a proxy always uses PublicDns. A proxied
/// download pins its chosen egress proxy through redirects; it cannot silently
/// turn into an unguarded direct connection on a later NO_PROXY match.
#[derive(Clone)]
pub(crate) struct ForwardingClient {
    matcher: Arc<hyper_util::client::proxy::matcher::Matcher>,
    direct: Client,
    direct_no_redirect: Client,
    proxies: Arc<Mutex<HashMap<ProxyKey, Client>>>,
    read: Duration,
    #[cfg(test)]
    test_client: Option<Client>,
}

fn forwarding_policy(redirects: bool) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if !redirects {
            return attempt.stop();
        }
        if attempt.previous().len() >= 10
            || validate(attempt.url(), attempt.previous().first()).is_err()
        {
            return attempt.error("blocked upstream redirect");
        }
        attempt.follow()
    })
}

impl ForwardingClient {
    fn new(read: Duration, router: Option<Arc<IpRouter>>) -> Result<Self> {
        let build = |redirects| -> Result<Client> {
            let builder = Client::builder()
                .no_proxy()
                .redirect(forwarding_policy(redirects))
                .connect_timeout(Duration::from_secs(5))
                .read_timeout(read)
                .pool_idle_timeout(Duration::from_secs(60));
            let builder = match &router {
                Some(router) => {
                    builder.dns_resolver(Arc::new(PublicDns::routed(Arc::clone(router))))
                }
                None => builder.dns_resolver(Arc::new(PublicDns::default())),
            };
            Ok(builder.build()?)
        };
        Ok(Self {
            matcher: Arc::new(hyper_util::client::proxy::matcher::Matcher::from_system()),
            direct: build(true)?,
            direct_no_redirect: build(false)?,
            proxies: Arc::new(Mutex::new(HashMap::new())),
            read,
            #[cfg(test)]
            test_client: None,
        })
    }

    pub(crate) fn request(
        &self,
        method: reqwest::Method,
        url: &str,
        redirects: bool,
    ) -> Result<reqwest::RequestBuilder> {
        let target = Url::parse(url).map_err(|_| anyhow::anyhow!("invalid upstream URL"))?;
        // Numeric loopback is an explicit trusted configuration/test origin;
        // remote lists and /gh input separately reject such origins.
        validate(&target, Some(&target))?;
        #[cfg(test)]
        if let Some(client) = &self.test_client {
            return Ok(client.request(method, target));
        }
        let uri: hyper::Uri = target.as_str().parse()?;
        // Only the canonical upstream may use the user's trusted egress proxy.
        // Community mirrors (including their redirects) never get access to
        // enterprise proxy DNS / internal-network routing.
        let trusted_origin = target.port_or_known_default() == Some(443)
            && target
                .host_str()
                .and_then(crate::gateway::github::github_host)
                .is_some();
        let selected = trusted_origin
            .then(|| self.matcher.intercept(&uri))
            .flatten();
        let client = if let Some(proxy) = selected {
            let key = ProxyKey {
                uri: proxy.uri().to_string(),
                auth: proxy.basic_auth().cloned(),
                redirects,
            };
            let mut clients = self
                .proxies
                .lock()
                .map_err(|_| anyhow::anyhow!("proxy cache poisoned"))?;
            if let Some(client) = clients.get(&key) {
                client.clone()
            } else {
                let mut configured = reqwest::Proxy::all(&key.uri)?;
                if let Some(auth) = &key.auth {
                    configured = configured.custom_http_auth(auth.clone());
                }
                let client = Client::builder()
                    .proxy(configured)
                    .redirect(forwarding_policy(redirects))
                    .connect_timeout(Duration::from_secs(5))
                    .read_timeout(self.read)
                    .pool_idle_timeout(Duration::from_secs(60))
                    .build()?;
                clients.insert(key, client.clone());
                client
            }
        } else if redirects {
            self.direct.clone()
        } else {
            self.direct_no_redirect.clone()
        };
        Ok(client.request(method, target))
    }

    pub(crate) fn get(&self, url: &str, redirects: bool) -> Result<reqwest::RequestBuilder> {
        self.request(reqwest::Method::GET, url, redirects)
    }

    #[cfg(test)]
    pub(crate) fn for_tests(client: Client) -> Self {
        let mut result = Self::new(Duration::from_secs(60), None).unwrap();
        result.test_client = Some(client);
        result
    }

    #[cfg(test)]
    fn with_dns_for_tests(mut self, resolver: Arc<dyn Resolve>) -> Self {
        for redirects in [false, true] {
            let client = Client::builder()
                .no_proxy()
                .dns_resolver(Arc::new(PublicDns {
                    inner: resolver.clone(),
                }))
                .redirect(forwarding_policy(redirects))
                .connect_timeout(Duration::from_secs(1))
                .read_timeout(self.read)
                .build()
                .unwrap();
            if redirects {
                self.direct = client;
            } else {
                self.direct_no_redirect = client;
            }
        }
        self
    }
}

pub(crate) async fn bounded_bytes(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= limit,
            "upstream response too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
#[path = "network_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "network_regression_tests.rs"]
mod regression_tests;
