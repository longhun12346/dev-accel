//! 选路的 I/O 层：真实 DNS/DoH 采集、TCP+TLS 实测、固定 DNS 解析。
//!
//! 这里面每个函数都必需真实网络才能跑通，单测无法覆盖（NoTLS fixture、
//! 不允许打外网），因此**刻意**与 `github_ip.rs` 的决策逻辑分开存放，
//! 并在 `scripts/check-coverage.py` 里说明豁免理由。决策逻辑那部分
//! （合并、打分、预算、单飞、状态）是可测的，不该被这里的 I/O 拖低覆盖率。

use super::{
    local_candidates, merge_candidates, parse_doh_answers, status_is_usable, IpSource, Pin,
    ProbeFuture, RouteProbe, CANDIDATE_BUDGET, DNS_TIMEOUT, DOH_TIMEOUT, MEASURE_BODY_LIMIT,
    MEASURE_TIMEOUT, MIN_THROUGHPUT_SAMPLE,
};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;

pub(crate) struct LiveProbe;

impl RouteProbe for LiveProbe {
    fn candidates<'a>(&'a self, host: &'a str) -> ProbeFuture<'a, Vec<(IpAddr, IpSource)>> {
        Box::pin(async move {
            // 网络来源单独设预算：即使 DNS/DoH 全都慢，本地种子仍然可用
            let network = tokio::time::timeout(CANDIDATE_BUDGET, network_candidates(host))
                .await
                .unwrap_or_default();
            merge_candidates(network, local_candidates(host))
        })
    }

    fn measure<'a>(
        &'a self,
        host: &'a str,
        ip: IpAddr,
        source: IpSource,
    ) -> ProbeFuture<'a, Option<Pin>> {
        Box::pin(async move { measure(host, ip, source).await })
    }
}

async fn network_candidates(host: &str) -> Vec<(IpAddr, IpSource)> {
    let (system, doh) = tokio::join!(system_candidates(host), doh_candidates(host));
    system.into_iter().chain(doh).collect()
}

async fn system_candidates(host: &str) -> Vec<(IpAddr, IpSource)> {
    let lookup = tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((host, 443))).await;
    match lookup {
        Ok(Ok(addrs)) => addrs.map(|addr| (addr.ip(), IpSource::SystemDns)).collect(),
        _ => Vec::new(),
    }
}

/// DoH 结果同样只是候选，必须过实测；两个服务商**并发**查询。
///
/// 串行版本最坏要等 2 个 4s，比连接超时还长，正是那条放大回路的源头。
async fn doh_candidates(host: &str) -> Vec<(IpAddr, IpSource)> {
    let client = match reqwest::Client::builder()
        .no_proxy()
        .timeout(DOH_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(_) => return Vec::new(),
    };
    // A 与 AAAA 都要查：真机上 github.com 的 IPv4 全被墙、IPv6 才是通的，
    // 而有些本地解析器会直接吞掉 AAAA，只靠系统 DNS 拿不到 IPv6 候选。
    //
    // 服务商也要多几家：不同解析商给出的边缘 IP 完全不同（实测阿里给出的
    // 那一组在某些时段整组不可用，而腾讯/thunders 给出的另一组还能连），
    // 只问两家等于把候选池锁死在两家看到的地址里。
    let cloudflare_v4 = format!("https://1.1.1.1/dns-query?name={host}&type=A");
    let cloudflare_v6 = format!("https://1.1.1.1/dns-query?name={host}&type=AAAA");
    let alidns_v4 = format!("https://dns.alidns.com/resolve?name={host}&type=A");
    let alidns_v6 = format!("https://dns.alidns.com/resolve?name={host}&type=AAAA");
    let dnspod_v4 = format!("https://doh.pub/dns-query?name={host}&type=A");
    let dnspod_v6 = format!("https://doh.pub/dns-query?name={host}&type=AAAA");
    let google_v4 = format!("https://dns.google/resolve?name={host}&type=A");
    let google_v6 = format!("https://dns.google/resolve?name={host}&type=AAAA");
    let (cf4, cf6, ali4, ali6, dp4, dp6, g4, g6) = tokio::join!(
        doh_query(&client, &cloudflare_v4),
        doh_query(&client, &cloudflare_v6),
        doh_query(&client, &alidns_v4),
        doh_query(&client, &alidns_v6),
        doh_query(&client, &dnspod_v4),
        doh_query(&client, &dnspod_v6),
        doh_query(&client, &google_v4),
        doh_query(&client, &google_v6),
    );
    cf4.into_iter()
        .chain(cf6)
        .chain(ali4)
        .chain(ali6)
        .chain(dp4)
        .chain(dp6)
        .chain(g4)
        .chain(g6)
        .map(|ip| (ip, IpSource::Doh))
        .collect()
}

