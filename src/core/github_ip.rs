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

/// 候选采集（系统 DNS + DoH）的总预算。它和实测预算之和必须明显小于
/// reqwest 的 connect_timeout(5s)，否则解析还没结束，连接就已经被判超时，
/// 触发「超时 → 丢 pin → 重测」的放大回路。
const CANDIDATE_BUDGET: Duration = Duration::from_millis(1500);
/// 单轮实测的总预算：到点就拿已完成的结果排序，不丢弃
const MEASURE_BUDGET: Duration = Duration::from_millis(2500);
/// 单个候选的连接 / 请求超时
const MEASURE_TIMEOUT: Duration = Duration::from_secs(2);
/// 测吞吐时最多读这么多字节，避免为选路消耗用户流量
const MEASURE_BODY_LIMIT: usize = 32 * 1024;
/// 低于这个吞吐的候选直接淘汰（沿用探针侧的直觉阈值）
const MIN_THROUGHPUT_BPS: u64 = 256 * 1024;
/// 超过这个字节数才算出了可信的吞吐，否则留空不猜
const MIN_THROUGHPUT_SAMPLE: usize = 16 * 1024;
const MEASURE_CONCURRENCY: usize = 4;
const PIN_TTL: Duration = Duration::from_secs(600);
const DNS_TIMEOUT: Duration = Duration::from_millis(900);
const DOH_TIMEOUT: Duration = Duration::from_millis(1200);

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

/// 选路整体状态：光有 pin 列表无法区分「没启用」与「启用了但过期」
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct RouterStatus {
    pub mode: &'static str,
    pub engaged: bool,
    pub pins: Vec<PinView>,
}

/// 单个域名的选路快照，字段平铺成 JSON 友好的形状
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

type ProbeFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// 选路依赖的两个外部动作：采集候选、实测单个 IP。
///
/// 抽成 trait 的唯一目的是让测试能塞固定 fixture —— 之前那条"候选测试"
/// 会真的去打系统 DNS 与 DoH，既慢又违反仓库"单测不碰外网"的约定。
pub(crate) trait RouteProbe: Send + Sync {
    fn candidates<'a>(&'a self, host: &'a str) -> ProbeFuture<'a, Vec<(IpAddr, IpSource)>>;
    fn measure<'a>(
        &'a self,
        host: &'a str,
        ip: IpAddr,
        source: IpSource,
    ) -> ProbeFuture<'a, Option<Pin>>;
}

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

pub struct IpRouter {
    mode: GithubIpRouting,
    /// `auto` 模式下是否已因直连失败而启用；`always` 恒定 true
    engaged: AtomicBool,
    pins: RwLock<HashMap<String, Pin>>,
    /// 按域名单飞：一把全局锁会让 5 个白名单域名互相排队，
    /// 第一个域名解析慢就把其余四个一起拖过连接超时。
    refreshing: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    probe: Arc<dyn RouteProbe>,
}

