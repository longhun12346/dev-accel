use crate::core::model::Capability;
use crate::core::scheduler::Scheduler;
use crate::gateway::server::{full_body, stream_from_reqwest, GatewayBody};
use bytes::Bytes;
use hyper::header::{
    HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, LOCATION, USER_AGENT,
};
use hyper::{Method, Request, Response, StatusCode};
use reqwest::Client;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tracing::{debug, warn};

const DEFAULT_DOCKER_UA: &str = "docker/27.3.1 go/go1.22.7 git-commit/41ca978 kernel/5.15.153.1-microsoft-standard-WSL2 os/linux arch/amd64";

struct CachedToken {
    token: String,
    expires_at: Instant,
}

/// 本地免 MITM Docker Registry v2 反向代理网关
/// - 对本机 Docker Daemon 统一暴露免认证 `/v2/`
/// - 后台按上游节点独立代持并缓存 Bearer Token，实现无缝故障切换
/// - 强制携带标准 Docker User-Agent，并在 Blob 302 重定向时显式剥离 Authorization 头
pub struct DockerGateway {
    scheduler: Arc<Scheduler>,
    no_redirect_client: Client,
    /// (node_id, scope) -> CachedToken
    refresh_locks: [tokio::sync::Mutex<()>; 32],
    tokens: RwLock<HashMap<(String, String), CachedToken>>,
}

impl DockerGateway {
    pub fn new(scheduler: Arc<Scheduler>) -> anyhow::Result<Self> {
        // Stall timeout, not a total deadline: a slow mirror must still be able
        // to stream a multi-hundred-MiB layer to completion.
        let no_redirect_client =
            crate::core::network::client(Duration::from_secs(60), None, false)?;

        Ok(Self {
            scheduler,
            no_redirect_client,
            refresh_locks: std::array::from_fn(|_| tokio::sync::Mutex::new(())),
            tokens: RwLock::new(HashMap::new()),
        })
    }

