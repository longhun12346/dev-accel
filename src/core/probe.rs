use super::github_ip::IpRouter;
use crate::core::model::{Capability, MirrorNode, ProbeOutcome};
use reqwest::Client;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const PROBE_RELEASE_URL: &str =
    "https://github.com/jqlang/jq/releases/download/jq-1.7.1/jq-windows-amd64.exe";
const PROBE_RELEASE_RANGE: &str = "bytes=0-262143"; // 256KB，兼顾真实带宽测速与低流量消耗
const PROBE_RAW_URL: &str = "https://raw.githubusercontent.com/octocat/Hello-World/master/README";
const PROBE_GIT_REFS_URL: &str =
    "https://github.com/octocat/Hello-World.git/info/refs?service=git-upload-pack";
const DOCKER_UA: &str = "docker/27.3.1 go/go1.22.7 git-commit/41ca978 kernel/5.15.153.1-microsoft-standard-WSL2 os/linux arch/amd64";

pub struct Prober {
    client: super::network::ForwardingClient,
    no_redirect_client: Client,
    timeout: Duration,
    /// 直连探活结果决定是否启用 GitHub 选路（`auto` 模式）
    router: Option<Arc<IpRouter>>,
}

impl Prober {
    pub fn new(timeout: Duration) -> anyhow::Result<Self> {
        Self::new_with_router(timeout, None)
    }

    /// 带上选路解析器构造：直连探针本身也走选路，测出来的才是真实可用性
    pub fn new_with_router(
        timeout: Duration,
        router: Option<Arc<IpRouter>>,
    ) -> anyhow::Result<Self> {
        let client = super::network::forwarding_client_with_router(timeout, router.clone())?;
        let no_redirect_client =
            super::network::client_with_router(timeout, None, false, router.clone())?;

        Ok(Self {
            client,
            no_redirect_client,
            timeout,
            router,
        })
    }

    pub(crate) fn ip_router(&self) -> Option<Arc<IpRouter>> {
        self.router.clone()
    }

    pub async fn probe(&self, node: &MirrorNode, cap: Capability) -> ProbeOutcome {
        let started = Instant::now();
        tokio::time::timeout(self.timeout, self.probe_inner(node, cap))
            .await
            .unwrap_or_else(|_| fail(&node.id, cap, started, None, "timeout"))
    }

    async fn probe_inner(&self, node: &MirrorNode, cap: Capability) -> ProbeOutcome {
        match cap {
            Capability::GithubRelease => {
                self.probe_github_release(&node.id, &node.build_github_url(PROBE_RELEASE_URL))
                    .await
            }
            Capability::GithubRaw => {
                self.probe_github_raw(&node.id, &node.build_github_url(PROBE_RAW_URL))
                    .await
            }
            Capability::GitClone => {
                self.probe_git_clone(&node.id, &node.build_github_url(PROBE_GIT_REFS_URL))
                    .await
            }
            Capability::DockerRegistry => self.probe_docker_registry(node).await,
        }
    }

    pub async fn probe_direct_github(&self) -> [ProbeOutcome; 3] {
        let (release, raw, git) = tokio::join!(
            self.probe_github_release("DIRECT", PROBE_RELEASE_URL),
            self.probe_github_raw("DIRECT", PROBE_RAW_URL),
            self.probe_git_clone("DIRECT", PROBE_GIT_REFS_URL),
        );
        let outcomes = [release, raw, git];
        self.observe_direct(&outcomes);
        outcomes
    }

    /// 直连出现解析/连接/TLS 类失败时启用选路；三项都通就退回系统 DNS。
    ///
    /// 只有 `auto` 模式受这里影响，`off` 与 `always` 由 `IpRouter` 自己决定。
    fn observe_direct(&self, outcomes: &[ProbeOutcome; 3]) {
        let Some(router) = &self.router else {
            return;
        };
        if router.mode() != crate::env::config::GithubIpRouting::Auto {
            return;
        }
        if outcomes
            .iter()
            .any(|o| o.reason.as_deref().is_some_and(engages_routing))
        {
            router.engage();
            // 拨开关不产生 pin：不预热的话下一次请求还要现场选路，
            // 用户看到的就是「已启用，等待选路结果」。
            router.prewarm();
        } else if outcomes.iter().all(|o| o.ok) {
            router.disengage();
        }
    }

