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
use std::{
    collections::{BTreeMap, HashMap},
    net::IpAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::RwLock;
use tracing::{debug, info};

#[path = "github_ip_live.rs"]
mod live;
pub(crate) use live::LiveProbe;

/// 候选采集（系统 DNS + DoH）的总预算。它和实测预算之和必须明显小于
/// reqwest 的 connect_timeout(5s)，否则解析还没结束，连接就已经被判超时，
/// 触发「超时 → 丢 pin → 重测」的放大回路。
pub(crate) const CANDIDATE_BUDGET: Duration = Duration::from_millis(1500);
/// 第一轮（粗筛）的总预算：所有候选并行，只验证「连得上、首包来了、对面是它」。
/// 到点就拿已完成的结果排序，不丢弃。
const MEASURE_BUDGET: Duration = Duration::from_millis(4000);
/// 单个候选的连接 / 请求超时
pub(crate) const MEASURE_TIMEOUT: Duration = Duration::from_secs(2);
/// 粗筛最多读这么多字节：够判首包与状态码，又不为选路烧用户流量
pub(crate) const MEASURE_SHALLOW_LIMIT: usize = 8 * 1024;
/// 第二轮（吞吐实测）的总预算
pub(crate) const MEASURE_DEEP_BUDGET: Duration = Duration::from_secs(6);
/// 第二轮最多读这么多字节。
///
/// 之前两轮共用一个 32KiB 样本，等于只量了「握手后第一秒」：真机上首 32KiB
/// 能跑 44KB/s 的 IP，整页 157KB 下载只有 7–13KB/s。用户抱怨「页面打开要十几秒」
/// 就是被这种「首包漂亮、长传塌陷」的 IP 拖的。
pub(crate) const MEASURE_DEEP_LIMIT: usize = 128 * 1024;
/// 超过这个字节数才算出了可信的吞吐，否则留空不猜
pub(crate) const MIN_THROUGHPUT_SAMPLE: usize = 64 * 1024;
/// 只有粗筛里最快的前几名才值得花流量做吞吐实测：全量做会为选路吃掉几 MB
const MEASURE_SHORTLIST: usize = 4;
/// 一轮实测必须让所有候选同时开跑。
///
/// 之前是 4：真机上 `github.com` 的 6 个 IPv4 种子全被墙、各自挂满 2s 连接超时，
/// 而可用的 IPv6（系统 DNS 返回）排在 IPv4 后面、总预算只有 2.5s，等前四个
/// 死种子让出槽位时预算已经烧完——面板永远没有 `github.com` 的 pin，请求只能
/// 回落系统 DNS 并 502。候选总数受 DNS 响应规模限制，通常不超过十几个；这里
/// 留 24 的上限只为防异常响应，正常情况一次全发。
const MEASURE_CONCURRENCY: usize = 24;
/// 预热白名单域名时的并发上限：5 个域名串行会让最后一个等足 20 秒，
/// 全并发又会在启动瞬间堆出二十多条探测连接。
const PREWARM_CONCURRENCY: usize = 3;
const PIN_TTL: Duration = Duration::from_secs(600);
pub(crate) const DNS_TIMEOUT: Duration = Duration::from_millis(900);
pub(crate) const DOH_TIMEOUT: Duration = Duration::from_millis(1200);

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
            // 真机 26 次取样里连通率最高的一段（19/26），旧种子表没有它
            "140.82.121.3",
            "20.205.243.166",
            "20.27.177.113",
            // 下面是 GitHub 在 Azure 上的其它边缘段。真机实测过：
            // 140.82.x 整段被墙的时刻，这几个里仍有能连通的，
            // 而它们既不在系统 DNS 结果里、也不在 DoH 结果里，
            // 只靠"解析到的地址"永远选不到它们。
            "20.200.245.247",
            "20.207.73.82",
            "20.233.83.145",
            "20.201.28.151",
            "20.26.156.215",
            "4.237.22.38",
            "20.175.192.147",
            "20.248.137.48",
            "20.29.134.23",
            "20.199.39.232",
            "20.217.135.5",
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
    /// 白名单里已启用却没选出地址的域名：面板据此把「没测」与「测了没成」分开
    pub unrouted: Vec<&'static str>,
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
    /// 第二轮：对粗筛进前列的候选做连续传输实测，返回带吞吐的 `Pin`。
    /// 失败时返回 `None`，调用方保留粗筛结果继续用。
    fn measure_deep<'a>(&'a self, host: &'a str, base: &'a Pin) -> ProbeFuture<'a, Option<Pin>>;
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
    /// `prewarm` 需要把 `&self` 升级成 `Arc` 才能把测量甩进后台任务；
    /// 构造时写入，之后只读。
    self_weak: std::sync::OnceLock<std::sync::Weak<Self>>,
}