    pub async fn handle_request(
        &self,
        req: Request<hyper::body::Incoming>,
    ) -> Response<GatewayBody> {
        let method = req.method().clone();
        let path_and_query = req
            .uri()
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or("/");

        // 1. `/v2/` 健康与版本检查：直接返回 200 OK，由网关后台统一代持各上游 Token
        if path_and_query == "/v2/" || path_and_query == "/v2" {
            return Response::builder()
                .status(StatusCode::OK)
                .header("Docker-Distribution-Api-Version", "registry/2.0")
                .header(CONTENT_TYPE, "application/json; charset=utf-8")
                .body(full_body(Bytes::from_static(b"{}")))
                .unwrap();
        }

        if method != Method::GET && method != Method::HEAD {
            return text_response(
                StatusCode::METHOD_NOT_ALLOWED,
                "dev-accel docker gateway is read-only",
            );
        }

        let accept = req
            .headers()
            .get(ACCEPT)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let ua = req
            .headers()
            .get(USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .filter(|s| s.to_ascii_lowercase().contains("docker"))
            .unwrap_or(DEFAULT_DOCKER_UA)
            .to_string();

        let scope = extract_pull_scope(path_and_query);
        let candidates = self
            .scheduler
            .select_candidates(Capability::DockerRegistry, 4)
            .await;
        if candidates.is_empty() {
            return text_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "no healthy docker mirror available",
            );
        }

        for ranked in candidates {
            let node = &ranked.node;
            match self
                .forward_to_upstream(
                    node.id.as_str(),
                    &node.base_url,
                    &method,
                    path_and_query,
                    &ua,
                    accept.as_deref(),
                    scope.as_deref(),
                )
                .await
            {
                Ok(resp) => return resp,
                Err((status, reason)) => {
                    warn!(node = %node.id, reason = %reason, "docker upstream failed, failing over");
                    self.scheduler
                        .report_failure(&node.id, Capability::DockerRegistry, status, reason)
                        .await;
                }
            }
        }

        text_response(
            StatusCode::BAD_GATEWAY,
            "all docker registry upstreams failed",
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn forward_to_upstream(
        &self,
        node_id: &str,
        base_url: &str,
        method: &Method,
        path_and_query: &str,
        ua: &str,
        accept: Option<&str>,
        scope: Option<&str>,
    ) -> Result<Response<GatewayBody>, (Option<u16>, String)> {
        let base = base_url.trim_end_matches('/');
        let url = format!("{base}{path_and_query}");
        let origin =
            reqwest::Url::parse(base_url).map_err(|_| (None, "invalid registry URL".into()))?;
        let target =
            reqwest::Url::parse(&url).map_err(|_| (None, "invalid registry URL".into()))?;
        crate::core::network::validate(&target, Some(&origin))
            .map_err(|_| (None, "blocked registry URL".into()))?;

        let cached_token = if let Some(sc) = scope {
            self.get_cached_token(node_id, sc).await
        } else {
            None
        };

        let mut resp = self
            .send_once(method, &url, ua, accept, cached_token.as_deref())
            .await
            .map_err(|e| (None, format!("upstream-connect: {}", e.without_url())))?;

        // 若上游返回 401，自动按 WWW-Authenticate 换取 Token 并重试一次
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            if let Some(sc) = scope {
                if let Some(new_token) = self
                    .fetch_and_cache_token(
                        node_id,
                        resp.headers(),
                        sc,
                        ua,
                        cached_token.as_deref(),
                        base_url,
                    )
                    .await
                {
                    resp = self
                        .send_once(method, &url, ua, accept, Some(&new_token))
                        .await
                        .map_err(|e| (None, format!("upstream-retry: {}", e.without_url())))?;
                }
            }
        }

        // 处理 Blob 302/307 重定向：显式剥离 Authorization 后跟随下载，避免对象存储返回 403
        if resp.status().is_redirection() {
            if let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            {
                let location = target
                    .join(loc)
                    .map_err(|_| (None, "invalid registry redirect".into()))?;
                crate::core::network::validate(&location, Some(&origin))
                    .map_err(|_| (None, "blocked registry redirect".into()))?;
                debug!(node = %node_id, "following docker redirect without Authorization");
                let client =
                    crate::core::network::client(Duration::from_secs(60), Some(&origin), true)
                        .map_err(|_| (None, "registry redirect client error".into()))?;
                let redir_req = client
                    .request(to_reqwest_method(method), location)
                    .header(USER_AGENT, ua);
                resp = redir_req
                    .send()
                    .await
                    .map_err(|e| (None, format!("redirect-fetch: {}", e.without_url())))?;
            }
        }

        let status = resp.status();
        if status.as_u16() == 429
            || status.is_server_error()
            || status == reqwest::StatusCode::FORBIDDEN
        {
            return Err((
                Some(status.as_u16()),
                format!("upstream-http-{}", status.as_u16()),
            ));
        }

        let mut builder = Response::builder().status(status.as_u16());
        for (k, v) in resp.headers() {
            let name = k.as_str();
            if matches!(
                name,
                "content-type"
                    | "docker-content-digest"
                    | "docker-distribution-api-version"
                    | "etag"
                    | "content-length"
                    | "location"
            ) {
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(name.as_bytes()),
                    HeaderValue::from_bytes(v.as_bytes()),
                ) {
                    builder = builder.header(hn, hv);
                }
            }
        }

        Ok(builder.body(stream_from_reqwest(resp)).unwrap())
    }

    async fn send_once(
        &self,
        method: &Method,
        url: &str,
        ua: &str,
        accept: Option<&str>,
        token: Option<&str>,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut req = self
            .no_redirect_client
            .request(to_reqwest_method(method), url)
            .header(USER_AGENT, ua);
        if let Some(a) = accept {
            req = req.header(ACCEPT, a);
        }
        if let Some(t) = token {
            req = req.header(AUTHORIZATION, format!("Bearer {t}"));
        }
        req.send().await
    }