    /// 探活 GitHub Release：通过 256KB Range 请求同时校验 PE 文件头 (`MZ`) 与真实下载吞吐速率
    async fn probe_github_release(&self, id: &str, url: &str) -> ProbeOutcome {
        let t0 = Instant::now();
        let request = match self.client.get(url, true) {
            Ok(request) => request,
            Err(_) => {
                return fail(
                    id,
                    Capability::GithubRelease,
                    t0,
                    None,
                    "blocked-upstream-url",
                )
            }
        };
        match request
            .timeout(self.timeout)
            .header(reqwest::header::USER_AGENT, "dev-accel/0.1")
            .header(reqwest::header::RANGE, PROBE_RELEASE_RANGE)
            .send()
            .await
        {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if code == 429 {
                    return fail(
                        id,
                        Capability::GithubRelease,
                        t0,
                        Some(code),
                        "rate-limited-429",
                    );
                }
                if !resp.status().is_success() {
                    return fail(
                        id,
                        Capability::GithubRelease,
                        t0,
                        Some(code),
                        format!("http-{code}"),
                    );
                }
                match read_release_sample(resp).await {
                    Ok(bytes) => {
                        let elapsed = t0.elapsed();
                        // Windows PE 可执行文件以 "MZ" 开头，且至少返回 64KB，彻底杜绝假阳性静态页
                        if bytes.len() >= 65_536 && bytes.starts_with(b"MZ") {
                            let bps = calc_bps(bytes.len(), elapsed);
                            ProbeOutcome {
                                node_id: id.to_string(),
                                capability: Capability::GithubRelease,
                                ok: true,
                                latency_ms: elapsed.as_millis() as u64,
                                throughput_bps: Some(bps),
                                status_code: Some(code),
                                reason: None,
                                detail: None,
                            }
                        } else {
                            fail(
                                id,
                                Capability::GithubRelease,
                                t0,
                                Some(code),
                                format!("fake-200-len-{}", bytes.len()),
                            )
                        }
                    }
                    Err(e) => fail(
                        id,
                        Capability::GithubRelease,
                        t0,
                        Some(code),
                        format!("body-err: {}", e.without_url()),
                    ),
                }
            }
            Err(e) => {
                let (kind, detail) = classify_error(&e);
                fail_detailed(id, Capability::GithubRelease, t0, None, kind, detail)
            }
        }
    }

    /// 探活 GitHub Raw：校验 README 真实内容
    async fn probe_github_raw(&self, id: &str, url: &str) -> ProbeOutcome {
        let t0 = Instant::now();
        let request = match self.client.get(url, true) {
            Ok(request) => request,
            Err(_) => return fail(id, Capability::GithubRaw, t0, None, "blocked-upstream-url"),
        };
        match request.timeout(self.timeout).send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if code == 429 {
                    return fail(
                        id,
                        Capability::GithubRaw,
                        t0,
                        Some(code),
                        "rate-limited-429",
                    );
                }
                if !resp.status().is_success() {
                    return fail(
                        id,
                        Capability::GithubRaw,
                        t0,
                        Some(code),
                        format!("http-{code}"),
                    );
                }
                match super::network::bounded_bytes(resp, 64 * 1024).await {
                    Ok(bytes) => {
                        let text = String::from_utf8_lossy(&bytes);
                        if text.trim() == "Hello World!" {
                            ProbeOutcome {
                                node_id: id.to_string(),
                                capability: Capability::GithubRaw,
                                ok: true,
                                latency_ms: t0.elapsed().as_millis() as u64,
                                throughput_bps: None,
                                status_code: Some(code),
                                reason: None,
                                detail: None,
                            }
                        } else {
                            fail(
                                id,
                                Capability::GithubRaw,
                                t0,
                                Some(code),
                                format!("fake-200-len-{}", text.len()),
                            )
                        }
                    }
                    Err(_) => fail(
                        id,
                        Capability::GithubRaw,
                        t0,
                        Some(code),
                        "body-read-or-limit",
                    ),
                }
            }
            Err(e) => {
                let (kind, detail) = classify_error(&e);
                fail_detailed(id, Capability::GithubRaw, t0, None, kind, detail)
            }
        }
    }

    /// 探活 Git Clone：校验 `info/refs?service=git-upload-pack` 协议头与 pkt-line 首行
    async fn probe_git_clone(&self, id: &str, url: &str) -> ProbeOutcome {
        let t0 = Instant::now();
        let request = match self.client.get(url, true) {
            Ok(request) => request,
            Err(_) => return fail(id, Capability::GitClone, t0, None, "blocked-upstream-url"),
        };
        match request.timeout(self.timeout).send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if code == 429 {
                    return fail(id, Capability::GitClone, t0, Some(code), "rate-limited-429");
                }
                if !resp.status().is_success() {
                    return fail(
                        id,
                        Capability::GitClone,
                        t0,
                        Some(code),
                        format!("http-{code}"),
                    );
                }
                let ct_ok = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.contains("x-git-upload-pack-advertisement"));
                match super::network::bounded_bytes(resp, 256 * 1024).await {
                    Ok(bytes) => {
                        let prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(64)]);
                        if ct_ok && prefix.contains("# service=git-upload-pack") {
                            ProbeOutcome {
                                node_id: id.to_string(),
                                capability: Capability::GitClone,
                                ok: true,
                                latency_ms: t0.elapsed().as_millis() as u64,
                                throughput_bps: None,
                                status_code: Some(code),
                                reason: None,
                                detail: None,
                            }
                        } else {
                            fail(id, Capability::GitClone, t0, Some(code), "invalid-git-refs")
                        }
                    }
                    Err(_) => fail(
                        id,
                        Capability::GitClone,
                        t0,
                        Some(code),
                        "body-read-or-limit",
                    ),
                }
            }
            Err(e) => {
                let (kind, detail) = classify_error(&e);
                fail_detailed(id, Capability::GitClone, t0, None, kind, detail)
            }
        }
    }

    /// 探活 Docker Registry v2：带标准 Docker UA，完整验证 `/v2/` -> (Token) -> `manifests/latest`
    async fn probe_docker_registry(&self, node: &MirrorNode) -> ProbeOutcome {
        let base = node.base_url.trim_end_matches('/');
        let t0 = Instant::now();
        let origin = match reqwest::Url::parse(base) {
            Ok(url) if super::network::validate(&url, Some(&url)).is_ok() => url,
            _ => {
                return fail(
                    &node.id,
                    Capability::DockerRegistry,
                    t0,
                    None,
                    "blocked-registry-url",
                )
            }
        };

        let v2_resp = match self
            .no_redirect_client
            .get(format!("{base}/v2/"))
            .timeout(self.timeout)
            .header("User-Agent", DOCKER_UA)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return fail(
                    &node.id,
                    Capability::DockerRegistry,
                    t0,
                    None,
                    classify_error(&e).0,
                )
            }
        };
        let v2_code = v2_resp.status().as_u16();
        if v2_code == 429 {
            return fail(
                &node.id,
                Capability::DockerRegistry,
                t0,
                Some(v2_code),
                "rate-limited-429",
            );
        }
        if v2_code != 200 && v2_code != 401 {
            return fail(
                &node.id,
                Capability::DockerRegistry,
                t0,
                Some(v2_code),
                format!("v2-http-{v2_code}"),
            );
        }

        let accept = "application/vnd.docker.distribution.manifest.v2+json, application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json";
        let manifest_url = format!("{base}/v2/library/hello-world/manifests/latest");

        let client = match super::network::client(Duration::from_secs(8), Some(&origin), true) {
            Ok(client) => client,
            Err(_) => {
                return fail(
                    &node.id,
                    Capability::DockerRegistry,
                    t0,
                    None,
                    "registry-client-error",
                )
            }
        };
        let mut req = client
            .get(&manifest_url)
            .timeout(self.timeout)
            .header("User-Agent", DOCKER_UA)
            .header("Accept", accept);

        if v2_code == 401 {
            match crate::core::registry_auth::fetch(
                v2_resp.headers(),
                "repository:library/hello-world:pull",
                DOCKER_UA,
                &manifest_url,
            )
            .await
            .and_then(|t| t.into_value())
            {
                Some(tok) => req = req.bearer_auth(tok),
                None => {
                    return fail(
                        &node.id,
                        Capability::DockerRegistry,
                        t0,
                        Some(401),
                        "token-fetch-failed",
                    )
                }
            }
        }

        match req.send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if code == 429 {
                    return fail(
                        &node.id,
                        Capability::DockerRegistry,
                        t0,
                        Some(code),
                        "rate-limited-429",
                    );
                }
                if !resp.status().is_success() {
                    return fail(
                        &node.id,
                        Capability::DockerRegistry,
                        t0,
                        Some(code),
                        format!("manifest-http-{code}"),
                    );
                }
                let manifest = match super::network::bounded_bytes(resp, 1024 * 1024).await {
                    Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes).ok(),
                    Err(_) => None,
                };
                match manifest {
                    Some(v) if v.get("schemaVersion").is_some() || v.get("manifests").is_some() => {
                        ProbeOutcome {
                            node_id: node.id.clone(),
                            capability: Capability::DockerRegistry,
                            ok: true,
                            latency_ms: t0.elapsed().as_millis() as u64,
                            throughput_bps: None,
                            status_code: Some(code),
                            reason: None,
                            detail: None,
                        }
                    }
                    _ => fail(
                        &node.id,
                        Capability::DockerRegistry,
                        t0,
                        Some(code),
                        "invalid-manifest-json",
                    ),
                }
            }
            Err(e) => {
                let (kind, detail) = classify_error(&e);
                fail_detailed(&node.id, Capability::DockerRegistry, t0, None, kind, detail)
            }
        }
    }
}