impl IpRouter {
    fn build(mode: GithubIpRouting, probe: Arc<dyn RouteProbe>) -> Arc<Self> {
        let router = Arc::new(Self {
            engaged: AtomicBool::new(mode == GithubIpRouting::Always),
            mode,
            pins: RwLock::new(HashMap::new()),
            refreshing: std::sync::Mutex::new(HashMap::new()),
            probe,
            self_weak: std::sync::OnceLock::new(),
        });
        let _ = router.self_weak.set(Arc::downgrade(&router));
        router
    }

    pub fn new(mode: GithubIpRouting) -> Arc<Self> {
        Self::build(mode, Arc::new(LiveProbe))
    }

    #[cfg(test)]
    pub(crate) fn with_probe(mode: GithubIpRouting, probe: Arc<dyn RouteProbe>) -> Arc<Self> {
        Self::build(mode, probe)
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

    /// 后台给全部白名单域名测一轮，供启动与 `engage` 之后调用。
    ///
    /// 不预热的话，第一个直连请求要现场等「候选采集 1.5s + 粗筛 4s（入围的再要吞吐实测，预算 6s）」，
    /// 面板只能写「等待选路结果」；而失败重试恰好落在这个窗口里，就会
    /// 出现「已换 IP 重试」却根本没换到可用地址的假象。
    pub fn prewarm(&self) {
        if self.mode == GithubIpRouting::Off {
            return;
        }
        let Some(router) = self.self_weak.get().and_then(std::sync::Weak::upgrade) else {
            return;
        };
        // 非 runtime 上下文（例如单测直接构造 router）静默跳过，绝不 panic。
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move { router.warm_all().await });
    }

