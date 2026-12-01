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
    /// 失败或异常原因说明（如 `fake-200`, `rate-limited-429`, `timeout`）
    pub reason: Option<String>,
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
mod tests {
    use super::*;

    fn ok_outcome(cap: Capability, latency_ms: u64, bps: Option<u64>) -> ProbeOutcome {
        ProbeOutcome {
            node_id: "n1".into(),
            capability: cap,
            ok: true,
            latency_ms,
            throughput_bps: bps,
            status_code: Some(200),
            reason: None,
        }
    }

    #[test]
    fn test_compute_score_latency_only_and_floor() {
        // 极慢的节点分数仍必须为正（下限 0.1），避免除零或负分
        let slow = NodeHealth::compute_score(Capability::GitClone, 60_000, None, 0);
        assert!(slow > 0.0);
        assert_eq!(
            NodeHealth::compute_score(Capability::GitClone, 1_000_000, None, 0),
            0.1,
            "extremely slow node must hit the 0.1 floor"
        );

        // 非下载能力即使给了吞吐也不加分
        let meta = NodeHealth::compute_score(Capability::GitClone, 100, Some(10_000_000), 0);
        let meta_no_bps = NodeHealth::compute_score(Capability::GitClone, 100, None, 0);
        assert!((meta - meta_no_bps).abs() < 1e-6);
    }

    #[test]
    fn test_compute_score_throughput_cap_and_bias() {
        // github-release 吞吐加分上限 200 分
        let huge =
            NodeHealth::compute_score(Capability::GithubRelease, 100, Some(1_000_000_000), 0);
        let latency_part = 10_000.0 / 100.0;
        assert!((huge - (latency_part + 200.0)).abs() < 1e-6, "got {huge}");

        // priority_bias 直接线性加成
        let biased = NodeHealth::compute_score(Capability::GithubRelease, 100, None, 50);
        let plain = NodeHealth::compute_score(Capability::GithubRelease, 100, None, 0);
        assert!((biased - plain - 50.0).abs() < 1e-6);
    }

    #[test]
    fn test_failure_cooldown_exponential_backoff_and_cap() {
        let now = Instant::now();
        let mut h = NodeHealth::default();

        // 普通失败：30s 起，backoff_mult = 2^(min(failures-1, 4))
        // 序列：30, 60, 120, 240, 480 后因 min(...,4) 而停止增长（稳定在 480s）
        let expected = [30u64, 60, 120, 240, 480, 480, 480, 480, 480];
        for (i, want) in expected.iter().enumerate() {
            h.record_failure(Some(500), Some("boom".into()), now);
            let secs = h
                .cooldown_until
                .expect("cooldown set")
                .duration_since(now)
                .as_secs();
            assert_eq!(
                secs,
                *want,
                "failure #{} expected {}s, got {}s",
                i + 1,
                want,
                secs
            );
            assert_eq!(h.consecutive_failures as usize, i + 1);
            assert!(!h.last_ok);
            assert_eq!(h.score, 0.0);
        }
    }

    #[test]
    fn test_failure_429_uses_longer_base_and_hard_cap() {
        let now = Instant::now();
        let mut h = NodeHealth::default();
        h.record_failure(Some(429), Some("rate-limited".into()), now);
        assert_eq!(
            h.cooldown_until.unwrap().duration_since(now).as_secs(),
            120,
            "429 should start at 120s"
        );

        // 连续失败必须被 1800s 硬上限约束
        for _ in 0..10 {
            h.record_failure(Some(429), None, now);
        }
        assert_eq!(
            h.cooldown_until.unwrap().duration_since(now).as_secs(),
            1800
        );
    }

    #[test]
    fn test_record_probe_success_resets_failures_and_cooldown() {
        let now = Instant::now();
        let mut h = NodeHealth::default();
        h.record_failure(Some(500), Some("boom".into()), now);
        assert_eq!(h.consecutive_failures, 1);
        assert!(h.cooldown_until.is_some());

        h.record_probe(
            &ok_outcome(Capability::GithubRelease, 120, Some(512_000)),
            0,
            now,
        );
        assert!(h.last_ok);
        assert_eq!(h.consecutive_failures, 0);
        assert!(h.cooldown_until.is_none());
        assert!(h.score > 0.0);
        assert_eq!(h.throughput_bps, Some(512_000));
        assert!(h.last_reason.is_none());
    }

    #[test]
    fn test_is_in_cooldown_boundary() {
        let now = Instant::now();
        let h = NodeHealth {
            cooldown_until: Some(now + Duration::from_secs(10)),
            ..Default::default()
        };
        assert!(h.is_in_cooldown(now));
        assert!(h.is_in_cooldown(now + Duration::from_secs(9)));
        // 到期后不再处于冷却
        assert!(!h.is_in_cooldown(now + Duration::from_secs(10)));
        assert!(!h.is_in_cooldown(now + Duration::from_secs(11)));
    }
}
