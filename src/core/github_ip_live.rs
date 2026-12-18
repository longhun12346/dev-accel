//! 选路的 I/O 层：真实 DNS/DoH 采集、TCP+TLS 实测、固定 DNS 解析。
//!
//! 这里面每个函数都必需真实网络才能跑通，单测无法覆盖（NoTLS fixture、
//! 不允许打外网），因此**刻意**与 `github_ip.rs` 的决策逻辑分开存放，
//! 并在 `scripts/check-coverage.py` 里说明豁免理由。决策逻辑那部分
//! （合并、打分、预算、单飞、状态）是可测的，不该被这里的 I/O 拖低覆盖率。

use super::{
    local_candidates, merge_candidates, parse_doh_answers, status_is_usable, IpSource, Pin,
    ProbeFuture, RouteProbe, CANDIDATE_BUDGET, DNS_TIMEOUT, DOH_TIMEOUT, MEASURE_DEEP_BUDGET,
    MEASURE_DEEP_LIMIT, MEASURE_SHALLOW_LIMIT, MEASURE_TIMEOUT, MIN_THROUGHPUT_SAMPLE,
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

    fn measure_deep<'a>(&'a self, host: &'a str, base: &'a Pin) -> ProbeFuture<'a, Option<Pin>> {
        Box::pin(async move { measure_deep(host, base).await })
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

/// 用固定 DNS 的临时 client 实测单个候选（粗筛）：连得上、首包来了、对面是它。
///
/// 这一轮刻意只读 8KiB：它要服务十几个候选，任务是「筛掉死地址与冒名地址」，
/// 不是量带宽。带宽交给 `measure_deep` 在前几名上单独做。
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

    let (status, first_byte_ms, _, _) =
        fetch(host, ip, MEASURE_SHALLOW_LIMIT, MEASURE_TIMEOUT).await?;
    // 状态码是候选身份的第二个证据：连得上、首包也来了，但对面根本不是这个站点
    // （4xx/5xx），钉上去只会把域名打坏。
    if !status_is_usable(host, status) {
        return None;
    }
    Some(Pin {
        ip,
        source,
        connect_ms,
        first_byte_ms,
        // 8KiB 样本量不出可信吞吐，留空交给第二轮
        throughput_bps: None,
        measured_at: Instant::now(),
    })
}

/// 第二轮：在粗筛入围的地址上连续拉一段，量它**长传**能跑多快。
///
/// 真机上这条差别是决定性的：同一个时刻，`github.com` 的首 32KiB 都能跑
/// 40KB/s 上下，但整页 157KB 下载速度从 7KB/s 到 50KB/s 差了七倍，
/// 而用户感知的正是后者——只按首包挑 IP，打开页面就要十几秒。
pub(crate) async fn measure_deep(host: &str, base: &Pin) -> Option<Pin> {
    let (status, first_byte_ms, read, elapsed) =
        fetch(host, base.ip, MEASURE_DEEP_LIMIT, MEASURE_DEEP_BUDGET).await?;
    if !status_is_usable(host, status) {
        return None;
    }
    // 样本不足就不猜：宁可让这个候选没有吞吐值（选优时排在有值之后），
    // 也不能把一个 8KiB 的瞬时速度当成带宽
    if read < MIN_THROUGHPUT_SAMPLE {
        return None;
    }
    let throughput_bps = (read as u64)
        .saturating_mul(8)
        .saturating_mul(1000)
        .checked_div(elapsed.as_millis().max(1) as u64)?;
    Some(Pin {
        ip: base.ip,
        source: base.source,
        connect_ms: base.connect_ms,
        first_byte_ms,
        throughput_bps: Some(throughput_bps),
        measured_at: Instant::now(),
    })
}

/// 固定 DNS 的一次 GET：返回状态码、首包耗时、读到的字节数与读耗。
///
/// 两个阶段只差 `limit` 与 `body_budget`，其余流程完全相同——分开写两份
/// 很容易让「状态码校验」之类只有一份有，正是上一轮踩过的坑。
async fn fetch(
    host: &str,
    ip: IpAddr,
    limit: usize,
    body_budget: std::time::Duration,
) -> Option<(u16, u64, usize, std::time::Duration)> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(Arc::new(FixedDns(ip)))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(MEASURE_TIMEOUT)
        .read_timeout(body_budget)
        .build()
        .ok()?;
    let first = Instant::now();
    let mut resp = client
        .get(format!("https://{host}/"))
        .header(reqwest::header::RANGE, format!("bytes=0-{}", limit - 1))
        .send()
        .await
        .ok()?;
    let first_byte_ms = first.elapsed().as_millis() as u64;
    let status = resp.status().as_u16();
    let mut read = 0usize;
    let body_started = Instant::now();
    while let Ok(Some(chunk)) = resp.chunk().await {
        read += chunk.len();
        if read >= limit || body_started.elapsed() >= body_budget {
            break;
        }
    }
    Some((status, first_byte_ms, read, body_started.elapsed()))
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