// 部分上游忽略 Range；测够样本即释放响应，不下载整个安装包。
async fn read_release_sample(mut response: reqwest::Response) -> reqwest::Result<Vec<u8>> {
    const LIMIT: usize = 256 * 1024;
    let mut sample = Vec::with_capacity(LIMIT);
    while sample.len() < LIMIT {
        let Some(chunk) = response.chunk().await? else {
            break;
        };
        let take = chunk.len().min(LIMIT - sample.len());
        sample.extend_from_slice(&chunk[..take]);
    }
    Ok(sample)
}

fn calc_bps(bytes: usize, elapsed: Duration) -> u64 {
    let secs = elapsed.as_secs_f64().max(0.001);
    ((bytes as f64) / secs) as u64
}

fn fail(
    id: &str,
    cap: Capability,
    t0: Instant,
    status_code: Option<u16>,
    reason: impl Into<String>,
) -> ProbeOutcome {
    fail_detailed(id, cap, t0, status_code, reason, None)
}

fn fail_detailed(
    id: &str,
    cap: Capability,
    t0: Instant,
    status_code: Option<u16>,
    reason: impl Into<String>,
    detail: Option<String>,
) -> ProbeOutcome {
    ProbeOutcome {
        node_id: id.to_string(),
        capability: cap,
        ok: false,
        latency_ms: t0.elapsed().as_millis() as u64,
        throughput_bps: None,
        status_code,
        reason: Some(reason.into()),
        detail,
    }
}

