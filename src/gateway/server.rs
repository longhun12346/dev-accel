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
#[cfg(test)]
use reqwest::Client;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

pub type GatewayBody = BoxBody<Bytes, std::io::Error>;
#[derive(Clone)]
struct ForwardedVia(String);

pub fn full_body(bytes: Bytes) -> GatewayBody {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

pub fn stream_from_reqwest(resp: reqwest::Response) -> GatewayBody {
    let stream = resp
        .bytes_stream()
        .map_ok(Frame::data)
        .map_err(|error| std::io::Error::other(error.without_url()));
    StreamBody::new(stream).boxed()
}

/// Constant-time comparison for the control token (avoids timing side channels
/// on the 128-bit secret; length is not considered secret).
fn tokens_match(provided: &str, expected: &str) -> bool {
    use subtle::ConstantTimeEq;
    bool::from(provided.as_bytes().ct_eq(expected.as_bytes()))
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
    http_client: crate::core::network::ForwardingClient,
    tls_cache: Arc<TlsCertCache>,
    listen_port: u16,
    api_token: String,
    public_git_repositories: std::collections::HashSet<String>,
}

/// 生成控制面 token：16 字节随机数的十六进制串（32 字符）。
///
/// 抽成独立函数是为了能在单测里直接验证长度与随机性，而不必构造整个
/// `GatewayServer`（构造要占端口、建目录）。
fn generate_api_token() -> String {
    let token_bytes: [u8; 16] = rand::random();
    token_bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl GatewayServer {
    pub fn new(scheduler: Arc<Scheduler>, listen_port: u16) -> anyhow::Result<Self> {
        let _ = crate::gateway::tls::crypto_provider().install_default();
        let docker = Arc::new(DockerGateway::new(Arc::clone(&scheduler))?);
        let env_mgr = Arc::new(EnvManager::new(listen_port));
        let traffic = Arc::new(TrafficLog::new());
        // Stall timeout (60 s of no bytes), not a total deadline: a 1 GiB release
        // asset legitimately takes longer than a couple of minutes to stream.
        let http_client = crate::core::network::forwarding_client_with_router(
            Duration::from_secs(60),
            scheduler.ip_router(),
        )?;
        let ca_dir = default_app_data_dir().join("ca");
        let ca = LocalCaBundle::load_or_generate(&ca_dir)?;
        let tls_cache = Arc::new(TlsCertCache::new(ca));

        let api_token = generate_api_token();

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

    pub fn instance_id(&self) -> String {
        let hash = ring::digest::digest(&ring::digest::SHA256, self.api_token.as_bytes());
        hash.as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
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
                .body(full_body(Bytes::from(
                    serde_json::json!({
                        "status": "ok", "instance_id": self.instance_id()
                    })
                    .to_string(),
                )))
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
        let github_ip = self.scheduler.ip_status().await;
        let payload = serde_json::json!({
            "capabilities": caps,
            "ecosystems": ecosystems,
            "env": env,
            "traffic": traffic,
            "direct_github_ms": direct_github_ms,
            "direct_capabilities": direct_capabilities,
            "direct_preferred": direct_preferred,
            "github_ip": github_ip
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
                return self.handle_verify_api().await;
            }
            "/api/github-ip/refresh" => {
                // 面板「重测选路」：重测当前已 pin 的域名；一个都没有时按白名单
                // 全量测一轮——「已启用却没有任何选路结果」正是最需要它的场景。
                let Some(router) = self.scheduler.ip_router() else {
                    return json_response(
                        StatusCode::OK,
                        serde_json::json!({"refreshed": [], "reason": "routing-disabled"}),
                    );
                };
                let status = self.scheduler.ip_status().await;
                let Some(hosts) = Self::refresh_targets(
                    status
                        .as_ref()
                        .map(|s| s.pins.as_slice())
                        .unwrap_or_default(),
                    status.as_ref().is_some_and(|s| s.engaged),
                ) else {
                    // 直连正常、选路没触发：不因为点一下按钮就打开它。
                    return json_response(
                        StatusCode::OK,
                        serde_json::json!({"refreshed": [], "reason": "routing-idle"}),
                    );
                };
                // 并发测：串行 5 个域名会顶到 20 秒，浏览器那边早就超时了。
                let refreshed: Vec<_> =
                    futures_util::future::join_all(hosts.into_iter().map(|host| {
                        let router = Arc::clone(&router);
                        async move {
                            router.refresh(&host).await.map(|pin| {
                                serde_json::json!({
                                    "host": host,
                                    "ip": pin.ip.to_string(),
                                    "first_byte_ms": pin.first_byte_ms,
                                })
                            })
                        }
                    }))
                    .await
                    .into_iter()
                    .flatten()
                    .collect();
                return json_response(StatusCode::OK, serde_json::json!({"refreshed": refreshed}));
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

    async fn handle_verify_api(&self) -> Response<GatewayBody> {
        let target = "https://raw.githubusercontent.com/octocat/Hello-World/master/README";
        let response = self
            .route_and_forward_github(
                &Method::GET,
                "raw.githubusercontent.com",
                "/octocat/Hello-World/master/README",
                target,
                &hyper::HeaderMap::new(),
                Bytes::new(),
            )
            .await;
        let status = response.status();
        let via = response
            .extensions()
            .get::<ForwardedVia>()
            .map(|route| route.0.clone())
            .unwrap_or_else(|| "DIRECT".into());
        let body = tokio::time::timeout(
            Duration::from_secs(10),
            Limited::new(response.into_body(), 64 * 1024).collect(),
        )
        .await;
        let valid = status.is_success()
            && body.is_ok_and(|body| {
                body.is_ok_and(|body| {
                    String::from_utf8_lossy(&body.to_bytes()).trim() == "Hello World!"
                })
            });
        if !valid {
            let ip = self.routed_ip(target).await;
            self.traffic
                .push_with_ip(
                    "GET",
                    target,
                    &via,
                    false,
                    502,
                    "verification-body-invalid",
                    ip,
                )
                .await;
            return json_response(
                StatusCode::BAD_GATEWAY,
                serde_json::json!({"error":"验证未收到完整、匹配的上游内容"}),
            );
        }
        json_response(
            StatusCode::OK,
            serde_json::json!({
                "ok":true, "verification":{"via":via,"status":status.as_u16()}
            }),
        )
    }

    /// 「重测选路」要测哪些域名：已有 pin 就重测这些；一个都没有时，
    /// 已启用说明上次全没选出来，按白名单全量再来一轮；未启用则返回 `None`。
    fn refresh_targets(
        pins: &[crate::core::github_ip::PinView],
        engaged: bool,
    ) -> Option<Vec<String>> {
        if !pins.is_empty() {
            return Some(pins.iter().map(|pin| pin.host.clone()).collect());
        }
        engaged.then(|| {
            crate::gateway::github::GITHUB_WHITELIST_HOSTS
                .iter()
                .map(|host| host.to_string())
                .collect()
        })
    }

    fn routed(mut response: Response<GatewayBody>, via: &str) -> Response<GatewayBody> {
        response.extensions_mut().insert(ForwardedVia(via.into()));
        response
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
                DirectBody::Empty
            } else {
                DirectBody::Stream(reqwest::Body::wrap_stream(body.into_data_stream()))
            };
            let resp = self.forward_raw(method, url, headers, body).await;
            let ip = self.routed_ip(url).await;
            self.traffic
                .push_with_ip(
                    method.as_str(),
                    url,
                    "DIRECT",
                    false,
                    resp.status().as_u16(),
                    reason,
                    ip,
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
                    .forward_raw(
                        method,
                        target_url,
                        headers,
                        DirectBody::Buffered(body_bytes),
                    )
                    .await;
                let ip = self.routed_ip(target_url).await;
                self.traffic
                    .push_with_ip(
                        method.as_str(),
                        target_url,
                        "DIRECT",
                        false,
                        resp.status().as_u16(),
                        reason,
                        ip,
                    )
                    .await;
                resp
            }
            RouteDecision::Accelerate(cap) => {
                // 直连优先策略：当本机直连 GitHub 达标时自动放行直连，避免不必要的中转
                let mut direct_failure: Option<(String, RetryOutcome)> = None;
                if self.scheduler.should_prefer_direct_github(cap).await {
                    match self
                        .try_forward(method, target_url, headers, body_bytes.clone())
                        .await
                    {
                        Ok(resp) => {
                            let ip = self.routed_ip(target_url).await;
                            self.traffic
                                .push_with_ip(
                                    method.as_str(),
                                    target_url,
                                    "DIRECT",
                                    false,
                                    resp.status().as_u16(),
                                    "direct-fast-enough",
                                    ip,
                                )
                                .await;
                            return Self::routed(resp, "DIRECT");
                        }
                        Err((_, reason)) => {
                            // 解析/连接/TLS 类失败通常是"这个 IP 不行"：先换 IP 重试，
                            // 真的还不行才把这个能力判成"直连不可用"。顺序不能反——
                            // 先判不可用再重试成功，会让该能力白走 20 分钟镜像。
                            // 重试也失败时报错要写第二次的原因，别再展示旧 IP 的报错。
                            if crate::core::github_ip::is_routing_failure(&reason) {
                                let verdict = self.attempt_reroute(target_url, &reason).await;
                                tokio::time::sleep(DIRECT_RETRY_BACKOFF).await;
                                match self
                                    .try_forward(method, target_url, headers, body_bytes.clone())
                                    .await
                                {
                                    Ok(resp) => {
                                        let ip = self.routed_ip(target_url).await;
                                        self.traffic
                                            .push_with_ip(
                                                method.as_str(),
                                                target_url,
                                                "DIRECT",
                                                false,
                                                resp.status().as_u16(),
                                                "direct-rerouted",
                                                ip,
                                            )
                                            .await;
                                        return Self::routed(resp, "DIRECT");
                                    }
                                    Err((_, retry_reason)) => {
                                        self.scheduler.mark_direct_unavailable(cap).await;
                                        direct_failure =
                                            Some((retry_reason, Self::retry_outcome(verdict)));
                                    }
                                }
                            } else {
                                // 源站明确回了 429 / 5xx（`http-*`）：直连链路本身是通的，
                                // 只是这一次源站不肯给。只让本次请求回退镜像，不把该能力
                                // 判成「直连不可用」——否则源站偶发一次 502/429，之后
                                // 二十分钟的请求都会白绕镜像。其余原因（连接被拒、TLS
                                // 失败、请求体被拦等）直连确实走不通，仍照旧冷却。
                                if !is_origin_status_failure(&reason) {
                                    self.scheduler.mark_direct_unavailable(cap).await;
                                }
                                direct_failure = Some((reason, RetryOutcome::NotRetried));
                            }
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
                            // A community cache miss is not an authoritative
                            // origin result. Try the next source without
                            // cooling a node which may serve other assets.
                            continue;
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
                            return Self::routed(resp, &ranked.node.id);
                        }
                        Err((status, reason)) => {
                            warn!(node = %ranked.node.id, cap = cap.as_str(), reason = %reason, "github mirror failed, failing over");
                            self.scheduler
                                .report_failure(&ranked.node.id, cap, status, reason)
                                .await;
                        }
                    }
                }
                if let Some((reason, outcome)) = direct_failure {
                    let ip = self.routed_ip(target_url).await;
                    self.traffic
                        .push_with_ip(
                            method.as_str(),
                            target_url,
                            "DIRECT",
                            false,
                            502,
                            "direct-and-mirrors-failed",
                            ip,
                        )
                        .await;
                    return Self::direct_error(reason, outcome);
                }
                warn!(target = %crate::gateway::traffic::redact_target(target_url), "all mirrors failed, falling back to direct");
                let resp = self
                    .forward_raw(
                        method,
                        target_url,
                        headers,
                        DirectBody::Buffered(body_bytes),
                    )
                    .await;
                let ip = self.routed_ip(target_url).await;
                self.traffic
                    .push_with_ip(
                        method.as_str(),
                        target_url,
                        "DIRECT",
                        false,
                        resp.status().as_u16(),
                        "mirror-fallback",
                        ip,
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
        self.send_forward(method, url, req_headers, body, true)
            .await
    }

    async fn send_forward(
        &self,
        method: &Method,
        url: &str,
        req_headers: &hyper::HeaderMap,
        body: impl Into<reqwest::Body>,
        download: bool,
    ) -> Result<Response<GatewayBody>, (Option<u16>, String)> {
        let req_method =
            reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut builder = self
            .http_client
            .request(req_method, url, download)
            .map_err(|_| (None, "blocked upstream request".into()))?;

        let clean_headers = crate::gateway::headers::end_to_end(req_headers);
        for (k, v) in &clean_headers {
            builder = builder.header(k, v);
        }
        builder = builder.body(body);

        let resp = builder.send().await.map_err(|e| {
            let (kind, detail) = crate::core::probe::describe_transport_error(&e);
            // 任何一条转发路径（网页、API、下载、镜像）都从这里出去，
            // 白名单域名的连接类失败必须让选路立刻丢掉这个 IP；
            // 只挂在加速分支上时，网页直连遇到坏 pin 会一直坏到 TTL 到期。
            self.note_transport_failure(url, kind);
            (None, format!("{kind}: {detail}"))
        })?;

        let status = resp.status();
        if download && (status.as_u16() == 429 || status.is_server_error()) {
            return Err((Some(status.as_u16()), format!("http-{}", status.as_u16())));
        }

        let mut out = Response::builder().status(status.as_u16());
        let response_headers = crate::gateway::headers::end_to_end_response(resp.headers());
        for (k, v) in &response_headers {
            let name = k.as_str();
            if !download
                || matches!(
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
                )
            {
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

    /// 白名单域名的解析/连接/TLS 失败：让选路立刻换 IP。
    ///
    /// 镜像域名不会命中白名单，所以这里天然只影响 GitHub 原站。
    fn note_transport_failure(&self, url: &str, kind: &str) {
        if !matches!(kind, "dns-fail" | "tcp-timeout" | "tcp-reset" | "tls-fail") {
            return;
        }
        let Some(router) = self.scheduler.ip_router() else {
            return;
        };
        let Ok(parsed) = reqwest::Url::parse(url) else {
            return;
        };
        if parsed.port_or_known_default() != Some(443) {
            return;
        }
        let Some(host) = parsed.host_str() else {
            return;
        };
        if crate::gateway::github::GITHUB_WHITELIST_HOSTS.contains(&host) {
            // 这里在同步的错误映射里，用 spawn 把异步失效甩出去，
            // 不让写锁竞争拖慢错误返回。
            let host = host.to_string();
            tokio::spawn(async move { router.invalidate(&host).await });
        }
    }

    async fn forward_raw(
        &self,
        method: &Method,
        url: &str,
        req_headers: &hyper::HeaderMap,
        body: DirectBody,
    ) -> Response<GatewayBody> {
        let (mut request_body, replay) = body.into_parts();
        // 幂等且请求体可重放的请求，遇到运输层失败换一次 IP 再试。
        // 把单次 RST 直接变成 502 甩给浏览器是这类报错最难看的地方：
        // 同机另一个 IP 往往立刻就能通。
        let max_attempts = if Self::idempotent(method) && replay.is_some() {
            2
        } else {
            1
        };
        let mut attempts = 0;
        let mut outcome = RetryOutcome::NotRetried;
        loop {
            attempts += 1;
            match self
                .send_forward(method, url, req_headers, request_body, false)
                .await
            {
                Ok(resp) => return Self::routed(resp, "DIRECT"),
                Err((_, reason)) => {
                    if attempts >= max_attempts || !Self::retryable_transport(&reason) {
                        return Self::direct_error(reason, outcome);
                    }
                    let Some(bytes) = &replay else {
                        return Self::direct_error(reason, outcome);
                    };
                    // 换点尽力而为：等它选完再重试，避免又落在同一个坏地址上。
                    outcome = match self.attempt_reroute(url, &reason).await {
                        Some(Reroute::Switched) => RetryOutcome::Switched,
                        _ => RetryOutcome::NoSwitch,
                    };
                    tokio::time::sleep(DIRECT_RETRY_BACKOFF).await;
                    request_body = reqwest::Body::from(bytes.clone());
                }
            }
        }
    }

    fn idempotent(method: &Method) -> bool {
        matches!(*method, Method::GET | Method::HEAD)
    }

    /// `reason` 形如 `tcp-reset: ...`，只看短码判断是否值得再打一次。
    /// 比 `is_routing_failure` 更保守：`connect-err` 不在此列（端口整体不可达）。
    fn retryable_transport(reason: &str) -> bool {
        matches!(
            reason.split(':').next().unwrap_or_default().trim(),
            "dns-fail" | "tcp-timeout" | "tcp-reset" | "tls-fail"
        )
    }

    /// 该直连请求落在哪个选路 IP 上。
    ///
    /// 数据源是路由表的 pin：选路开启且命中白名单时才非空。关闭/未触发/
    /// 非白名单域名都返回 `None`，前端据此不加后缀，避免凭猜测显示 IP。
    async fn routed_ip(&self, url: &str) -> Option<String> {
        let host = reqwest::Url::parse(url)
            .ok()?
            .host_str()?
            .to_ascii_lowercase();
        let status = self.scheduler.ip_status().await?;
        status
            .pins
            .into_iter()
            .find(|pin| pin.host == host)
            .map(|pin| pin.ip)
    }

    /// 尽力把选路换到另一个 IP，返回「换没换成」。
    ///
    /// 只丢 pin 不重测是不够的：重试会立刻发出去，要么撞上同一个坏地址，
    /// 要么让 `RouteDns` 在 5s 连接超时里现场采集候选。这里等它选完再让调用方重试。
    /// 返回 `None` 只表示「换不了」（没有选路器 / off 模式 / 非白名单 / 已不是 443），
    /// 不代表不能重试——偶发 RST 往往重连一次就好。
    async fn attempt_reroute(&self, url: &str, reason: &str) -> Option<Reroute> {
        let router = self.scheduler.ip_router()?;
        if router.mode() == crate::env::config::GithubIpRouting::Off
            || !crate::core::github_ip::is_routing_failure(reason)
        {
            return None;
        }
        let parsed = reqwest::Url::parse(url).ok()?;
        if parsed.port_or_known_default() != Some(443) {
            return None;
        }
        let host = parsed.host_str()?.to_string();
        if !crate::gateway::github::GITHUB_WHITELIST_HOSTS.contains(&host.as_str()) {
            return None;
        }
        let before = self.routed_ip(url).await;
        router.invalidate(&host).await;
        // 把刚失败的 IP 排除在优选之外：否则重测很可能又挑回它，
        // 用户的 "换 IP 重试" 就退化成原地重打同一个地址。
        let avoid = before
            .as_deref()
            .and_then(|ip| ip.parse::<std::net::IpAddr>().ok());
        let measured =
            tokio::time::timeout(REMEASURE_BUDGET, router.ensure_fresh_avoiding(&host, avoid))
                .await
                .ok()
                .flatten();
        let after = measured.map(|pin| pin.ip.to_string());
        Some(Self::reroute_verdict(before.as_deref(), after.as_deref()))
    }

    /// 换点是否真的换了：原来源系统 DNS（无 pin）而现在有固定 IP，同样算换成功——
    /// 用户看到的地址确实变了。
    fn reroute_verdict(before: Option<&str>, after: Option<&str>) -> Reroute {
        match after {
            Some(after) if before != Some(after) => Reroute::Switched,
            _ => Reroute::SameIp,
        }
    }

    /// 换点结果折成报错文案用的三态：换不了与换了但没换成，都要说清楚。
    fn retry_outcome(verdict: Option<Reroute>) -> RetryOutcome {
        match verdict {
            Some(Reroute::Switched) => RetryOutcome::Switched,
            Some(Reroute::SameIp) | None => RetryOutcome::NoSwitch,
        }
    }

    fn direct_error(reason: String, outcome: RetryOutcome) -> Response<GatewayBody> {
        let retried = match outcome {
            RetryOutcome::Switched => "（已换 IP 重试）",
            RetryOutcome::NoSwitch => "（已重试，未能换到其他 IP）",
            RetryOutcome::NotRetried => "",
        };
        // `http-<状态码>` 不是网络层失败，别把用户引去查系统代理 / VPN。
        let (detail, hint) = match reason.strip_prefix("http-") {
            Some(code) => (
                format!("GitHub 源站返回 HTTP {code}"),
                "这是 GitHub 源站给出的错误状态，不是本机网络或镜像节点的问题。\n\
                 本次已回退镜像仍失败；稍后重试即可，直连不会被冷却。",
            ),
            None => (
                reason,
                "这是本机直连 GitHub 时的网络层失败（连接被重置或超时），不是镜像节点的问题。\n\
                 可在面板「节点测速」重测后重试；若反复出现，请检查本机的系统代理或 VPN。",
            ),
        };
        Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header(CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(full_body(Bytes::from(format!(
                "direct forward failed{retried}: {detail}\n\n{hint}"
            ))))
            .unwrap()
    }
}

/// 直连转发的请求体。区分「可重放」与「只能流一次」：
/// 只有可重放的体才允许在运输层失败后重试，否则第二次请求会发出空 body。
enum DirectBody {
    Empty,
    Buffered(Bytes),
    Stream(reqwest::Body),
}

impl DirectBody {
    fn into_parts(self) -> (reqwest::Body, Option<Bytes>) {
        match self {
            Self::Empty => (reqwest::Body::from(Bytes::new()), Some(Bytes::new())),
            Self::Buffered(bytes) => {
                let replay = bytes.clone();
                (reqwest::Body::from(bytes), Some(replay))
            }
            Self::Stream(body) => (body, None),
        }
    }
}

/// 直连第一次被重置后，换 IP 重试前的短暂等待，
/// 给路由表的失效写入与 DNS 重新解析留出时间，同时不让用户等太久。
const DIRECT_RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_millis(120);

/// 重试前等选路重新测完的预算。等不到就按「没换到新 IP」如实报错，
/// 而不是假装换过再撞一次 5s 连接超时。
/// 换点重测的外层预算：必须覆盖「粗筛（4s）+ 吞吐实测（6s）」两段，
/// 否则预算先到，等于把第二轮的结论一起丢掉，换点又退回按首包挑的老毛病。
const REMEASURE_BUDGET: std::time::Duration = std::time::Duration::from_secs(12);

/// 一次直连请求实际尝试过的重试情况，直接决定报错文案。
///
/// 不区分的话，「已换 IP 重试」会在根本没换到地址时照常出现，反而误导排查。
/// 直连失败的原因是不是「源站明确回了错误状态」（429 / 5xx）。
///
/// 这类失败说明直连链路本身是通的，只是源站这一次不肯给：只让本次请求回退镜像，
/// 不应把直连判成不可用去冷却（见 `route_and_forward_github` 的直连优先分支）。
fn is_origin_status_failure(reason: &str) -> bool {
    reason
        .strip_prefix("http-")
        .is_some_and(|code| code.parse::<u16>().is_ok())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetryOutcome {
    /// 没有重试：非幂等请求，或这类错误不值得再试
    NotRetried,
    /// 重试过，但没能换到另一个 IP
    NoSwitch,
    /// 重试过，且确实换了 IP
    Switched,
}

/// 换点的结果，只关心「有没有真的换到别的地址」
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reroute {
    /// 换到了与上次不同的地址（含「原来走系统 DNS，现在有了固定 IP」）
    Switched,
    /// 重测后仍是最优的那个地址
    SameIp,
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
#[path = "server_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "server_regression_tests.rs"]
mod regression_tests;

#[cfg(test)]
#[path = "server_tls_tests.rs"]
mod tls_integration_tests;
