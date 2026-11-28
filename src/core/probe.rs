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
    client: Client,
    no_redirect_client: Client,
}

impl Prober {
    pub fn new(timeout: Duration) -> anyhow::Result<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .timeout(timeout)
            .user_agent("dev-accel/0.1")
            .build()?;

        let no_redirect_client = Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(DOCKER_UA)
            .build()?;

        Ok(Self {
            client,
            no_redirect_client,
        })
    }

    pub async fn probe(&self, node: &MirrorNode, cap: Capability) -> ProbeOutcome {
        match cap {
            Capability::GithubRelease => self.probe_github_release(node).await,
            Capability::GithubRaw => self.probe_github_raw(node).await,
            Capability::GitClone => self.probe_git_clone(node).await,
            Capability::DockerRegistry => self.probe_docker_registry(node).await,
        }
    }

    /// 探测本机直连 GitHub 的延迟（毫秒）；超时或失败返回 None
    pub async fn probe_direct_github_ms(&self) -> Option<u64> {
        let t0 = Instant::now();
        let resp = self.client.get(PROBE_RAW_URL).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let text = resp.text().await.ok()?;
        if text.trim() == "Hello World!" {
            Some(t0.elapsed().as_millis() as u64)
        } else {
            None
        }
    }

    /// 探活 GitHub Release：通过 256KB Range 请求同时校验 PE 文件头 (`MZ`) 与真实下载吞吐速率
    async fn probe_github_release(&self, node: &MirrorNode) -> ProbeOutcome {
        let url = node.build_github_url(PROBE_RELEASE_URL);
        let t0 = Instant::now();
        match self
            .client
            .get(&url)
            .header(reqwest::header::RANGE, PROBE_RELEASE_RANGE)
            .send()
            .await
        {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if code == 429 {
                    return fail(node, Capability::GithubRelease, t0, Some(code), "rate-limited-429");
                }
                if !resp.status().is_success() {
                    return fail(node, Capability::GithubRelease, t0, Some(code), format!("http-{code}"));
                }
                match resp.bytes().await {
                    Ok(bytes) => {
                        let elapsed = t0.elapsed();
                        // Windows PE 可执行文件以 "MZ" 开头，且至少返回 64KB，彻底杜绝假阳性静态页
                        if bytes.len() >= 65_536 && bytes.starts_with(b"MZ") {
                            let bps = calc_bps(bytes.len(), elapsed);
                            ProbeOutcome {
                                node_id: node.id.clone(),
                                capability: Capability::GithubRelease,
                                ok: true,
                                latency_ms: elapsed.as_millis() as u64,
                                throughput_bps: Some(bps),
                                status_code: Some(code),
                                reason: None,
                            }
                        } else {
                            fail(
                                node,
                                Capability::GithubRelease,
                                t0,
                                Some(code),
                                format!("fake-200-len-{}", bytes.len()),
                            )
                        }
                    }
                    Err(e) => fail(node, Capability::GithubRelease, t0, Some(code), format!("body-err: {e}")),
                }
            }
            Err(e) => fail(node, Capability::GithubRelease, t0, None, short_err(&e)),
        }
    }

    /// 探活 GitHub Raw：校验 README 真实内容
    async fn probe_github_raw(&self, node: &MirrorNode) -> ProbeOutcome {
        let url = node.build_github_url(PROBE_RAW_URL);
        let t0 = Instant::now();
        match self.client.get(&url).send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if code == 429 {
                    return fail(node, Capability::GithubRaw, t0, Some(code), "rate-limited-429");
                }
                if !resp.status().is_success() {
                    return fail(node, Capability::GithubRaw, t0, Some(code), format!("http-{code}"));
                }
                match resp.text().await {
                    Ok(text) => {
                        if text.trim() == "Hello World!" {
                            ProbeOutcome {
                                node_id: node.id.clone(),
                                capability: Capability::GithubRaw,
                                ok: true,
                                latency_ms: t0.elapsed().as_millis() as u64,
                                throughput_bps: None,
                                status_code: Some(code),
                                reason: None,
                            }
                        } else {
                            fail(
                                node,
                                Capability::GithubRaw,
                                t0,
                                Some(code),
                                format!("fake-200-len-{}", text.len()),
                            )
                        }
                    }
                    Err(e) => fail(node, Capability::GithubRaw, t0, Some(code), format!("body-err: {e}")),
                }
            }
            Err(e) => fail(node, Capability::GithubRaw, t0, None, short_err(&e)),
        }
    }

    /// 探活 Git Clone：校验 `info/refs?service=git-upload-pack` 协议头与 pkt-line 首行
    async fn probe_git_clone(&self, node: &MirrorNode) -> ProbeOutcome {
        let url = node.build_github_url(PROBE_GIT_REFS_URL);
        let t0 = Instant::now();
        match self.client.get(&url).send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if code == 429 {
                    return fail(node, Capability::GitClone, t0, Some(code), "rate-limited-429");
                }
                if !resp.status().is_success() {
                    return fail(node, Capability::GitClone, t0, Some(code), format!("http-{code}"));
                }
                let ct_ok = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.contains("x-git-upload-pack-advertisement"));
                match resp.bytes().await {
                    Ok(bytes) => {
                        let prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(64)]);
                        if ct_ok && prefix.contains("# service=git-upload-pack") {
                            ProbeOutcome {
                                node_id: node.id.clone(),
                                capability: Capability::GitClone,
                                ok: true,
                                latency_ms: t0.elapsed().as_millis() as u64,
                                throughput_bps: None,
                                status_code: Some(code),
                                reason: None,
                            }
                        } else {
                            fail(node, Capability::GitClone, t0, Some(code), "invalid-git-refs")
                        }
                    }
                    Err(e) => fail(node, Capability::GitClone, t0, Some(code), format!("body-err: {e}")),
                }
            }
            Err(e) => fail(node, Capability::GitClone, t0, None, short_err(&e)),
        }
    }

    /// 探活 Docker Registry v2：带标准 Docker UA，完整验证 `/v2/` -> (Token) -> `manifests/latest`
    async fn probe_docker_registry(&self, node: &MirrorNode) -> ProbeOutcome {
        let base = node.base_url.trim_end_matches('/');
        let t0 = Instant::now();

        let v2_resp = match self.no_redirect_client.get(format!("{base}/v2/")).send().await {
            Ok(r) => r,
            Err(e) => return fail(node, Capability::DockerRegistry, t0, None, short_err(&e)),
        };
        let v2_code = v2_resp.status().as_u16();
        if v2_code == 429 {
            return fail(node, Capability::DockerRegistry, t0, Some(v2_code), "rate-limited-429");
        }
        if v2_code != 200 && v2_code != 401 {
            return fail(node, Capability::DockerRegistry, t0, Some(v2_code), format!("v2-http-{v2_code}"));
        }

        let accept = "application/vnd.docker.distribution.manifest.v2+json, application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json";
        let manifest_url = format!("{base}/v2/library/hello-world/manifests/latest");

        let mut req = self.client.get(&manifest_url).header("User-Agent", DOCKER_UA).header("Accept", accept);

        if v2_code == 401 {
            let www = v2_resp
                .headers()
                .get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            match self.fetch_bearer_token(www, "repository:library/hello-world:pull").await {
                Some(tok) => req = req.bearer_auth(tok),
                None => return fail(node, Capability::DockerRegistry, t0, Some(401), "token-fetch-failed"),
            }
        }

        match req.send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if code == 429 {
                    return fail(node, Capability::DockerRegistry, t0, Some(code), "rate-limited-429");
                }
                if !resp.status().is_success() {
                    return fail(node, Capability::DockerRegistry, t0, Some(code), format!("manifest-http-{code}"));
                }
                match resp.json::<serde_json::Value>().await {
                    Ok(v) if v.get("schemaVersion").is_some() || v.get("manifests").is_some() => {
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
                    _ => fail(node, Capability::DockerRegistry, t0, Some(code), "invalid-manifest-json"),
                }
            }
            Err(e) => fail(node, Capability::DockerRegistry, t0, None, short_err(&e)),
        }
    }

    async fn fetch_bearer_token(&self, www_auth: &str, scope: &str) -> Option<String> {
        let realm = extract_quoted_param(www_auth, "realm")?;
        let service = extract_quoted_param(www_auth, "service");
        let mut url = format!("{realm}?scope={scope}");
        if let Some(svc) = service {
            url.push_str(&format!("&service={svc}"));
        }
        let resp = self.client.get(&url).header("User-Agent", DOCKER_UA).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let json: serde_json::Value = resp.json().await.ok()?;
        json.get("token")
            .or_else(|| json.get("access_token"))
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
    }
}

fn extract_quoted_param<'a>(header: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=\"");
    let start = header.find(&needle)? + needle.len();
    let rest = &header[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn calc_bps(bytes: usize, elapsed: Duration) -> u64 {
    let secs = elapsed.as_secs_f64().max(0.001);
    ((bytes as f64) / secs) as u64
}

fn fail(
    node: &MirrorNode,
    cap: Capability,
    t0: Instant,
    status_code: Option<u16>,
    reason: impl Into<String>,
) -> ProbeOutcome {
    ProbeOutcome {
        node_id: node.id.clone(),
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
