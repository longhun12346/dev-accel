use crate::core::model::Capability;
use crate::core::scheduler::Scheduler;
use crate::env::ca::LocalCaBundle;
use crate::gateway::docker::DockerGateway;
use crate::gateway::github::{decide_github_route, RouteDecision};
use crate::gateway::pac::generate_pac_script;
use crate::gateway::tls::TlsCertCache;
use crate::ui::web::INDEX_HTML;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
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
    http_client: Client,
    tls_cache: Arc<TlsCertCache>,
    listen_port: u16,
    api_token: String,
}

impl GatewayServer {
    pub fn new(scheduler: Arc<Scheduler>, listen_port: u16) -> anyhow::Result<Self> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let docker = Arc::new(DockerGateway::new(Arc::clone(&scheduler))?);
        let http_client = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .build()?;
        let ca = LocalCaBundle::generate()?;
        let tls_cache = Arc::new(TlsCertCache::new(ca));

        let token_bytes: [u8; 16] = rand::thread_rng().gen();
        let api_token: String = token_bytes.iter().map(|b| format!("{b:02x}")).collect();

        Ok(Self {
            scheduler,
            docker,
            http_client,
            tls_cache,
            listen_port,
            api_token,
        })
    }

    pub fn api_token(&self) -> &str {
        &self.api_token
    }

    pub async fn run(self: Arc<Self>) -> anyhow::Result<()> {
        let addr: SocketAddr = ([127, 0, 0, 1], self.listen_port).into();
        let listener = TcpListener::bind(addr).await?;
        info!(%addr, "dev-accel local gateway listening");

        loop {
            let (stream, _) = listener.accept().await?;
            let io = TokioIo::new(stream);
            let server = Arc::clone(&self);

            tokio::spawn(async move {
                let svc = service_fn(move |req| {
                    let server = Arc::clone(&server);
                    async move { Ok::<_, std::convert::Infallible>(server.dispatch(req).await) }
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
    ) -> Response<Full<Bytes>> {
        if req.method() == Method::CONNECT {
            return self.handle_connect(req);
        }

        let method = req.method().clone();
        let path = req.uri().path();

        if path == "/" || path == "/ui" {
            return Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "text/html; charset=utf-8")
                .body(Full::new(Bytes::from_static(INDEX_HTML.as_bytes())))
                .unwrap();
        }

        if path == "/api/status" && method == Method::GET {
            let caps = self.scheduler.status_snapshot().await;
            let payload = serde_json::json!({ "capabilities": caps });
            return Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/json; charset=utf-8")
                .body(Full::new(Bytes::from(payload.to_string())))
                .unwrap();
        }

        if path == "/api/probe" && method == Method::POST {
            let provided = req
                .headers()
                .get("x-dev-accel-token")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if provided != self.api_token {
                return Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .header(CONTENT_TYPE, "application/json")
                    .body(Full::new(Bytes::from_static(br#"{"error":"invalid token"}"#)))
                    .unwrap();
            }
            for cap in [
                Capability::GithubRelease,
                Capability::GithubRaw,
                Capability::GitClone,
                Capability::DockerRegistry,
            ] {
                let _ = self.scheduler.probe_capability(cap, 8).await;
            }
            return Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from_static(br#"{"ok":true}"#)))
                .unwrap();
        }

        if path == "/pac" {
            let pac = generate_pac_script("127.0.0.1", self.listen_port);
            return Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/x-ns-proxy-autoconfig")
                .body(Full::new(Bytes::from(pac)))
                .unwrap();
        }

        if path == "/health" {
            return Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from_static(br#"{"status":"ok"}"#)))
                .unwrap();
        }

        if path == "/v2" || path.starts_with("/v2/") {
            return self.docker.handle_request(req).await;
        }

        if path.starts_with("/gh/") {
            return self.handle_github_gateway(req).await;
        }

        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header(CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Full::new(Bytes::from_static(
                b"dev-accel gateway: use /ui, /pac, /health, /v2/... or /gh/https://github.com/...",
            )))
            .unwrap()
    }

    /// 处理 HTTPS `CONNECT host:port` 代理请求：
    /// - 白名单 GitHub 域名：使用 `Name Constraints` 本地 CA 终止 TLS 并按安全规则分流加速
    /// - 非白名单域名：直接 TCP 隧道透传，绝不做 MITM
    fn handle_connect(self: Arc<Self>, req: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
        let authority = match req.uri().authority().map(|a| a.to_string()) {
            Some(a) => a,
            None => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(Full::new(Bytes::from_static(b"missing authority in CONNECT")))
                    .unwrap();
            }
        };

        let host_only = authority
            .split(':')
            .next()
            .unwrap_or(&authority)
            .to_string();
        let mitm_allowed = TlsCertCache::is_mitm_allowed(&host_only);

        tokio::spawn(async move {
            match hyper::upgrade::on(req).await {
                Ok(upgraded) => {
                    let upgraded_io = TokioIo::new(upgraded);
                    if mitm_allowed {
                        if let Err(e) = self.serve_mitm_tls(upgraded_io, &host_only).await {
                            debug!(host = %host_only, error = %e, "mitm tls tunnel closed");
                        }
                    } else if let Err(e) = tunnel_passthrough(upgraded_io, &authority).await {
                        debug!(%authority, error = %e, "tcp passthrough closed");
                    }
                }
                Err(e) => warn!(%authority, error = %e, "CONNECT upgrade failed"),
            }
        });

        Response::builder()
            .status(StatusCode::OK)
            .body(Full::new(Bytes::new()))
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
                Ok::<_, std::convert::Infallible>(server.handle_mitm_inner_request(&host, inner_req).await)
            }
        });

        http1::Builder::new().serve_connection(tls_io, svc).await?;
        Ok(())
    }

    async fn handle_mitm_inner_request(
        &self,
        host: &str,
        req: Request<hyper::body::Incoming>,
    ) -> Response<Full<Bytes>> {
        let method = req.method().clone();
        let headers = req.headers().clone();
        let path_and_query = req
            .uri()
            .path_and_query()
            .map(|v| v.as_str())
            .unwrap_or("/")
            .to_string();
        let target_url = format!("https://{host}{path_and_query}");

        let body_bytes = match req.into_body().collect().await {
            Ok(c) => c.to_bytes(),
            Err(_) => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(Full::new(Bytes::from_static(b"failed to read body")))
                    .unwrap();
            }
        };

        self.route_and_forward_github(&method, host, &path_and_query, &target_url, &headers, body_bytes)
            .await
    }

    async fn route_and_forward_github(
        &self,
        method: &Method,
        host: &str,
        path_and_query: &str,
        target_url: &str,
        headers: &hyper::HeaderMap,
        body_bytes: Bytes,
    ) -> Response<Full<Bytes>> {
        match decide_github_route(method, host, path_and_query, headers) {
            RouteDecision::Direct(reason) => {
                info!(%target_url, reason, "github request forced direct");
                self.forward_raw(method, target_url, headers, body_bytes).await
            }
            RouteDecision::Accelerate(cap) => {
                let candidates = self.scheduler.select_candidates(cap, 3).await;
                for ranked in candidates {
                    let mirror_url = ranked.node.build_github_url(target_url);
                    match self
                        .try_forward(method, &mirror_url, headers, body_bytes.clone())
                        .await
                    {
                        Ok(resp) => return resp,
                        Err((status, reason)) => {
                            warn!(node = %ranked.node.id, cap = cap.as_str(), reason = %reason, "github mirror failed, failing over");
                            self.scheduler
                                .report_failure(&ranked.node.id, cap, status, reason)
                                .await;
                        }
                    }
                }
                warn!(%target_url, "all mirrors failed, falling back to direct");
                self.forward_raw(method, target_url, headers, body_bytes).await
            }
        }
    }

    /// 处理 `/gh/https://github.com/...` 请求：
    /// - 严格执行路由安全判定（带凭证或 push 强制直连）
    /// - 命中加速能力时按调度内核优选节点转发并支持自动容灾
    async fn handle_github_gateway(
        &self,
        req: Request<hyper::body::Incoming>,
    ) -> Response<Full<Bytes>> {
        let method = req.method().clone();
        let headers = req.headers().clone();
        let pq = req
            .uri()
            .path_and_query()
            .map(|v| v.as_str())
            .unwrap_or("");
        let target_url = match pq.strip_prefix("/gh/") {
            Some(u) if u.starts_with("https://") => u.to_string(),
            _ => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(Full::new(Bytes::from_static(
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
                    .body(Full::new(Bytes::from_static(b"invalid target url")))
                    .unwrap();
            }
        };

        let body_bytes = match req.into_body().collect().await {
            Ok(collected) => collected.to_bytes(),
            Err(_) => {
                return Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(Full::new(Bytes::from_static(b"failed to read request body")))
                    .unwrap();
            }
        };

        self.route_and_forward_github(&method, &host, &path_and_query, &target_url, &headers, body_bytes)
            .await
    }

    async fn try_forward(
        &self,
        method: &Method,
        url: &str,
        req_headers: &hyper::HeaderMap,
        body: Bytes,
    ) -> Result<Response<Full<Bytes>>, (Option<u16>, String)> {
        let req_method =
            reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut builder = self.http_client.request(req_method, url);

        for (k, v) in req_headers {
            let name = k.as_str().to_ascii_lowercase();
            if matches!(name.as_str(), "host" | "connection" | "content-length") {
                continue;
            }
            if let Ok(val) = v.to_str() {
                builder = builder.header(k.as_str(), val);
            }
        }
        if !body.is_empty() {
            builder = builder.body(body);
        }

        let resp = builder
            .send()
            .await
            .map_err(|e| (None, format!("send-err: {e}")))?;

        let status = resp.status();
        if status.as_u16() == 429 || status.is_server_error() {
            return Err((Some(status.as_u16()), format!("http-{}", status.as_u16())));
        }

        let mut out = Response::builder().status(status.as_u16());
        for (k, v) in resp.headers() {
            let name = k.as_str();
            if matches!(
                name,
                "content-type" | "content-length" | "content-range" | "accept-ranges" | "etag"
            ) {
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(name.as_bytes()),
                    HeaderValue::from_bytes(v.as_bytes()),
                ) {
                    out = out.header(hn, hv);
                }
            }
        }

        let resp_bytes = resp
            .bytes()
            .await
            .map_err(|e| (Some(status.as_u16()), format!("body-err: {e}")))?;

        Ok(out.body(Full::new(resp_bytes)).unwrap())
    }

    async fn forward_raw(
        &self,
        method: &Method,
        url: &str,
        req_headers: &hyper::HeaderMap,
        body: Bytes,
    ) -> Response<Full<Bytes>> {
        match self.try_forward(method, url, req_headers, body).await {
            Ok(resp) => resp,
            Err((_, reason)) => Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .header(CONTENT_TYPE, "text/plain; charset=utf-8")
                .body(Full::new(Bytes::from(format!("direct forward failed: {reason}"))))
                .unwrap(),
        }
    }
}

fn parse_host_and_path(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let slash = rest.find('/')?;
    let host = rest[..slash].to_string();
    let path_and_query = rest[slash..].to_string();
    Some((host, path_and_query))
}

async fn tunnel_passthrough(
    mut client_io: TokioIo<hyper::upgrade::Upgraded>,
    authority: &str,
) -> anyhow::Result<()> {
    let mut upstream = TcpStream::connect(authority).await?;
    let _ = copy_bidirectional(&mut client_io, &mut upstream).await?;
    Ok(())
}