    async fn get_cached_token(&self, node_id: &str, scope: &str) -> Option<String> {
        let map = self.tokens.read().await;
        let entry = map.get(&(node_id.to_string(), scope.to_string()))?;
        if Instant::now() < entry.expires_at {
            Some(entry.token.clone())
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_and_cache_token(
        &self,
        node_id: &str,
        headers: &reqwest::header::HeaderMap,
        scope: &str,
        ua: &str,
        rejected: Option<&str>,
        origin: &str,
    ) -> Option<String> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        (node_id, scope).hash(&mut hash);
        let _refresh = self.refresh_locks[hash.finish() as usize % self.refresh_locks.len()]
            .lock()
            .await;
        if let Some(current) = self.get_cached_token(node_id, scope).await {
            if Some(current.as_str()) != rejected {
                return Some(current);
            }
        }
        let issued = Instant::now();
        let response = crate::core::registry_auth::fetch(headers, scope, ua, origin).await?;
        let ttl_secs = cache_lifetime(response.expires_in);
        let token = response.into_value()?;
        let expires_at = issued + Duration::from_secs(ttl_secs);
        let mut map = self.tokens.write().await;
        let now = Instant::now();
        map.retain(|_, value| value.expires_at > now);
        map.remove(&(node_id.to_owned(), scope.to_owned()));
        if expires_at <= now {
            return Some(token);
        }
        if map.len() >= 256 {
            if let Some(key) = map
                .iter()
                .min_by_key(|(_, value)| value.expires_at)
                .map(|(key, _)| key.clone())
            {
                map.remove(&key);
            }
        }
        map.insert(
            (node_id.to_string(), scope.to_string()),
            CachedToken {
                token: token.clone(),
                expires_at,
            },
        );
        Some(token)
    }
}

/// 从 `/v2/<repo>/manifests/...` 或 `/v2/<repo>/blobs/...` 提取 `repository:<repo>:pull`
pub fn extract_pull_scope(path_and_query: &str) -> Option<String> {
    let path = path_and_query.split('?').next()?;
    let rest = path.strip_prefix("/v2/")?;
    for marker in ["/manifests/", "/blobs/", "/tags/"] {
        if let Some(idx) = rest.find(marker) {
            let repo = &rest[..idx];
            if !repo.is_empty() && repo_is_well_formed(repo) {
                return Some(format!("repository:{repo}:pull"));
            }
        }
    }
    None
}

/// 仓库名只允许 Docker 规定的字符集，避免把任意字符串（换行、空格、控制字符）
/// 拼进 `repository:<name>:pull` 去换取 token。
fn repo_is_well_formed(repo: &str) -> bool {
    if repo.len() > 255 {
        return false;
    }
    let mut segments = 0;
    for segment in repo.split('/') {
        if segment.is_empty() || segment.len() > 128 || segment.starts_with('.') {
            return false;
        }
        if !segment
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        {
            return false;
        }
        segments += 1;
    }
    segments >= 1
}

fn cache_lifetime(ttl: Option<u64>) -> u64 {
    // Registry token responses default to 60s. Leave a proportional renewal margin.
    let ttl = ttl.unwrap_or(60).min(600);
    ttl - (ttl / 10).min(30)
}

fn to_reqwest_method(m: &Method) -> reqwest::Method {
    reqwest::Method::from_bytes(m.as_str().as_bytes()).unwrap_or(reqwest::Method::GET)
}

fn text_response(status: StatusCode, body: &'static str) -> Response<GatewayBody> {
    let _ = LOCATION; // keep import clean
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(full_body(Bytes::from_static(body.as_bytes())))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_malformed_repository_in_pull_scope() {
        assert_eq!(
            extract_pull_scope("/v2/library/nginx/manifests/latest").as_deref(),
            Some("repository:library/nginx:pull")
        );
        assert_eq!(
            extract_pull_scope("/v2/Library/Nginx/manifests/latest"),
            None
        );
        assert_eq!(extract_pull_scope("/v2/bad repo/manifests/latest"), None);
        assert_eq!(extract_pull_scope("/v2/../etc/manifests/latest"), None);
        assert_eq!(extract_pull_scope("/v2//manifests/latest"), None);
    }

    #[test]
    fn test_extract_pull_scope() {
        assert_eq!(
            extract_pull_scope("/v2/library/hello-world/manifests/latest"),
            Some("repository:library/hello-world:pull".to_string())
        );
        assert_eq!(
            extract_pull_scope("/v2/alpine/git/blobs/sha256:abcdef"),
            Some("repository:alpine/git:pull".to_string())
        );
        assert_eq!(extract_pull_scope("/v2/"), None);
    }

    #[test]
    fn test_extract_pull_scope_edge_cases() {
        // 带查询参数时必须只取路径部分
        assert_eq!(
            extract_pull_scope("/v2/lib/img/manifests/v1?ns=docker.io"),
            Some("repository:lib/img:pull".to_string())
        );
        // tags 端点
        assert_eq!(
            extract_pull_scope("/v2/lib/img/tags/list"),
            Some("repository:lib/img:pull".to_string())
        );
        // 非 v2 前缀、空仓库名、无匹配端点都必须返回 None
        assert_eq!(extract_pull_scope("/v1/lib/img/manifests/latest"), None);
        assert_eq!(extract_pull_scope("/v2//manifests/latest"), None);
        assert_eq!(extract_pull_scope("/v2/lib/img/unknown/x"), None);
        // 深层嵌套仓库名（含多个斜杠）必须完整保留
        assert_eq!(
            extract_pull_scope("/v2/a/b/c/manifests/latest"),
            Some("repository:a/b/c:pull".to_string())
        );
    }

    #[test]
    fn short_lived_tokens_never_outlive_the_issuer_ttl() {
        assert_eq!(cache_lifetime(Some(0)), 0);
        assert_eq!(cache_lifetime(Some(3)), 3);
        assert!(cache_lifetime(None) <= 60);
        assert!(cache_lifetime(Some(3600)) <= 600);
    }
}