/// 把 reqwest 传输错误拆成可分辨的阶段，供控制台直接显示"卡在哪一环"。
///
/// 返回 `(kind, detail)`：`kind` 是稳定的短码，`detail` 是原始错误链
/// （URL 与 query 已替换为占位符，不含查询参数与 userinfo）。
fn classify_error(e: &reqwest::Error) -> (&'static str, Option<String>) {
    let detail = describe_error(e);
    let kind = classify_markers(
        &detail.to_ascii_lowercase(),
        e.is_timeout(),
        e.is_connect(),
        e.is_body() || e.is_decode(),
    );
    (kind, Some(detail))
}

/// 连接被对端重置的标记。
///
/// `reqwest` 只在连接建立阶段才置 `is_connect()`；连接已经建好、正在发请求或
/// 等响应头时被 RST，会被归成普通的 request/body 错误。但对选路来说这跟
/// connect 阶段的 reset 没有区别——都是"这个 IP 现在不可用"，必须照样换点。
/// 覆盖：Windows `10054` / "远程主机强迫关闭了一个现有的连接"、
/// POSIX `ECONNRESET` / "Connection reset by peer"、以及半关闭写失败的 broken pipe。
const RESET_MARKERS: &[&str] = &[
    "reset",
    "econnreset",
    "10054",
    "10053",
    "broken pipe",
    "connection aborted",
    "强迫关闭",
];