async fn doh_query(client: &reqwest::Client, url: &str) -> Vec<IpAddr> {
    let Ok(resp) = client
        .get(url)
        .header("accept", "application/dns-json")
        .send()
        .await
    else {
        return Vec::new();
    };
    let Ok(body) = resp.text().await else {
        return Vec::new();
    };
    parse_doh_answers(&body)
}

/// 用固定 DNS 的临时 client 实测单个候选：证书仍按 `host` 校验
pub(crate) async fn measure(host: &str, ip: IpAddr, source: IpSource) -> Option<Pin> {
    let started = Instant::now();
    let tcp = tokio::time::timeout(
        MEASURE_TIMEOUT,
        tokio::net::TcpStream::connect(SocketAddr::new(ip, 443)),
    )
    .await
    .ok()?
    .ok()?;
    let connect_ms = started.elapsed().as_millis() as u64;
    drop(tcp);

    let client = reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(Arc::new(FixedDns(ip)))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(MEASURE_TIMEOUT)
        .read_timeout(MEASURE_TIMEOUT)
        // 这里的总时限是刻意的：选路只测"首包能不能来"，不做长传输
        .timeout(MEASURE_TIMEOUT)
        .build()
        .ok()?;
    let first = Instant::now();
    let mut resp = client
        .get(format!("https://{host}/"))
        .header(reqwest::header::RANGE, "bytes=0-32767")
        .send()
        .await
        .ok()?;
    let first_byte_ms = first.elapsed().as_millis() as u64;
    // 状态码是候选身份的第二个证据：连得上、首包也来了，但对面根本不是这个站点
    // （4xx/5xx），钉上去只会把域名打坏。
    if !status_is_usable(host, resp.status().as_u16()) {
        return None;
    }

    let mut read = 0usize;
    let body_started = Instant::now();
    while let Ok(Some(chunk)) = resp.chunk().await {
        read += chunk.len();
        if read >= MEASURE_BODY_LIMIT || body_started.elapsed() >= MEASURE_TIMEOUT {
            break;
        }
    }
    let elapsed = body_started.elapsed();
    let throughput_bps = (read >= MIN_THROUGHPUT_SAMPLE)
        .then(|| {
            (read as u64)
                .saturating_mul(8)
                .saturating_mul(1000)
                .checked_div(elapsed.as_millis().max(1) as u64)
        })
        .flatten();

    Some(Pin {
        ip,
        source,
        connect_ms,
        first_byte_ms,
        throughput_bps,
        measured_at: Instant::now(),
    })
}

/// 把候选 IP 钉死给 reqwest 用：TLS 的 SNI 与证书校验仍然按原域名进行
pub(crate) struct FixedDns(pub(crate) IpAddr);

impl Resolve for FixedDns {
    fn resolve(&self, _name: Name) -> Resolving {
        // 端口由 reqwest 的 connector 按 URL 补齐（与 SystemDns 一致）
        let addr = SocketAddr::new(self.0, 0);
        Box::pin(async move { Ok(Box::new(std::iter::once(addr)) as Addrs) })
    }
}
