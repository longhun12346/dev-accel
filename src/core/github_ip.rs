//! SNI 选路：为白名单 GitHub 域名挑选当前可用的服务器 IP。
//!
//! 思路来自 FastGithub：解析被污染时，问题往往不是"域名不可达"，而是
//! "拿到了一组连不上或连错的 IP"。这里不做任何协议层混淆，只做一件事——
//! 把多个来源的候选 IP 逐个实测，挑一个真的能用 TLS 握上手、且证书按域名
//! 校验通过的。
//!
//! 三条硬约束：
//! 1. 只对 [`crate::gateway::github::GITHUB_WHITELIST_HOSTS`] 内的域名选路，
//!    任意域名都不会被指向自选 IP；
//! 2. 每个候选 IP 都必须走完整 TLS 握手，证书按原域名校验，被投毒的 IP
//!    无法冒充 `github.com`；
//! 3. 选不出可用 IP 时一律回落到系统 DNS，绝不返回"看起来能用"的地址。

use crate::env::config::GithubIpRouting;
use futures_util::stream::{self, StreamExt};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::{
    collections::{BTreeMap, HashMap},
    net::{IpAddr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::RwLock;
use tracing::{debug, info};

/// 单轮实测的总预算：超过就用手上已有的结果，不让请求等太久
const MEASURE_BUDGET: Duration = Duration::from_secs(3);
/// 单个候选的连接 / 请求超时
const MEASURE_TIMEOUT: Duration = Duration::from_secs(3);
/// 测吞吐时最多读这么多字节，避免为选路消耗用户流量
const MEASURE_BODY_LIMIT: usize = 32 * 1024;
/// 低于这个吞吐的候选直接淘汰（沿用探针侧的直觉阈值）
const MIN_THROUGHPUT_BPS: u64 = 256 * 1024;
/// 超过这个字节数才算出了可信的吞吐，否则留空不猜
const MIN_THROUGHPUT_SAMPLE: usize = 16 * 1024;
const MEASURE_CONCURRENCY: usize = 4;
const PIN_TTL: Duration = Duration::from_secs(600);
const DNS_TIMEOUT: Duration = Duration::from_secs(2);
const DOH_TIMEOUT: Duration = Duration::from_secs(4);

/// 编译期内置种子 IP：只作为首启与 DNS 全灭时的兜底候选。
///
/// 这些地址必须逐个过实测才会被采用，写错了也只会白白浪费一次连接。
pub(crate) const SEED_IPS: &[(&str, &[&str])] = &[
    (
        "github.com",
        &[
            "140.82.112.3",
            "140.82.113.3",
            "140.82.114.3",
            "140.82.116.3",
            "20.205.243.166",
            "20.27.177.113",
        ],
    ),
    (
        "raw.githubusercontent.com",
        &[
            "185.199.108.133",
            "185.199.109.133",
            "185.199.110.133",
            "185.199.111.133",
        ],
    ),
    (
        "objects.githubusercontent.com",
        &[
            "185.199.108.133",
            "185.199.109.133",
            "185.199.110.133",
            "185.199.111.133",
        ],
    ),
    (
        "codeload.github.com",
        &[
            "140.82.112.9",
            "140.82.113.9",
            "140.82.114.9",
            "140.82.116.9",
        ],
    ),
    (
        "release-assets.githubusercontent.com",
        &[
            "185.199.108.133",
            "185.199.109.133",
            "185.199.110.133",
            "185.199.111.133",
        ],
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IpSource {
    Seed,
    SystemDns,
    Doh,
}

impl IpSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            IpSource::Seed => "seed",
            IpSource::SystemDns => "system-dns",
            IpSource::Doh => "doh",
        }
    }
}

/// 一次成功的实测结果，选路与状态展示共用
#[derive(Debug, Clone)]
pub(crate) struct Pin {
    pub ip: IpAddr,
    pub source: IpSource,
    /// TCP 建连耗时
    pub connect_ms: u64,
    /// 从发起请求到收到响应头的耗时（含 TLS 握手与服务端首字节）
    pub first_byte_ms: u64,
    /// 样本足够大时才有值
    pub throughput_bps: Option<u64>,
    pub measured_at: Instant,
}

impl Pin {
    /// 排序键：先看首包（真实可用性），再看建连（RTT 稳定性）
    fn score_ms(&self) -> u64 {
        (self.connect_ms.saturating_mul(3) + self.first_byte_ms.saturating_mul(7)) / 10
    }
}

/// 对外暴露的状态快照，字段平铺成 JSON 友好的形状
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct PinView {
    pub host: String,
    pub ip: String,
    pub source: &'static str,
    pub connect_ms: u64,
    pub first_byte_ms: u64,
    pub throughput_bps: Option<u64>,
    pub age_secs: u64,
    pub stale: bool,
}

pub struct IpRouter {
    mode: GithubIpRouting,
    /// `auto` 模式下是否已因直连失败而启用；`always` 恒定 true
    engaged: AtomicBool,
    pins: RwLock<HashMap<String, Pin>>,
    /// 整轮刷新串行化：TTL 10 分钟，刷新是低频事件，单锁足够且不会重复测量
    refreshing: tokio::sync::Mutex<()>,
}

impl IpRouter {
    pub fn new(mode: GithubIpRouting) -> Arc<Self> {
        Arc::new(Self {
            engaged: AtomicBool::new(mode == GithubIpRouting::Always),
            mode,
            pins: RwLock::new(HashMap::new()),
            refreshing: tokio::sync::Mutex::new(()),
        })
    }

    pub(crate) fn mode(&self) -> GithubIpRouting {
        self.mode
    }

    pub(crate) fn is_engaged(&self) -> bool {
        self.mode != GithubIpRouting::Off && self.engaged.load(Ordering::Relaxed)
    }

    /// 直连确实失败时才进入选路；`off` 模式永远不启用
    pub(crate) fn engage(&self) {
        if self.mode != GithubIpRouting::Off {
            self.engaged.store(true, Ordering::Relaxed);
        }
    }

    /// 直连恢复正常后退出选路，回到系统 DNS，行为与未引入选路的版本一致
    pub(crate) fn disengage(&self) {
        if self.mode == GithubIpRouting::Auto {
            self.engaged.store(false, Ordering::Relaxed);
        }
    }

    /// 给 `RouteDns` 用：返回可用的固定 IP，`None` 表示交回系统 DNS
    pub(crate) async fn pin(&self, host: &str) -> Option<IpAddr> {
        if !self.is_engaged() || !allowed_host(host) {
            return None;
        }
        self.ensure_fresh(host).await.map(|pin| pin.ip)
    }

    /// 取当前 pin，过期则重测；重测失败保留旧值（标记 stale），避免抖动期直接掉线
    pub(crate) async fn ensure_fresh(&self, host: &str) -> Option<Pin> {
        if !allowed_host(host) {
            return None;
        }
        let cached = self.pins.read().await.get(host).cloned();
        if let Some(pin) = &cached {
            if pin.measured_at.elapsed() < PIN_TTL {
                return Some(pin.clone());
            }
        }
        let _guard = self.refreshing.lock().await;
        // 单飞：等锁期间可能已有别的调用刷新完成
        let cached = self.pins.read().await.get(host).cloned();
        if let Some(pin) = &cached {
            if pin.measured_at.elapsed() < PIN_TTL {
                return Some(pin.clone());
            }
        }
        match self.measure_best(host).await {
            Some(pin) => {
                debug!(host, ip = %pin.ip, source = pin.source.as_str(), first_byte_ms = pin.first_byte_ms, "github ip pin refreshed");
                self.pins
                    .write()
                    .await
                    .insert(host.to_string(), pin.clone());
                Some(pin)
            }
            None => {
                if cached.is_some() {
                    info!(host, "github ip re-measure failed, keeping stale pin");
                } else {
                    info!(host, "no usable github ip, falling back to system dns");
                }
                cached
            }
        }
    }

    /// 请求层遇到 `tcp-*` / `tls-*` 失败时调用：丢掉当前 pin 并进入选路
    pub(crate) fn invalidate(&self, host: &str) {
        self.engage();
        if let Ok(mut pins) = self.pins.try_write() {
            pins.remove(host);
        } else {
            // 拿不到写锁说明刚好有请求在读，交给 TTL 兜底即可
            debug!(host, "skip pin invalidation, pins busy");
        }
    }

    pub(crate) async fn status(&self) -> Vec<PinView> {
        let now = Instant::now();
        let pins = self.pins.read().await;
        let mut views: Vec<PinView> = pins
            .iter()
            .map(|(host, pin)| PinView {
                host: host.clone(),
                ip: pin.ip.to_string(),
                source: pin.source.as_str(),
                connect_ms: pin.connect_ms,
                first_byte_ms: pin.first_byte_ms,
                throughput_bps: pin.throughput_bps,
                age_secs: now.duration_since(pin.measured_at).as_secs(),
                stale: now.duration_since(pin.measured_at) >= PIN_TTL,
            })
            .collect();
        views.sort_by(|a, b| a.host.cmp(&b.host));
        views
    }

    async fn measure_best(&self, host: &str) -> Option<Pin> {
        let candidates = candidates(host).await;
        if candidates.is_empty() {
            return None;
        }
        let measured: Vec<Pin> = tokio::time::timeout(
            MEASURE_BUDGET,
            stream::iter(candidates)
                .map(|(ip, source)| async move { measure(host, ip, source).await })
                .buffer_unordered(MEASURE_CONCURRENCY)
                .filter_map(|pin| async move { pin })
                .collect::<Vec<_>>(),
        )
        .await
        .unwrap_or_default();
        measured
            .into_iter()
            .filter(|pin| {
                pin.throughput_bps
                    .is_none_or(|bps| bps >= MIN_THROUGHPUT_BPS)
            })
            .min_by_key(|pin| pin.score_ms())
    }
}

fn allowed_host(host: &str) -> bool {
    crate::gateway::github::GITHUB_WHITELIST_HOSTS.contains(&host)
}

fn is_public(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        other => other,
    };
    !ip.is_multicast() && ip_network::IpNetwork::from(ip).is_global()
}