/// 纯函数分类器：用固定的错误文本覆盖全部阶段，避免依赖真实网络时序。
fn classify_markers(lower: &str, timeout: bool, connect: bool, body: bool) -> &'static str {
    if timeout {
        return if connect {
            "tcp-timeout"
        } else {
            "first-byte-timeout"
        };
    }
    // 重置判定不看阶段：建连后被 RST 也要让选路丢掉这个 IP，否则 pin 会一直
    // 指着坏点直到 TTL 到期（表现为同一域名的请求连续 502）。
    if contains_any(lower, RESET_MARKERS) {
        return "tcp-reset";
    }
    if connect {
        if contains_any(
            lower,
            &["dns", "lookup", "resolve", "nodename nor servname"],
        ) {
            "dns-fail"
        } else if contains_any(
            lower,
            &[
                "tls",
                "handshake",
                "certificate",
                "invalid peer",
                "corrupt message",
                "alert",
                "bad signature",
                "unknown issuer",
                "unknown ca",
                "no certificates",
            ],
        ) {
            "tls-fail"
        } else if contains_any(
            lower,
            &[
                "reset",
                "refused",
                "unreachable",
                "broken pipe",
                "network is down",
            ],
        ) {
            "tcp-reset"
        } else {
            "connect-err"
        }
    } else if body {
        "body-err"
    } else {
        "request-err"
    }
}

/// 供网关转发出错时标注原因：稳定的短码 + 已脱敏的错误链
pub(crate) fn describe_transport_error(e: &reqwest::Error) -> (&'static str, String) {
    let (kind, detail) = classify_error(e);
    (kind, detail.unwrap_or_default())
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

/// 这些失败说明"拿到的地址可能有问题"，值得让选路试一次
fn engages_routing(reason: &str) -> bool {
    matches!(
        reason,
        "dns-fail" | "tcp-timeout" | "tcp-reset" | "tls-fail"
    )
}

/// 拼接错误链文本，便于判断失败发生在解析、连接还是 TLS 阶段。
///
/// reqwest 的 `Display` 会带上完整 URL，这里按实际 URL 与 query 做替换，
/// 保证诊断文本不含查询参数或 userinfo。
fn describe_error(e: &reqwest::Error) -> String {
    fn push(parts: &mut Vec<String>, text: String) {
        if !text.is_empty() && !parts.contains(&text) {
            parts.push(text);
        }
    }

    let mut parts: Vec<String> = Vec::new();
    let mut head = e.to_string();
    if let Some(url) = e.url() {
        head = head.replace(url.as_str(), "<url>");
        if let Some(query) = url.query() {
            head = head.replace(query, "<query>");
        }
    }
    push(&mut parts, head);
    let mut source = std::error::Error::source(e);
    while let Some(err) = source {
        push(&mut parts, err.to_string());
        source = err.source();
    }
    parts.join(": ")
}

#[cfg(test)]
#[path = "probe_regression_tests.rs"]
mod regression_tests;
