use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// 加速节点支持的能力标签（严格区分，避免仅支持下载的节点被用于 git clone）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    /// GitHub Releases / Archive 文件下载（支持 Range）
    GithubRelease,
    /// GitHub Raw 文件下载
    GithubRaw,
    /// Git 公开仓库 clone / fetch (git-upload-pack)
    GitClone,
    /// Docker Hub Registry v2 镜像拉取
    DockerRegistry,
}

impl Capability {
    pub fn as_str(&self) -> &'static str {
        match self {
            Capability::GithubRelease => "github-release",
            Capability::GithubRaw => "github-raw",
            Capability::GitClone => "git-clone",
            Capability::DockerRegistry => "docker-registry",
        }
    }
}

/// 候选镜像节点定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MirrorNode {
    /// 唯一标识（通常为规范化后的域名或前缀）
    pub id: String,
    /// 节点基础 URL（例如 `https://gh-proxy.com/` 或 `https://docker.1ms.run`）
    pub base_url: String,
    /// 所属运维方/分组（用于容灾分散，避免主备全部押宝同一家 CDN）
    pub group: String,
    /// 声明支持的能力集合
    pub capabilities: HashSet<Capability>,
    /// 静态优先级偏置（0 为默认，正数加分）
    #[serde(default)]
    pub priority_bias: i32,
}

impl MirrorNode {
    pub fn new(
        id: impl Into<String>,
        base_url: impl Into<String>,
        group: impl Into<String>,
        caps: impl IntoIterator<Item = Capability>,
    ) -> Self {
        Self {
            id: id.into(),
            base_url: base_url.into(),
            group: group.into(),
            capabilities: caps.into_iter().collect(),
            priority_bias: 0,
        }
    }

    pub fn supports(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

    /// 拼接 GitHub 前缀代理 URL
    pub fn build_github_url(&self, original_url: &str) -> String {
        let prefix = self.base_url.trim_end_matches('/');
        format!("{}/{}", prefix, original_url)
    }
}

/// 单次探活结果
#[derive(Debug, Clone)]
pub struct ProbeOutcome {
    pub node_id: String,
    pub capability: Capability,
    pub ok: bool,
    /// 响应总耗时（毫秒）
    pub latency_ms: u64,
    /// 实测吞吐速率（字节/秒，若未测吞吐则为 None）
    pub throughput_bps: Option<u64>,
    /// HTTP 状态码（网络超时/连接失败时为 None）
    pub status_code: Option<u16>,
    /// 结构化失败原因（如 `dns-fail`, `tcp-timeout`, `tls-fail`, `rate-limited-429`）
    pub reason: Option<String>,
    /// 失败原因的原始描述，仅用于本地诊断；URL 已在采集处剔除，不含查询参数或 userinfo
    pub detail: Option<String>,
}

/// 节点在某个能力下的运行期健康与评分状态
#[derive(Debug, Clone)]
pub struct NodeHealth {
    pub last_ok: bool,
    pub latency_ms: u64,
    pub throughput_bps: Option<u64>,
    pub score: f64,
    pub consecutive_failures: u32,
    pub cooldown_until: Option<Instant>,
    pub last_checked: Option<Instant>,
    pub last_reason: Option<String>,
}

impl Default for NodeHealth {
    fn default() -> Self {
        Self {
            last_ok: false,
            latency_ms: u64::MAX,
            throughput_bps: None,
            score: 0.0,
            consecutive_failures: 0,
            cooldown_until: None,
            last_checked: None,
            last_reason: None,
        }
    }
}

impl NodeHealth {
    pub fn is_in_cooldown(&self, now: Instant) -> bool {
        self.cooldown_until.is_some_and(|until| now < until)
    }

    /// 计算综合评分（越大越好）
    /// - 下载类能力同时考虑吞吐与延迟
    /// - 协议/元数据类能力主要看延迟
    pub fn compute_score(
        cap: Capability,
        latency_ms: u64,
        throughput_bps: Option<u64>,
        priority_bias: i32,
    ) -> f64 {
        let latency_score = 10_000.0 / (latency_ms.max(50) as f64);
        let throughput_score = match (cap, throughput_bps) {
            (Capability::GithubRelease, Some(bps)) if bps > 0 => {
                // 每 100 KB/s 加 20 分，上限 200 分
                ((bps as f64) / 102_400.0 * 20.0).min(200.0)
            }
            _ => 0.0,
        };
        (latency_score + throughput_score + (priority_bias as f64)).max(0.1)
    }

    pub fn record_probe(&mut self, outcome: &ProbeOutcome, priority_bias: i32, now: Instant) {
        self.last_checked = Some(now);
        self.last_reason = outcome.reason.clone();

        if outcome.ok {
            self.last_ok = true;
            self.latency_ms = outcome.latency_ms;
            self.throughput_bps = outcome.throughput_bps;
            self.consecutive_failures = 0;
            self.cooldown_until = None;
            self.score = Self::compute_score(
                outcome.capability,
                outcome.latency_ms,
                outcome.throughput_bps,
                priority_bias,
            );
        } else {
            self.record_failure(outcome.status_code, outcome.reason.clone(), now);
        }
    }

    /// 运行期或探活失败时触发指数退避冷却（429 限流给予更长初始冷却）
    pub fn record_failure(
        &mut self,
        status_code: Option<u16>,
        reason: Option<String>,
        now: Instant,
    ) {
        self.last_ok = false;
        self.score = 0.0;
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.last_reason = reason;

        let base_secs = if status_code == Some(429) { 120 } else { 30 };
        let backoff_mult = 1u64 << (self.consecutive_failures.saturating_sub(1).min(4));
        let cooldown_secs = (base_secs * backoff_mult).min(1800);
        self.cooldown_until = Some(now + Duration::from_secs(cooldown_secs));
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
