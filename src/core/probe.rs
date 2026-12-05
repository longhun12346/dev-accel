use crate::core::model::{Capability, MirrorNode, ProbeOutcome};
use reqwest::Client;
use std::time::{Duration, Instant};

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
}

impl Prober {
    pub fn new(timeout: Duration) -> anyhow::Result<Self> {
        let client = super::network::forwarding_client(timeout)?;

        let no_redirect_client = super::network::client(timeout, None, false)?;

        Ok(Self {
            client,
            no_redirect_client,
            timeout,
        })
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
        [release, raw, git]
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
            Err(e) => fail(id, Capability::GithubRelease, t0, None, short_err(&e)),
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
            Err(e) => fail(id, Capability::GithubRaw, t0, None, short_err(&e)),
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
            Err(e) => fail(id, Capability::GitClone, t0, None, short_err(&e)),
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
                    short_err(&e),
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
            Err(e) => fail(
                &node.id,
                Capability::DockerRegistry,
                t0,
                None,
                short_err(&e),
            ),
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
    ProbeOutcome {
        node_id: id.to_string(),
        capability: cap,
        ok: false,
        latency_ms: t0.elapsed().as_millis() as u64,
        throughput_bps: None,
        status_code,
        reason: Some(reason.into()),
    }
}

fn short_err(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timeout".to_string()
    } else if e.is_connect() {
        "connect-err".to_string()
    } else {
        "request-err".to_string()
    }
}

#[cfg(test)]
#[path = "probe_regression_tests.rs"]
mod regression_tests;