impl IpRouter {
    pub fn new(mode: GithubIpRouting) -> Arc<Self> {
        Arc::new(Self {
            engaged: AtomicBool::new(mode == GithubIpRouting::Always),
            mode,
            pins: RwLock::new(HashMap::new()),
            refreshing: std::sync::Mutex::new(HashMap::new()),
            probe: Arc::new(LiveProbe),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_probe(mode: GithubIpRouting, probe: Arc<dyn RouteProbe>) -> Arc<Self> {
        let router = Self::new(mode);
        Arc::new(Self {
            mode: router.mode,
            engaged: AtomicBool::new(router.engaged.load(Ordering::Relaxed)),
            pins: RwLock::new(HashMap::new()),
            refreshing: std::sync::Mutex::new(HashMap::new()),
            probe,
        })
    }

    /// 取某个域名的刷新锁（惰性创建，数量由白名单上限决定）
    fn host_lock(&self, host: &str) -> Arc<tokio::sync::Mutex<()>> {
        match self.refreshing.lock() {
            Ok(mut locks) => locks
                .entry(host.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone(),
            // 锁中毒只影响去重，不影响正确性：退回一把临时锁即可
            Err(poisoned) => poisoned
                .into_inner()
                .entry(host.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone(),
        }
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
        let lock = self.host_lock(host);
        let _guard = lock.lock().await;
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

    /// 请求层遇到 `tcp-*` / `tls-*` 失败时调用：丢掉当前 pin 并进入选路。
    ///
    /// 这里必须真的删掉 pin：`try_write` 失败时悄悄跳过，会让一个坏 IP 继续
    /// 服务到 TTL 到期（最长 10 分钟），正是这条链路要修的问题。
    pub(crate) async fn invalidate(&self, host: &str) {
        self.engage();
        self.pins.write().await.remove(host);
    }

    pub(crate) async fn status(&self) -> RouterStatus {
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
        RouterStatus {
            mode: match self.mode {
                GithubIpRouting::Auto => "auto",
                GithubIpRouting::Off => "off",
                GithubIpRouting::Always => "always",
            },
            engaged: self.is_engaged(),
            pins: views,
        }
    }

    async fn measure_best(&self, host: &str) -> Option<Pin> {
        let candidates = self.probe.candidates(host).await;
        if candidates.is_empty() {
            return None;
        }
        // 绝对截止时间逐项判定：到点后未完成的候选立即放弃，**已完成的结果保留**。
        // 之前用外层 timeout 包 collect，超时会把整批样本一起丢掉。
        let deadline = tokio::time::Instant::now() + MEASURE_BUDGET;
        let probe = Arc::clone(&self.probe);
        let measured: Vec<Pin> = stream::iter(candidates)
            .map(|(ip, source)| {
                let probe = Arc::clone(&probe);
                async move {
                    tokio::time::timeout_at(deadline, probe.measure(host, ip, source))
                        .await
                        .ok()
                        .flatten()
                }
            })
            .buffer_unordered(MEASURE_CONCURRENCY)
            .filter_map(|pin| async move { pin })
            .collect()
            .await;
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

/// 本地种子：不依赖任何 I/O，采集超时也不会丢
fn local_candidates(host: &str) -> Vec<(IpAddr, IpSource)> {
    seed_ips(host)
        .into_iter()
        .filter(|ip| is_public(*ip))
        .map(|ip| (ip, IpSource::Seed))
        .collect()
}

/// 网络来源：系统 DNS 与两个 DoH 服务并发查询，任一可用即合并
async fn network_candidates(host: &str) -> Vec<(IpAddr, IpSource)> {
    let (system, doh) = tokio::join!(system_candidates(host), doh_candidates(host));
    system.into_iter().chain(doh).collect()
}

/// 三源并集后去重；同一 IP 保留更权威的来源标注（系统 DNS > DoH > 种子）。
///
/// 用显式优先级而不是"后来者覆盖"，避免合并顺序一变标注就变。
fn merge_candidates(
    network: Vec<(IpAddr, IpSource)>,
    local: Vec<(IpAddr, IpSource)>,
) -> Vec<(IpAddr, IpSource)> {
    let rank = |source: IpSource| match source {
        IpSource::SystemDns => 0,
        IpSource::Doh => 1,
        IpSource::Seed => 2,
    };
    let mut merged: BTreeMap<IpAddr, IpSource> = BTreeMap::new();
    for (ip, source) in local.into_iter().chain(network) {
        if !is_public(ip) {
            continue;
        }
        match merged.get(&ip) {
            Some(existing) if rank(*existing) <= rank(source) => {}
            _ => {
                merged.insert(ip, source);
            }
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
    let cloudflare_url = format!("https://1.1.1.1/dns-query?name={host}&type=A");
    let alidns_url = format!("https://dns.alidns.com/resolve?name={host}&type=A");
    let cloudflare = doh_query(&client, &cloudflare_url);
    let alidns = doh_query(&client, &alidns_url);
    let (a, b) = tokio::join!(cloudflare, alidns);
    a.into_iter()
        .chain(b)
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