    /// 并发预热全部白名单域名；已新鲜的 pin 由 `ensure_fresh` 直接复用。
    pub(crate) async fn warm_all(&self) {
        // 先把每个域名的测量 future 收成同一种类型，再用 `buffer_unordered`
        // 限制并发；直接对 `&'static str` 做 map 会撞上闭包的生命周期推断。
        let jobs: Vec<_> = crate::gateway::github::GITHUB_WHITELIST_HOSTS
            .iter()
            .copied()
            .map(|host| async move { self.ensure_fresh(host).await.map(|pin| (host, pin)) })
            .collect();
        let mut warm = stream::iter(jobs).buffer_unordered(PREWARM_CONCURRENCY);
        while let Some(ready) = warm.next().await {
            if let Some((host, pin)) = ready {
                debug!(host, ip = %pin.ip, "github ip prewarmed");
            }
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
        self.ensure_fresh_avoiding(host, None).await
    }

    /// 换点专用：优先要一个**不同于 `avoid`** 的 IP。
    ///
    /// 请求层发现某个 IP 连不上时会先 `invalidate` 再重测，但重测很容易又挑回
    /// 同一个 IP——它可能只是那一瞬超时，而其余候选恰好更慢。于是"换 IP 重试"
    /// 变成原地重打同一个地址，用户看到的就是「已重试，未能换到其他 IP」后继续
    /// 502。把刚失败的 IP 排出优选：只要还有第二个能测通的候选就换过去；
    /// 全都测不通时才退回包含它的结果，保证手上仍有 IP 可用。
    pub(crate) async fn ensure_fresh_avoiding(
        &self,
        host: &str,
        avoid: Option<IpAddr>,
    ) -> Option<Pin> {
        if !allowed_host(host) {
            return None;
        }
        let cached = self.pins.read().await.get(host).cloned();
        if let Some(pin) = &cached {
            // 缓存里正好是刚失败的那个，就不能直接复用
            if pin.measured_at.elapsed() < PIN_TTL && Some(pin.ip) != avoid {
                return Some(pin.clone());
            }
        }
        let lock = self.host_lock(host);
        let _guard = lock.lock().await;
        // 单飞：等锁期间可能已有别的调用刷新完成
        let cached = self.pins.read().await.get(host).cloned();
        if let Some(pin) = &cached {
            if pin.measured_at.elapsed() < PIN_TTL && Some(pin.ip) != avoid {
                return Some(pin.clone());
            }
        }
        match self.measure_best_avoiding(host, avoid).await {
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
    pub(crate) async fn invalidate(&self, host: &str) {
        self.engage();
        self.pins.write().await.remove(host);
    }

    /// 面板「重测选路」用：丢掉当前 pin，按当前模式重新测一次。
    ///
    /// 与 `invalidate` 的区别是**不改模式**：`invalidate` 会把 `auto` 置成
    /// engaged（那是请求失败后的自动介入），而用户主动点重测不该顺手打开
    /// 一个本来没启用的开关。未启用时直接返回 `None`。
    pub(crate) async fn refresh(&self, host: &str) -> Option<Pin> {
        if !self.is_engaged() || !allowed_host(host) {
            return None;
        }
        self.pins.write().await.remove(host);
        self.ensure_fresh(host).await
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
        let unrouted = if self.mode == GithubIpRouting::Off {
            Vec::new()
        } else {
            crate::gateway::github::GITHUB_WHITELIST_HOSTS
                .iter()
                .copied()
                .filter(|host| !pins.contains_key(*host))
                .collect()
        };
        RouterStatus {
            mode: match self.mode {
                GithubIpRouting::Auto => "auto",
                GithubIpRouting::Off => "off",
                GithubIpRouting::Always => "always",
            },
            engaged: self.is_engaged(),
            pins: views,
            unrouted,
        }
    }

    /// `avoid` 只在"还有别的能测通"时生效：全都不通时仍把最优的那一个交出去，
    /// 免得为了不重复而手上一个 IP 都没有。
    async fn measure_best_avoiding(&self, host: &str, avoid: Option<IpAddr>) -> Option<Pin> {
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
        if measured.is_empty() {
            return None;
        }
        let deep = self.measure_shortlist(host, &measured).await;
        let usable = merge_deep(measured, deep);
        if let Some(avoid) = avoid {
            let others: Vec<Pin> = usable
                .iter()
                .filter(|pin| pin.ip != avoid)
                .cloned()
                .collect();
            if let Some(pin) = pick_best(&others) {
                return Some(pin);
            }
        }
        pick_best(&usable)
    }

    /// 第二轮：只给粗筛里最快的前几名花流量做连续传输实测。
    ///
    /// 全量做第二轮会为选路吃掉几 MB —— 用户要的是打开页面，不是看选路表演。
    async fn measure_shortlist(&self, host: &str, shallow: &[Pin]) -> Vec<Pin> {
        let picks = shortlist(shallow);
        if picks.is_empty() {
            return Vec::new();
        }
        let deadline = tokio::time::Instant::now() + MEASURE_DEEP_BUDGET;
        let probe = Arc::clone(&self.probe);
        stream::iter(picks)
            .map(|base| {
                let probe = Arc::clone(&probe);
                async move {
                    tokio::time::timeout_at(deadline, probe.measure_deep(host, &base))
                        .await
                        .ok()
                        .flatten()
                }
            })
            .buffer_unordered(MEASURE_SHORTLIST)
            .filter_map(|pin| async move { pin })
            .collect()
            .await
    }
}

/// 粗筛排序：首包与建连的加权，取前 `MEASURE_SHORTLIST` 名
fn shortlist(pins: &[Pin]) -> Vec<Pin> {
    let mut sorted: Vec<Pin> = pins.to_vec();
    sorted.sort_by_key(|pin| pin.score_ms());
    sorted.truncate(MEASURE_SHORTLIST);
    sorted
}

/// 深度结果覆盖同名 IP 的粗筛结果，其余候选保留粗筛
fn merge_deep(shallow: Vec<Pin>, deep: Vec<Pin>) -> Vec<Pin> {
    shallow
        .into_iter()
        .map(|pin| {
            deep.iter()
                .find(|candidate| candidate.ip == pin.ip)
                .cloned()
                .unwrap_or(pin)
        })
        .collect()
}

/// 选优：先看连续传输实测出来的吞吐，吞吐未知（样本不足）的排在已知之后；
/// 吞吐相同时才回到首包 / 建连打分。
///
/// 把吞吐放到第一位的理由来自真机数据：同一时刻 `github.com` 的候选里，
/// 首包 4.7s 的 IP 整页 157KB 只跑 9KB/s，首包 0.85s 的那个反而 32KB/s，
/// 而 140.82.121.3 首包 1.2s 却能跑 50KB/s。只看首包等于专门挑慢的。
fn pick_best(pins: &[Pin]) -> Option<Pin> {
    pins.iter()
        .max_by(|a, b| {
            a.throughput_bps
                .unwrap_or(0)
                .cmp(&b.throughput_bps.unwrap_or(0))
                .then_with(|| b.score_ms().cmp(&a.score_ms()))
        })
        .cloned()
}

fn allowed_host(host: &str) -> bool {
    crate::gateway::github::GITHUB_WHITELIST_HOSTS.contains(&host)
}

/// 实测候选时，HTTP 状态也算判定依据。
///
/// 能连上 TLS 却回 4xx 的地址照样拿不到页面：真机实测里解析商给回过一个
/// 秒回 400 的地址，旧逻辑只看"连接 + 首包有没有来"，会把它钉成可用 IP，
/// 结果是域名被钉到一个根本不出内容的地址上。
///
/// 但两类域名的语义不同，不能一刀切：`github.com` / `codeload.github.com`
/// 的根路径必然给 2xx/3xx，回 4xx 就说明对面不是它；静态资源域名
/// （raw / objects / release-assets）对根路径本来就回 400，只挡 5xx。
pub(crate) fn status_is_usable(host: &str, status: u16) -> bool {
    if status >= 500 {
        return false;
    }
    match host {
        "github.com" | "codeload.github.com" => status < 400,
        _ => true,
    }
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
                // 1 = A，28 = AAAA：IPv4 被墙时 IPv6 往往是唯一通路
                .filter(|answer| {
                    matches!(answer.get("type").and_then(|t| t.as_u64()), Some(1 | 28))
                })
                .filter_map(|answer| answer.get("data").and_then(|d| d.as_str()))
                .filter_map(|data| data.parse::<IpAddr>().ok())
                .collect()
        })
        .unwrap_or_default()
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