/// 三源并集：系统 DNS、DoH、编译期种子；全部候选一律过实测
async fn candidates(host: &str) -> Vec<(IpAddr, IpSource)> {
    let (system, doh) = tokio::join!(system_candidates(host), doh_candidates(host));
    let mut merged: BTreeMap<IpAddr, IpSource> = BTreeMap::new();
    // 优先级：直接解析到的 > DoH > 种子（同 IP 保留更靠前的来源标注）
    for (ip, source) in doh.into_iter().chain(system) {
        if is_public(ip) {
            merged.insert(ip, source);
        }
    }
    for ip in seed_ips(host) {
        if is_public(ip) {
            merged.entry(ip).or_insert(IpSource::Seed);
        }
    }
    merged.into_iter().collect()
}

fn seed_ips(host: &str) -> Vec<IpAddr> {
    SEED_IPS
        .iter()
        .filter(|(name, _)| *name == host)
        .flat_map(|(_, ips)| ips.iter())
        .filter_map(|ip| ip.parse().ok())
        .collect()
}

async fn system_candidates(host: &str) -> Vec<(IpAddr, IpSource)> {
    let lookup = tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((host, 443))).await;
    match lookup {
        Ok(Ok(addrs)) => addrs.map(|addr| (addr.ip(), IpSource::SystemDns)).collect(),
        _ => Vec::new(),
    }
}

