use crate::core::ecosystem::{initial_ecosystem_list, probe_all_ecosystems, EcosystemStatus};
use crate::core::model::{Capability, MirrorNode, NodeHealth, ProbeOutcome};
use crate::core::probe::Prober;
use futures_util::stream::{self, StreamExt};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;

#[derive(Debug, Clone)]
pub struct RankedNode {
    pub node: MirrorNode,
    pub health: NodeHealth,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeStatusView {
    pub id: String,
    pub group: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub throughput_bps: Option<u64>,
    pub score: f64,
    pub in_cooldown: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CapabilityStatusView {
    pub capability: String,
    pub nodes: Vec<NodeStatusView>,
    pub direct: Option<DirectStatusView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirectStatusView {
    pub ok: bool,
    pub latency_ms: u64,
    pub throughput_bps: Option<u64>,
    pub preferred: bool,
    pub status_code: Option<u16>,
    /// 结构化失败原因（`dns-fail` / `tcp-timeout` / `tls-fail` 等）
    pub reason: Option<String>,
    /// 原始错误链，仅本地诊断用，URL 与 query 已脱敏
    pub detail: Option<String>,
}

/// Limits apply to the sampled capability only.
const DIRECT_PREFERRED_THRESHOLD_MS: u64 = 450;
const DIRECT_RELEASE_MIN_BPS: u64 = 512 * 1024;

/// 统一测速与容灾调度内核
pub struct Scheduler {
    nodes: RwLock<Vec<MirrorNode>>,
    /// (node_id, capability) -> NodeHealth
    health: RwLock<HashMap<(String, Capability), NodeHealth>>,
    /// 最近一次对应能力的直连实测结果
    direct: RwLock<HashMap<Capability, ProbeOutcome>>,
    /// 语言包管理器与工具生态镜像实测推荐（npm / PyPI / Cargo / Go / HF / Rustup）
    ecosystems: RwLock<Vec<EcosystemStatus>>,
    prober: Arc<Prober>,
}

impl Scheduler {
    pub fn new(nodes: Vec<MirrorNode>, prober: Prober) -> Self {
        Self {
            nodes: RwLock::new(nodes),
            health: RwLock::new(HashMap::new()),
            direct: RwLock::new(HashMap::new()),
            ecosystems: RwLock::new(initial_ecosystem_list()),
            prober: Arc::new(prober),
        }
    }

    pub async fn probe_ecosystems(&self) -> Vec<EcosystemStatus> {
        let res = probe_all_ecosystems().await;
        *self.ecosystems.write().await = res.clone();
        res
    }

    pub async fn ecosystem_snapshot(&self) -> Vec<EcosystemStatus> {
        self.ecosystems.read().await.clone()
    }

    async fn probe_direct_github(&self) {
        let probes = self.prober.probe_direct_github().await;
        self.record_direct_probes(probes).await;
    }

    pub(crate) async fn record_direct_probes(
        &self,
        probes: impl IntoIterator<Item = ProbeOutcome>,
    ) {
        let mut direct = self.direct.write().await;
        direct.extend(probes.into_iter().map(|p| (p.capability, p)));
    }

    pub async fn direct_github_ms(&self) -> Option<u64> {
        self.direct
            .read()
            .await
            .get(&Capability::GithubRaw)
            .filter(|probe| probe.ok)
            .map(|probe| probe.latency_ms)
    }

    pub async fn should_prefer_direct_github(&self, cap: Capability) -> bool {
        self.direct
            .read()
            .await
            .get(&cap)
            .is_some_and(|probe| Self::direct_is_preferred(cap, probe))
    }

    fn direct_is_preferred(cap: Capability, probe: &ProbeOutcome) -> bool {
        probe.ok
            && probe.latency_ms <= DIRECT_PREFERRED_THRESHOLD_MS
            && (cap != Capability::GithubRelease
                || probe.throughput_bps.unwrap_or(0) >= DIRECT_RELEASE_MIN_BPS)
    }

    /// 直连选路器：未启用选路时返回 `None`，网关据此保持旧行为
    pub(crate) fn ip_router(&self) -> Option<std::sync::Arc<crate::core::github_ip::IpRouter>> {
        self.prober.ip_router()
    }

    pub(crate) async fn ip_status(&self) -> Option<Vec<crate::core::github_ip::PinView>> {
        let router = self.ip_router()?;
        Some(router.status().await)
    }

    pub async fn mark_direct_unavailable(&self, cap: Capability) {
        self.direct.write().await.remove(&cap);
    }

    /// 并发探测全部能力、直连基准与包管理器镜像（并行执行，大幅缩短首轮测速等待）
    pub async fn probe_all(&self, concurrency: usize) {
        let (_, _, _, _, _, _) = tokio::join!(
            self.probe_direct_github(),
            self.probe_capability(Capability::GithubRelease, concurrency),
            self.probe_capability(Capability::GithubRaw, concurrency),
            self.probe_capability(Capability::GitClone, concurrency),
            self.probe_capability(Capability::DockerRegistry, concurrency),
            self.probe_ecosystems(),
        );
    }

    /// 替换运行期候选池节点（用于远程清单刷新后热更新）
    pub async fn replace_nodes(&self, new_nodes: Vec<MirrorNode>) {
        *self.nodes.write().await = new_nodes;
    }

    /// 并发探测指定能力下的所有候选节点
    pub async fn probe_capability(&self, cap: Capability, concurrency: usize) -> Vec<ProbeOutcome> {
        let targets: Vec<MirrorNode> = {
            let nodes = self.nodes.read().await;
            nodes.iter().filter(|n| n.supports(cap)).cloned().collect()
        };

        let prober = Arc::clone(&self.prober);
        let outcomes: Vec<ProbeOutcome> = stream::iter(targets)
            .map(move |node| {
                let prober = Arc::clone(&prober);
                async move { prober.probe(&node, cap).await }
            })
            .buffer_unordered(concurrency.max(1))
            .collect()
            .await;

        let now = Instant::now();
        let nodes = self.nodes.read().await;
        let bias_map: HashMap<&str, i32> = nodes
            .iter()
            .map(|n| (n.id.as_str(), n.priority_bias))
            .collect();

        let mut health = self.health.write().await;
        for outcome in &outcomes {
            let bias = bias_map.get(outcome.node_id.as_str()).copied().unwrap_or(0);
            let entry = health
                .entry((outcome.node_id.clone(), outcome.capability))
                .or_default();
            entry.record_probe(outcome, bias, now);
        }

        outcomes
    }

    /// 手动写入单条探活结果（便于测试或外部探测注入）
    pub async fn apply_probe_outcome(&self, outcome: &ProbeOutcome) {
        let now = Instant::now();
        let bias = {
            let nodes = self.nodes.read().await;
            nodes
                .iter()
                .find(|n| n.id == outcome.node_id)
                .map(|n| n.priority_bias)
                .unwrap_or(0)
        };
        let mut health = self.health.write().await;
        let entry = health
            .entry((outcome.node_id.clone(), outcome.capability))
            .or_default();
        entry.record_probe(outcome, bias, now);
    }

    /// 报告某节点在运行期请求失败，立即触发冷却降级
    pub async fn report_failure(
        &self,
        node_id: &str,
        cap: Capability,
        status_code: Option<u16>,
        reason: impl Into<String>,
    ) {
        let mut health = self.health.write().await;
        let entry = health.entry((node_id.to_string(), cap)).or_default();
        entry.record_failure(status_code, Some(reason.into()), Instant::now());
    }

    /// 获取某能力下按评分降序排列的可用节点（已过滤冷却中节点，并尽量按 group 分散主备）
    pub async fn select_candidates(&self, cap: Capability, limit: usize) -> Vec<RankedNode> {
        let now = Instant::now();
        let nodes = self.nodes.read().await;
        let health = self.health.read().await;

        let mut available: Vec<RankedNode> = nodes
            .iter()
            .filter(|n| n.supports(cap))
            .filter_map(|n| {
                let h = health.get(&(n.id.clone(), cap))?;
                if h.last_ok && !h.is_in_cooldown(now) {
                    Some(RankedNode {
                        node: n.clone(),
                        health: h.clone(),
                    })
                } else {
                    None
                }
            })
            .collect();

        available.sort_by(|a, b| {
            b.health
                .score
                .partial_cmp(&a.health.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // 优先保证不同 group（运维方/CDN）分散在前排，提升容灾多样性
        let mut diverse = Vec::with_capacity(limit.min(available.len()));
        let mut overflow = Vec::new();
        let mut seen_groups = HashSet::new();

        for item in available {
            if seen_groups.insert(item.node.group.clone()) {
                diverse.push(item);
            } else {
                overflow.push(item);
            }
        }
        diverse.extend(overflow);
        diverse.truncate(limit);
        diverse
    }

    /// 导出所有能力下各节点的当前健康与评分快照（供 `/api/status` 与 Web 面板展示）
    pub async fn status_snapshot(&self) -> Vec<CapabilityStatusView> {
        let now = Instant::now();
        let nodes = self.nodes.read().await;
        let health = self.health.read().await;
        let direct = self.direct.read().await;

        let all_caps = [
            Capability::GithubRelease,
            Capability::GithubRaw,
            Capability::GitClone,
            Capability::DockerRegistry,
        ];

        all_caps
            .into_iter()
            .map(|cap| {
                let mut list: Vec<NodeStatusView> = nodes
                    .iter()
                    .filter(|n| n.supports(cap))
                    .map(|n| {
                        let h = health.get(&(n.id.clone(), cap));
                        match h {
                            Some(h) => NodeStatusView {
                                id: n.id.clone(),
                                group: n.group.clone(),
                                ok: h.last_ok && !h.is_in_cooldown(now),
                                latency_ms: h.latency_ms,
                                throughput_bps: h.throughput_bps,
                                score: h.score,
                                in_cooldown: h.is_in_cooldown(now),
                                reason: h.last_reason.clone(),
                            },
                            None => NodeStatusView {
                                id: n.id.clone(),
                                group: n.group.clone(),
                                ok: false,
                                latency_ms: 0,
                                throughput_bps: None,
                                score: 0.0,
                                in_cooldown: false,
                                reason: Some("unprobed".to_string()),
                            },
                        }
                    })
                    .collect();

                list.sort_by(|a, b| {
                    b.ok.cmp(&a.ok).then_with(|| {
                        b.score
                            .partial_cmp(&a.score)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                });

                CapabilityStatusView {
                    capability: cap.as_str().to_string(),
                    nodes: list,
                    direct: direct.get(&cap).map(|probe| DirectStatusView {
                        ok: probe.ok,
                        latency_ms: probe.latency_ms,
                        throughput_bps: probe.throughput_bps,
                        preferred: Self::direct_is_preferred(cap, probe),
                        status_code: probe.status_code,
                        reason: probe.reason.clone(),
                        detail: probe.detail.clone(),
                    }),
                }
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "scheduler_tests.rs"]
mod tests;
