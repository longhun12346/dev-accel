use crate::core::model::Capability;
use crate::core::scheduler::Scheduler;
use crate::env::ca::LocalCaBundle;
use crate::env::manager::EnvManager;
use crate::env::runtime::default_app_data_dir;
use crate::gateway::docker::DockerGateway;
use crate::gateway::github::{decide_with_public_repositories, RouteDecision};
use crate::gateway::pac::generate_pac_script;
use crate::gateway::tls::TlsCertCache;
use crate::gateway::traffic::TrafficLog;
use crate::ui::web::INDEX_HTML;
use bytes::Bytes;
use futures_util::TryStreamExt;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::Body as _;
use hyper::body::Frame;
use hyper::header::{HeaderName, HeaderValue, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rand::Rng;
use reqwest::Client;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

pub type GatewayBody = BoxBody<Bytes, std::io::Error>;

pub fn full_body(bytes: Bytes) -> GatewayBody {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

pub fn stream_from_reqwest(resp: reqwest::Response) -> GatewayBody {
    let stream = resp
        .bytes_stream()
        .map_ok(Frame::data)
        .map_err(std::io::Error::other);
    StreamBody::new(stream).boxed()
}

/// Constant-time comparison for the control token (avoids timing side channels
/// on the 128-bit secret; length is not considered secret).
fn tokens_match(provided: &str, expected: &str) -> bool {
    if provided.len() != expected.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in provided.as_bytes().iter().zip(expected.as_bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn authority_is_loopback(value: &str) -> bool {
    let trimmed = value.trim();
    let host = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        trimmed.split(':').next().unwrap_or("")
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn origin_is_loopback(value: &str) -> bool {
    reqwest::Url::parse(value)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .is_some_and(|host| matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1"))
}

/// The control API is only reachable from the loopback listener. Requiring a
/// loopback `Host` and (when present) a loopback `Origin` blocks DNS-rebinding
/// style pages on the open internet from driving the local control plane.
fn control_request_is_local(headers: &hyper::HeaderMap) -> bool {
    let host_ok = headers
        .get(hyper::header::HOST)
        .and_then(|value| value.to_str().ok())
        .is_some_and(authority_is_loopback);
    let origin_ok = match headers.get(hyper::header::ORIGIN) {
        None => true,
        Some(value) => value.to_str().ok().is_some_and(origin_is_loopback),
    };
    host_ok && origin_ok
}

/// 统一本地网关服务：
/// - `CONNECT <host>:<port>`：白名单 GitHub 域名进入 TLS MITM 加速，非白名单域名直接 TCP 透传
/// - `GET /ui`：内置单文件 Web 管理面板
/// - `GET /api/status`：返回各生态节点状态与评分 JSON
/// - `POST /api/probe`：触发重新测速（校验启动随机 Token 防本地 CSRF）
/// - `GET /pac`：返回仅针对白名单域名的动态 PAC 脚本
/// - `GET /health`：返回本地健康检查状态
/// - `/v2/...`：Docker Registry v2 免 MITM 反向代理网关
/// - `/gh/<original_https_url>`：GitHub/Git 公开资产本地 HTTP 转发入口
pub struct GatewayServer {
    scheduler: Arc<Scheduler>,
    docker: Arc<DockerGateway>,
    env_mgr: Arc<EnvManager>,
    traffic: Arc<TrafficLog>,
    http_client: Client,
    tls_cache: Arc<TlsCertCache>,
    listen_port: u16,
    api_token: String,
    public_git_repositories: std::collections::HashSet<String>,
}

impl GatewayServer {
    pub fn new(scheduler: Arc<Scheduler>, listen_port: u16) -> anyhow::Result<Self> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let docker = Arc::new(DockerGateway::new(Arc::clone(&scheduler))?);
        let env_mgr = Arc::new(EnvManager::new(listen_port));
        let traffic = Arc::new(TrafficLog::new());
        // Stall timeout (60 s of no bytes), not a total deadline: a 1 GiB release
        // asset legitimately takes longer than a couple of minutes to stream.
        let http_client = crate::core::network::forwarding_client(Duration::from_secs(60))?;
        let ca_dir = default_app_data_dir().join("ca");
        let ca = LocalCaBundle::load_or_generate(&ca_dir)?;
        let tls_cache = Arc::new(TlsCertCache::new(ca));

        let token_bytes: [u8; 16] = rand::thread_rng().gen();
        let api_token: String = token_bytes.iter().map(|b| format!("{b:02x}")).collect();

        Ok(Self {
            scheduler,
            docker,
            env_mgr,
            traffic,
            http_client,
            tls_cache,
            listen_port,
            api_token,
            public_git_repositories: crate::env::config::UserConfig::load_or_default(
                &crate::env::config::default_config_path(),
            )
            .public_git_repositories
            .into_iter()
            .map(|r| r.to_ascii_lowercase())
            .collect(),
        })
    }

    pub fn env_manager(&self) -> Arc<EnvManager> {
        Arc::clone(&self.env_mgr)
    }

    pub fn api_token(&self) -> &str {
        &self.api_token
    }

    /// Explicit trusted configuration, never accepted from request headers.
    pub fn with_public_git_repositories(
        mut self,
        repositories: impl IntoIterator<Item = String>,
    ) -> Self {
        self.public_git_repositories = repositories
            .into_iter()
            .map(|r| r.to_ascii_lowercase())
            .collect();
        self
    }

    fn route(
        &self,
        method: &Method,
        host: &str,
        path: &str,
        headers: &hyper::HeaderMap,
    ) -> RouteDecision {
        decide_with_public_repositories(method, host, path, headers, &self.public_git_repositories)
    }

    pub async fn run(self: Arc<Self>) -> anyhow::Result<()> {
        let addr: SocketAddr = ([127, 0, 0, 1], self.listen_port).into();
        let listener = TcpListener::bind(addr).await?;
        self.run_on(listener).await
    }

    pub async fn run_on(self: Arc<Self>, listener: TcpListener) -> anyhow::Result<()> {
        let addr = listener.local_addr()?;
        anyhow::ensure!(
            addr.ip().is_loopback(),
            "gateway requires a loopback listener"
        );
        info!(%addr, "dev-accel local gateway listening");

        loop {
            let (stream, _) = listener.accept().await?;
            let io = TokioIo::new(stream);
            let server = Arc::clone(&self);

            tokio::spawn(async move {
                let svc = service_fn(move |req| {
                    let server = Arc::clone(&server);
                    Box::pin(async move {
                        Ok::<_, std::convert::Infallible>(server.dispatch(req).await)
                    })
                });
                if let Err(err) = http1::Builder::new()
                    .preserve_header_case(true)
                    .title_case_headers(true)
                    .serve_connection(io, svc)
                    .with_upgrades()
                    .await
                {
                    warn!(error = %err, "connection error");
                }
            });
        }
    }

    async fn dispatch(
        self: Arc<Self>,
        req: Request<hyper::body::Incoming>,
    ) -> Response<GatewayBody> {
        if req.method() == Method::CONNECT {
            return self.handle_connect(req);
        }

        let method = req.method().clone();
        let path = req.uri().path();

        if path == "/" || path == "/ui" {
            return Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "text/html; charset=utf-8")
                .body(full_body(Bytes::from_static(INDEX_HTML.as_bytes())))
                .unwrap();
        }

        if path == "/api/status" && method == Method::GET {
            if !control_request_is_local(req.headers()) {
                return json_response(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({"error": "untrusted host or origin"}),
                );
            }
            let provided = req
                .headers()
                .get("x-dev-accel-token")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if !tokens_match(provided, &self.api_token) {
                return json_response(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({"error": "invalid token"}),
                );
            }
            return self.handle_status_api().await;
        }

        if path.starts_with("/api/") && method == Method::POST {
            return self.handle_control_api(req).await;
        }

        if path == "/pac" {
            let pac = generate_pac_script("127.0.0.1", self.listen_port);
            return Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/x-ns-proxy-autoconfig")
                .body(full_body(Bytes::from(pac)))
                .unwrap();
        }

        if path == "/health" {
            return Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/json")
                .body(full_body(Bytes::from_static(br#"{"status":"ok"}"#)))
                .unwrap();
        }

        if path == "/v2" || path.starts_with("/v2/") {
            let uri_str = req.uri().path().to_string();
            let method_str = method.as_str().to_string();
            let resp = self.docker.handle_request(req).await;
            let status = resp.status().as_u16();
            self.traffic
                .push(
                    &method_str,
                    uri_str,
                    "docker-gateway",
                    status < 400,
                    status,
                    "registry-v2",
                )
                .await;
            return resp;
        }

        if path.starts_with("/gh/") {
            return self.handle_github_gateway(req).await;
        }

        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header(CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(full_body(Bytes::from_static(
                b"dev-accel gateway: use /ui, /pac, /health, /v2/... or /gh/https://github.com/...",
            )))
            .unwrap()
    }

    async fn handle_status_api(&self) -> Response<GatewayBody> {
        let caps = self.scheduler.status_snapshot().await;
        let ecosystems = self.scheduler.ecosystem_snapshot().await;
        let env = self.env_mgr.status().await;
        let traffic = self.traffic.recent(60).await;
        let direct_github_ms = self.scheduler.direct_github_ms().await;
        let mut direct_capabilities = Vec::new();
        for cap in [
            Capability::GithubRelease,
            Capability::GithubRaw,
            Capability::GitClone,
        ] {
            if self.scheduler.should_prefer_direct_github(cap).await {
                direct_capabilities.push(cap.as_str());
            }
        }
        let direct_preferred = direct_capabilities.contains(&Capability::GithubRaw.as_str());
        let payload = serde_json::json!({
            "capabilities": caps,
            "ecosystems": ecosystems,
            "env": env,
            "traffic": traffic,
            "direct_github_ms": direct_github_ms,
            "direct_capabilities": direct_capabilities,
            "direct_preferred": direct_preferred
        });
        json_response(StatusCode::OK, payload)
    }

    async fn handle_control_api(
        &self,
        req: Request<hyper::body::Incoming>,
    ) -> Response<GatewayBody> {
        if !control_request_is_local(req.headers()) {
            return json_response(
                StatusCode::FORBIDDEN,
                serde_json::json!({"error": "untrusted host or origin"}),
            );
        }
        let provided = req
            .headers()
            .get("x-dev-accel-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !tokens_match(provided, &self.api_token) {
            return json_response(
                StatusCode::FORBIDDEN,
                serde_json::json!({"error": "invalid token"}),
            );
        }

        let path = req.uri().path().to_string();
        let body_bytes = match read_limited(req.into_body(), 64 * 1024).await {
            Ok(body) => body,
            Err(status) => {
                return json_response(
                    status,
                    serde_json::json!({"error": "invalid or oversized control body"}),
                )
            }
        };
        let body_json: serde_json::Value =
            serde_json::from_slice(&body_bytes).unwrap_or(serde_json::Value::Null);

        let result: anyhow::Result<()> = match path.as_str() {
            "/api/probe" => {
                self.scheduler.probe_all(8).await;
                Ok(())
            }
            "/api/verify" => {
                // 发送一条真实测试请求验证当前加速链路并写入实时日志
                let test_url =
                    "https://raw.githubusercontent.com/octocat/Hello-World/master/README";
                let headers = hyper::HeaderMap::new();
                let resp = self
                    .route_and_forward_github(
                        &Method::GET,
                        "raw.githubusercontent.com",
                        "/octocat/Hello-World/master/README",
                        test_url,
                        &headers,
                        Bytes::new(),
                    )
                    .await;
                if resp.status().is_success() {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!(
                        "验证请求返回 HTTP {}",
                        resp.status().as_u16()
                    ))
                }
            }
            "/api/ca/install" => self.env_mgr.install_ca().await,
            "/api/ca/uninstall" => match self.env_mgr.restore_all().await {
                Ok(()) => self.env_mgr.uninstall_ca().await,
                Err(err) => Err(err),
            },
            "/api/env/recommended" => self.env_mgr.enable_recommended().await,
            "/api/env/restore" => self.env_mgr.restore_all().await,
            "/api/env/github" => {
                let enabled = match body_json.get("enabled").and_then(|v| v.as_bool()) {
                    Some(b) => b,
                    None => {
                        return json_response(
                            StatusCode::BAD_REQUEST,
                            serde_json::json!({"error": "missing boolean field 'enabled'"}),
                        );
                    }
                };
                self.env_mgr.set_github_accel(enabled).await
            }
            "/api/env/git" => {
                let enabled = match body_json.get("enabled").and_then(|v| v.as_bool()) {
                    Some(b) => b,
                    None => {
                        return json_response(
                            StatusCode::BAD_REQUEST,
                            serde_json::json!({"error": "missing boolean field 'enabled'"}),
                        );
                    }
                };
                self.env_mgr.set_git_accel(enabled).await
            }
            "/api/env/autostart" => {
                let enabled = match body_json.get("enabled").and_then(|v| v.as_bool()) {
                    Some(b) => b,
                    None => {
                        return json_response(
                            StatusCode::BAD_REQUEST,
                            serde_json::json!({"error": "missing boolean field 'enabled'"}),
                        );
                    }
                };
                self.env_mgr.set_autostart_enabled(enabled).await
            }
            "/api/env/eco" => {
                let eco_id = match body_json.get("id").and_then(|v| v.as_str()) {
                    Some(s) => s,
                    None => {
                        return json_response(
                            StatusCode::BAD_REQUEST,
                            serde_json::json!({"error": "missing string field 'id'"}),
                        );
                    }
                };
                let enabled = match body_json.get("enabled").and_then(|v| v.as_bool()) {
                    Some(b) => b,
                    None => {
                        return json_response(
                            StatusCode::BAD_REQUEST,
                            serde_json::json!({"error": "missing boolean field 'enabled'"}),
                        );
                    }
                };
                let mirror_url = if enabled {
                    let ecos = self.scheduler.ecosystem_snapshot().await;
                    ecos.into_iter()
                        .find(|e| e.id == eco_id)
                        .and_then(|e| e.best.map(|b| b.mirror_url))
                } else {
                    None
                };
                self.env_mgr
                    .set_ecosystem_accel(eco_id, enabled, mirror_url.as_deref())
                    .await
            }
            _ => {
                return json_response(
                    StatusCode::NOT_FOUND,
                    serde_json::json!({"error": "unknown api"}),
                );
            }
        };

        match result {
            Ok(()) => json_response(StatusCode::OK, serde_json::json!({"ok": true})),
            Err(e) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({"error": e.to_string()}),
            ),
        }
    }

    /// 处理 HTTPS `CONNECT host:port` 代理请求：
    /// - 白名单 GitHub 域名：使用 `Name Constraints` 本地 CA 终止 TLS 并按安全规则分流加速
    /// - 非白名单域名：直接 TCP 隧道透传，绝不做 MITM
    fn handle_connect(
        self: Arc<Self>,
        req: Request<hyper::body::Incoming>,
    ) -> Response<GatewayBody> {
        let authority = match req.uri().authority().cloned() {
            Some(a) => a,
            None => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(full_body(Bytes::from_static(
                        b"missing authority in CONNECT",
                    )))
                    .unwrap();
            }
        };

        let host_only = authority.host().to_owned();
        let mitm_allowed = TlsCertCache::is_mitm_allowed(authority.as_str());

        tokio::spawn(async move {
            match hyper::upgrade::on(req).await {
                Ok(upgraded) => {
                    let upgraded_io = TokioIo::new(upgraded);
                    if mitm_allowed {
                        if let Err(e) = self.serve_mitm_tls(upgraded_io, &host_only).await {
                            debug!(host = %host_only, error = %e, "mitm tls tunnel closed");
                        }
                    } else if let Err(e) = tunnel_passthrough(upgraded_io, authority.as_str()).await
                    {
                        debug!(%authority, error = %e, "tcp passthrough closed");
                    }
                }
                Err(e) => warn!(%authority, error = %e, "CONNECT upgrade failed"),
            }
        });

        Response::builder()
            .status(StatusCode::OK)
            .body(full_body(Bytes::new()))
            .unwrap()
    }

    async fn serve_mitm_tls(
        self: Arc<Self>,
        upgraded: TokioIo<hyper::upgrade::Upgraded>,
        host: &str,
    ) -> anyhow::Result<()> {
        let server_cfg = self.tls_cache.get_or_issue(host).await?;
        let acceptor = TlsAcceptor::from(server_cfg);
        let tls_stream = acceptor.accept(upgraded).await?;
        let tls_io = TokioIo::new(tls_stream);
        let host_owned = host.to_string();

        let svc = service_fn(move |inner_req: Request<hyper::body::Incoming>| {
            let server = Arc::clone(&self);
            let host = host_owned.clone();
            async move {
                Ok::<_, std::convert::Infallible>(
                    server.handle_mitm_inner_request(&host, inner_req).await,
                )
            }
        });

        http1::Builder::new().serve_connection(tls_io, svc).await?;
        Ok(())
    }

    async fn handle_mitm_inner_request(
        &self,
        host: &str,
        req: Request<hyper::body::Incoming>,
    ) -> Response<GatewayBody> {
        let method = req.method().clone();
        let headers = req.headers().clone();
        let path_and_query = req
            .uri()
            .path_and_query()
            .map(|v| v.as_str())
            .unwrap_or("/")
            .to_string();
        let target_url = format!("https://{host}{path_and_query}");

        self.forward_incoming(
            &method,
            host,
            &path_and_query,
            &target_url,
            &headers,
            req.into_body(),
        )
        .await
    }

    async fn forward_incoming(
        &self,
        method: &Method,
        host: &str,
        path: &str,
        url: &str,
        headers: &hyper::HeaderMap,
        body: hyper::body::Incoming,
    ) -> Response<GatewayBody> {
        const REPLAY_LIMIT: usize = 16 * 1024 * 1024;
        let direct_reason = match self.route(method, host, path, headers) {
            RouteDecision::Direct(reason) => Some(reason),
            _ if body
                .size_hint()
                .upper()
                .is_none_or(|size| size > REPLAY_LIMIT as u64) =>
            {
                Some("streaming-direct")
            }
            _ => None,
        };
        if let Some(reason) = direct_reason {
            let body = if body.is_end_stream() {
                reqwest::Body::from(Bytes::new())
            } else {
                reqwest::Body::wrap_stream(body.into_data_stream())
            };
            let resp = self.forward_raw(method, url, headers, body).await;
            self.traffic
                .push(
                    method.as_str(),
                    url,
                    "DIRECT",
                    false,
                    resp.status().as_u16(),
                    reason,
                )
                .await;
            return resp;
        }
        match read_limited(body, REPLAY_LIMIT).await {
            Ok(bytes) => {
                self.route_and_forward_github(method, host, path, url, headers, bytes)
                    .await
            }
            Err(status) => {
                json_response(status, serde_json::json!({"error":"invalid request body"}))
            }
        }
    }

    async fn route_and_forward_github(
        &self,
        method: &Method,
        host: &str,
        path_and_query: &str,
        target_url: &str,
        headers: &hyper::HeaderMap,
        body_bytes: Bytes,
    ) -> Response<GatewayBody> {
        match self.route(method, host, path_and_query, headers) {
            RouteDecision::Direct(reason) => {
                info!(target = %crate::gateway::traffic::redact_target(target_url), reason, "github request forced direct");
                let resp = self
                    .forward_raw(method, target_url, headers, body_bytes)
                    .await;
                self.traffic
                    .push(
                        method.as_str(),
                        target_url,
                        "DIRECT",
                        false,
                        resp.status().as_u16(),
                        reason,
                    )
                    .await;
                resp
            }
            RouteDecision::Accelerate(cap) => {
                // 直连优先策略：当本机直连 GitHub 达标时自动放行直连，避免不必要的中转
                let mut direct_failure = None;
                if self.scheduler.should_prefer_direct_github(cap).await {
                    match self
                        .try_forward(method, target_url, headers, body_bytes.clone())
                        .await
                    {
                        Ok(resp) => {
                            self.traffic
                                .push(
                                    method.as_str(),
                                    target_url,
                                    "DIRECT",
                                    false,
                                    resp.status().as_u16(),
                                    "direct-fast-enough",
                                )
                                .await;
                            return resp;
                        }
                        Err((_, reason)) => {
                            self.scheduler.mark_direct_unavailable(cap).await;
                            direct_failure = Some(reason);
                        }
                    }
                }

                let candidates = self.scheduler.select_candidates(cap, 3).await;
                for ranked in candidates {
                    let mirror_url = ranked.node.build_github_url(target_url);
                    match self
                        .try_forward(method, &mirror_url, headers, body_bytes.clone())
                        .await
                    {
                        Ok(resp)
                            if matches!(
                                resp.status(),
                                StatusCode::NOT_FOUND | StatusCode::GONE
                            ) =>
                        {
                            // 资产确实不存在：这是权威结果，直接透传，
                            // 不要把健康节点当成故障惩罚（否则会白白消耗容量）。
                            self.traffic
                                .push(
                                    method.as_str(),
                                    target_url,
                                    &ranked.node.id,
                                    true,
                                    resp.status().as_u16(),
                                    "mirror-authoritative-not-found",
                                )
                                .await;
                            return resp;
                        }
                        Ok(resp) if resp.status().is_client_error() => {
                            self.scheduler
                                .report_failure(
                                    &ranked.node.id,
                                    cap,
                                    Some(resp.status().as_u16()),
                                    format!("mirror-http-{}", resp.status().as_u16()),
                                )
                                .await;
                        }
                        Ok(resp) => {
                            self.traffic
                                .push(
                                    method.as_str(),
                                    target_url,
                                    &ranked.node.id,
                                    true,
                                    resp.status().as_u16(),
                                    cap.as_str(),
                                )
                                .await;
                            return resp;
                        }
                        Err((status, reason)) => {
                            warn!(node = %ranked.node.id, cap = cap.as_str(), reason = %reason, "github mirror failed, failing over");
                            self.scheduler
                                .report_failure(&ranked.node.id, cap, status, reason)
                                .await;
                        }
                    }
                }
                if let Some(reason) = direct_failure {
                    self.traffic
                        .push(
                            method.as_str(),
                            target_url,
                            "DIRECT",
                            false,
                            502,
                            "direct-and-mirrors-failed",
                        )
                        .await;
                    return Self::direct_error(reason);
                }
                warn!(target = %crate::gateway::traffic::redact_target(target_url), "all mirrors failed, falling back to direct");
                let resp = self
                    .forward_raw(method, target_url, headers, body_bytes)
                    .await;
                self.traffic
                    .push(
                        method.as_str(),
                        target_url,
                        "DIRECT",
                        false,
                        resp.status().as_u16(),
                        "mirror-fallback",
                    )
                    .await;
                resp
            }
        }
    }

    /// 处理 `/gh/https://github.com/...` 请求：
    /// - 严格执行路由安全判定（带凭证或 push 强制直连）
    /// - 命中加速能力时按调度内核优选节点转发并支持自动容灾
    async fn handle_github_gateway(
        &self,
        req: Request<hyper::body::Incoming>,
    ) -> Response<GatewayBody> {
        let method = req.method().clone();
        let headers = req.headers().clone();
        let pq = req.uri().path_and_query().map(|v| v.as_str()).unwrap_or("");
        let target_url = match pq.strip_prefix("/gh/") {
            Some(u) if u.starts_with("https://") => u.to_string(),
            _ => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(full_body(Bytes::from_static(
                        b"expected /gh/https://<github-host>/<path>",
                    )))
                    .unwrap();
            }
        };

        let (host, path_and_query) = match parse_host_and_path(&target_url) {
            Some(v) => v,
            None => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(full_body(Bytes::from_static(b"invalid target url")))
                    .unwrap();
            }
        };

        self.forward_incoming(
            &method,
            &host,
            &path_and_query,
            &target_url,
            &headers,
            req.into_body(),
        )
        .await
    }

    /// 首包前容灾、首包后真正流式透传（支持大文件下载与 Range 断点续传，恒定低内存）
    async fn try_forward(
        &self,
        method: &Method,
        url: &str,
        req_headers: &hyper::HeaderMap,
        body: impl Into<reqwest::Body>,
    ) -> Result<Response<GatewayBody>, (Option<u16>, String)> {
        let req_method =
            reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut builder = self.http_client.request(req_method, url);

        let clean_headers = crate::gateway::headers::end_to_end(req_headers);
        for (k, v) in &clean_headers {
            builder = builder.header(k, v);
        }
        builder = builder.body(body);

        let resp = builder
            .send()
            .await
            .map_err(|e| (None, format!("send-err: {}", e.without_url())))?;

        let status = resp.status();
        if status.as_u16() == 429 || status.is_server_error() {
            return Err((Some(status.as_u16()), format!("http-{}", status.as_u16())));
        }

        let mut out = Response::builder().status(status.as_u16());
        for (k, v) in resp.headers() {
            let name = k.as_str();
            if matches!(
                name,
                "content-type"
                    | "content-length"
                    | "content-range"
                    | "accept-ranges"
                    | "content-disposition"
                    | "content-encoding"
                    | "cache-control"
                    | "etag"
                    | "last-modified"
            ) {
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(name.as_bytes()),
                    HeaderValue::from_bytes(v.as_bytes()),
                ) {
                    out = out.header(hn, hv);
                }
            }
        }

        Ok(out.body(stream_from_reqwest(resp)).unwrap())
    }

    async fn forward_raw(
        &self,
        method: &Method,
        url: &str,
        req_headers: &hyper::HeaderMap,
        body: impl Into<reqwest::Body>,
    ) -> Response<GatewayBody> {
        match self.try_forward(method, url, req_headers, body).await {
            Ok(resp) => resp,
            Err((_, reason)) => Self::direct_error(reason),
        }
    }

    fn direct_error(reason: String) -> Response<GatewayBody> {
        Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header(CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(full_body(Bytes::from(format!(
                "direct forward failed: {reason}"
            ))))
            .unwrap()
    }
}

fn json_response(status: StatusCode, val: serde_json::Value) -> Response<GatewayBody> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json; charset=utf-8")
        .body(full_body(Bytes::from(val.to_string())))
        .unwrap()
}

fn parse_host_and_path(url: &str) -> Option<(String, String)> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || parsed.port().is_some()
        || url.contains('\\')
    {
        return None;
    }
    let uri = url.parse::<hyper::Uri>().ok()?;
    let host = crate::gateway::github::github_host(uri.authority()?.as_str())?;
    let path = uri.path_and_query()?.as_str();
    if !path.starts_with('/') || path == "/" || uri.path() != parsed.path() {
        return None;
    }
    Some((host, path.to_owned()))
}

async fn read_limited(body: hyper::body::Incoming, limit: usize) -> Result<Bytes, StatusCode> {
    Limited::new(body, limit)
        .collect()
        .await
        .map(|data| data.to_bytes())
        .map_err(|e| {
            if e.is::<http_body_util::LengthLimitError>() {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            }
        })
}

async fn tunnel_passthrough(
    mut client_io: TokioIo<hyper::upgrade::Upgraded>,
    authority: &str,
) -> anyhow::Result<()> {
    let mut upstream = TcpStream::connect(authority).await?;
    let _ = copy_bidirectional(&mut client_io, &mut upstream).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn mirror_4xx_retries_and_strips_connection_extensions() {
        use crate::core::{
            model::{MirrorNode, ProbeOutcome},
            probe::Prober,
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let fixture = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let _ = http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(|request: Request<hyper::body::Incoming>| async move {
                                assert!(!request.headers().contains_key("x-hop-secret"));
                                let status = if request.uri().path().starts_with("/bad/") {
                                    // 403 属于"节点本身有问题"，应触发容灾；404 是权威结果，见下一条测试
                                    StatusCode::FORBIDDEN
                                } else {
                                    StatusCode::OK
                                };
                                Ok::<_, std::convert::Infallible>(
                                    Response::builder()
                                        .status(status)
                                        .body(full_body(Bytes::new()))
                                        .unwrap(),
                                )
                            }),
                        )
                        .await;
                });
            }
        });
        let cap = Capability::GithubRaw;
        let scheduler = Arc::new(Scheduler::new(
            vec![
                MirrorNode::new("bad", format!("{base}/bad"), "a", [cap]),
                MirrorNode::new("good", format!("{base}/good"), "b", [cap]),
            ],
            Prober::new(Duration::from_secs(1)).unwrap(),
        ));
        for (id, ms) in [("bad", 50), ("good", 100)] {
            scheduler
                .apply_probe_outcome(&ProbeOutcome {
                    node_id: id.into(),
                    capability: cap,
                    ok: true,
                    latency_ms: ms,
                    throughput_bps: None,
                    status_code: Some(200),
                    reason: None,
                })
                .await;
        }
        let gateway = GatewayServer::new(scheduler.clone(), 0).unwrap();
        let mut headers = hyper::HeaderMap::new();
        headers.insert("connection", "x-hop-secret".parse().unwrap());
        headers.insert("x-hop-secret", "secret".parse().unwrap());
        let response = gateway
            .route_and_forward_github(
                &Method::GET,
                "raw.githubusercontent.com",
                "/a",
                "https://raw.githubusercontent.com/a",
                &headers,
                Bytes::new(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(scheduler.select_candidates(cap, 2).await[0].node.id, "good");
        fixture.abort();
    }

    #[tokio::test]
    async fn mirror_404_is_authoritative_and_does_not_penalize_node() {
        use crate::core::{
            model::{MirrorNode, ProbeOutcome},
            probe::Prober,
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let fixture = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let _ = http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(|_request: Request<hyper::body::Incoming>| async {
                                Ok::<_, std::convert::Infallible>(
                                    Response::builder()
                                        .status(StatusCode::NOT_FOUND)
                                        .body(full_body(Bytes::new()))
                                        .unwrap(),
                                )
                            }),
                        )
                        .await;
                });
            }
        });
        let cap = Capability::GithubRaw;
        let scheduler = Arc::new(Scheduler::new(
            vec![MirrorNode::new("only", format!("{base}/only"), "a", [cap])],
            Prober::new(Duration::from_secs(1)).unwrap(),
        ));
        scheduler
            .apply_probe_outcome(&ProbeOutcome {
                node_id: "only".into(),
                capability: cap,
                ok: true,
                latency_ms: 40,
                throughput_bps: None,
                status_code: Some(200),
                reason: None,
            })
            .await;
        let gateway = GatewayServer::new(scheduler.clone(), 0).unwrap();
        let response = gateway
            .route_and_forward_github(
                &Method::GET,
                "raw.githubusercontent.com",
                "/missing",
                "https://raw.githubusercontent.com/missing",
                &hyper::HeaderMap::new(),
                Bytes::new(),
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "404 is authoritative and must be passed through instead of failing over"
        );
        assert_eq!(
            scheduler.select_candidates(cap, 1).await[0].node.id,
            "only",
            "a 404 response must not put a healthy mirror into cooldown"
        );
        fixture.abort();
    }

    #[tokio::test]
    async fn preferred_direct_failure_retries_only_public_requests_on_mirror() {
        use crate::core::{
            model::{MirrorNode, ProbeOutcome},
            probe::Prober,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let direct_hits = Arc::new(AtomicUsize::new(0));
        let mirror_hits = Arc::new(AtomicUsize::new(0));
        let hits = (direct_hits.clone(), mirror_hits.clone());
        let mock = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (direct, mirror) = hits.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                        let status = if req.uri().path().starts_with("/mirror/") {
                            mirror.fetch_add(1, Ordering::SeqCst);
                            StatusCode::OK
                        } else {
                            direct.fetch_add(1, Ordering::SeqCst);
                            StatusCode::SERVICE_UNAVAILABLE
                        };
                        async move {
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(status)
                                    .body(full_body(Bytes::new()))
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        let cap = Capability::GithubRaw;
        let probe = ProbeOutcome {
            node_id: "mock".into(),
            capability: cap,
            ok: true,
            latency_ms: 10,
            throughput_bps: None,
            status_code: Some(200),
            reason: None,
        };
        let node = MirrorNode::new("mock", format!("{origin}/mirror/"), "mock", [cap]);
        let scheduler = Arc::new(Scheduler::new(
            vec![node],
            Prober::new(Duration::from_secs(1)).unwrap(),
        ));
        scheduler.record_direct_probes([probe.clone()]).await;
        scheduler.apply_probe_outcome(&probe).await;
        let mut gateway = GatewayServer::new(scheduler.clone(), 0).unwrap();
        gateway.http_client = Client::builder().no_proxy().build().unwrap();
        let target = format!("{origin}/file");
        let mut headers = hyper::HeaderMap::new();
        for _ in 0..2 {
            let response = gateway
                .route_and_forward_github(
                    &Method::GET,
                    "raw.githubusercontent.com",
                    "/file",
                    &target,
                    &headers,
                    Bytes::new(),
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK);
        }
        assert_eq!(direct_hits.load(Ordering::SeqCst), 1);
        assert_eq!(mirror_hits.load(Ordering::SeqCst), 2);
        headers.insert(
            hyper::header::AUTHORIZATION,
            HeaderValue::from_static("test"),
        );
        let response = gateway
            .route_and_forward_github(
                &Method::GET,
                "raw.githubusercontent.com",
                "/file",
                &target,
                &headers,
                Bytes::new(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(direct_hits.load(Ordering::SeqCst), 2);
        assert_eq!(mirror_hits.load(Ordering::SeqCst), 2);
        mock.abort();
    }

    #[tokio::test]
    async fn large_git_body_streams_to_origin_in_full() {
        let origin = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = format!("http://{}/upload", origin.local_addr().unwrap());
        let fixture = tokio::spawn(async move {
            let (io, _) = origin.accept().await.unwrap();
            http1::Builder::new()
                .keep_alive(false)
                .serve_connection(
                    TokioIo::new(io),
                    service_fn(|request: Request<hyper::body::Incoming>| async move {
                        let mut bytes = 0usize;
                        let mut body = request.into_body();
                        while let Some(frame) = body.frame().await {
                            if let Ok(chunk) = frame.unwrap().into_data() {
                                bytes += chunk.len();
                            }
                        }
                        Ok::<_, std::convert::Infallible>(Response::new(full_body(Bytes::from(
                            bytes.to_string(),
                        ))))
                    }),
                )
                .await
                .unwrap();
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let scheduler = Scheduler::new(
            vec![],
            crate::core::probe::Prober::new(Duration::from_secs(1)).unwrap(),
        );
        let mut server = GatewayServer::new(Arc::new(scheduler), 0)
            .unwrap()
            .with_public_git_repositories(["o/r".into()]);
        let client = Client::builder().no_proxy().build().unwrap();
        server.http_client = client.clone();
        let proxy = tokio::spawn(async move {
            let (io, _) = listener.accept().await.unwrap();
            let server = &server;
            let url = &url;
            http1::Builder::new()
                .keep_alive(false)
                .serve_connection(
                    TokioIo::new(io),
                    service_fn(move |request: Request<hyper::body::Incoming>| async move {
                        let (parts, body) = request.into_parts();
                        Ok::<_, std::convert::Infallible>(
                            server
                                .forward_incoming(
                                    &parts.method,
                                    "github.com",
                                    "/o/r/git-upload-pack",
                                    url,
                                    &parts.headers,
                                    body,
                                )
                                .await,
                        )
                    }),
                )
                .await
                .unwrap();
            assert_eq!(server.traffic.recent(1).await[0].note, "streaming-direct");
        });
        let size = 16 * 1024 * 1024 + 1;
        let received = client
            .post(format!("http://{address}/upload"))
            .body(vec![0; size])
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(received, size.to_string());
        fixture.await.unwrap();
        proxy.await.unwrap();
    }

    #[test]
    fn test_parse_host_and_path_normal() {
        assert_eq!(
            parse_host_and_path("https://github.com/a/b/releases/download/v1/x.zip"),
            Some((
                "github.com".to_string(),
                "/a/b/releases/download/v1/x.zip".to_string()
            ))
        );
        // 带查询参数必须完整保留
        assert_eq!(
            parse_host_and_path("https://github.com/o/r.git/info/refs?service=git-upload-pack"),
            Some((
                "github.com".to_string(),
                "/o/r.git/info/refs?service=git-upload-pack".to_string()
            ))
        );
    }

    #[test]
    fn test_parse_host_and_path_rejects_invalid() {
        // 非 https 必须拒绝
        assert_eq!(parse_host_and_path("http://github.com/a/b"), None);
        // 缺少路径分隔符必须拒绝
        assert_eq!(parse_host_and_path("https://github.com"), None);
        // 完全非法输入
        assert_eq!(parse_host_and_path("not-a-url"), None);
        assert_eq!(parse_host_and_path(""), None);
    }

    #[test]
    fn test_stream_and_full_body_constructors() {
        // 构造器必须能正常生成响应体（含空体）
        let b1 = full_body(Bytes::from_static(b"hello"));
        let b2 = full_body(Bytes::new());
        // 只要不 panic 即通过；额外确认类型可被 Response 使用
        let resp = Response::builder().status(200).body(b1).unwrap();
        assert_eq!(resp.status(), 200);
        drop(resp);
        drop(b2);
    }
}