/// DoH 结果同样只是候选，必须过实测；两个服务商任一可用即合并
async fn doh_candidates(host: &str) -> Vec<(IpAddr, IpSource)> {
    let client = match reqwest::Client::builder()
        .no_proxy()
        .timeout(DOH_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(_) => return Vec::new(),
    };
    let endpoints = [
        format!("https://1.1.1.1/dns-query?name={host}&type=A"),
        format!("https://dns.alidns.com/resolve?name={host}&type=A"),
    ];
    let mut found = Vec::new();
    for url in endpoints {
        let Ok(resp) = client
            .get(&url)
            .header("accept", "application/dns-json")
            .send()
            .await
        else {
            continue;
        };
        let Ok(body) = resp.text().await else {
            continue;
        };
        found.extend(parse_doh_answers(&body));
    }
    found.into_iter().map(|ip| (ip, IpSource::Doh)).collect()
}

/// 兼容 Cloudflare（`Answer[].data`）与阿里（同结构）两种 JSON 形状
fn parse_doh_answers(body: &str) -> Vec<IpAddr> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    value
        .get("Answer")
        .and_then(|answers| answers.as_array())
        .map(|answers| {
            answers
                .iter()
                .filter(|answer| answer.get("type").and_then(|t| t.as_u64()) == Some(1))
                .filter_map(|answer| answer.get("data").and_then(|d| d.as_str()))
                .filter_map(|data| data.parse::<IpAddr>().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// 用固定 DNS 的临时 client 实测单个候选：证书仍按 `host` 校验
async fn measure(host: &str, ip: IpAddr, source: IpSource) -> Option<Pin> {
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
struct FixedDns(IpAddr);

impl Resolve for FixedDns {
    fn resolve(&self, _name: Name) -> Resolving {
        // 端口由 reqwest 的 connector 按 URL 补齐（与 SystemDns 一致）
        let addr = SocketAddr::new(self.0, 0);
        Box::pin(async move { Ok(Box::new(std::iter::once(addr)) as Addrs) })
    }
}

/// 判断一次转发失败是否属于"选路可以再试一次"的类别
pub(crate) fn is_routing_failure(reason: &str) -> bool {
    [
        "tcp-timeout",
        "tcp-reset",
        "tls-fail",
        "dns-fail",
        "connect-err",
    ]
    .iter()
    .any(|kind| reason.contains(kind))
}

#[cfg(test)]
#[path = "github_ip_tests.rs"]
mod tests;
