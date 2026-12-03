use crate::core::model::MirrorNode;
use crate::env::runtime::default_app_data_dir;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::warn;

/// 远程候选池上限，防止一个超大/恶意清单撑爆内存与探测队列
const MAX_REMOTE_MIRRORS: usize = 64;
/// 远程清单响应体上限
const MAX_REMOTE_MIRRORS_BYTES: usize = 256 * 1024;

#[cfg(windows)]
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const RUN_VALUE_NAME: &str = "dev-accel";

/// 用户持久化偏好（保存于 `%LOCALAPPDATA%\dev-accel\config.json`）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserConfig {
    #[serde(default)]
    pub github_accel: bool,
    #[serde(default)]
    pub git_accel: bool,
    #[serde(default)]
    pub enabled_ecosystems: HashSet<String>,
    /// Explicit opt-in to third-party Git refs/content; default Git is direct.
    #[serde(default)]
    pub public_git_repositories: HashSet<String>,
    /// 可选的远程候选池 JSON 地址（支持自举通过可用 GitHub 加速源拉取）
    #[serde(default)]
    pub remote_mirrors_url: Option<String>,
}

pub fn default_config_path() -> PathBuf {
    default_app_data_dir().join("config.json")
}

pub fn default_mirrors_path() -> PathBuf {
    default_app_data_dir().join("mirrors.json")
}

pub fn default_remote_cache_path() -> PathBuf {
    default_app_data_dir().join("remote-mirrors.json")
}

impl UserConfig {
    pub fn load_or_default(path: &Path) -> Self {
        if !path.exists() {
            return Self::default();
        }
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) => {
                warn!(path = %path.display(), error = %err, "cannot read config.json, using defaults");
                return Self::default();
            }
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(config) => config,
            Err(err) => {
                // 损坏的配置绝不能静默覆盖：先挪到旁路文件，避免下一次 save 把用户
                // 的 public_git_repositories 等偏好彻底抹掉。
                let stamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let backup = path.with_extension(format!("json.corrupt-{stamp}"));
                let moved = std::fs::rename(path, &backup);
                warn!(
                    path = %path.display(),
                    backup = %backup.display(),
                    moved = moved.is_ok(),
                    error = %err,
                    "config.json is corrupt; kept a backup and restored defaults"
                );
                Self::default()
            }
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::env::state::atomic_write(path, &serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}

/// 按优先级合并三层候选池：用户自定义 `mirrors.json` > 远程缓存 `remote-mirrors.json` > 内置兜底
pub fn load_merged_nodes(builtins: Vec<MirrorNode>) -> Vec<MirrorNode> {
    // 用户自己维护的 mirrors.json 属于"本地显式配置"，允许内网/HTTP 自建镜像；
    // 远程缓存与远程拉取则必须严格校验（HTTPS + 公网地址）。
    let custom: Vec<MirrorNode> = load_nodes_file(&default_mirrors_path(), false);
    let cached: Vec<MirrorNode> = load_nodes_file(&default_remote_cache_path(), true);
    merge_node_layers(custom, cached, builtins)
}

/// 纯函数三层合并去重（同名节点高优先级覆盖低优先级）
pub fn merge_node_layers(
    custom: Vec<MirrorNode>,
    cached: Vec<MirrorNode>,
    builtins: Vec<MirrorNode>,
) -> Vec<MirrorNode> {
    let mut seen = HashSet::new();
    let mut merged = Vec::with_capacity(custom.len() + cached.len() + builtins.len());
    for node in custom.into_iter().chain(cached).chain(builtins) {
        if seen.insert(node.id.clone()) {
            merged.push(node);
        }
    }
    merged
}

fn load_nodes_file(path: &Path, require_public: bool) -> Vec<MirrorNode> {
    if !path.exists() {
        return Vec::new();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<MirrorNode>>(&s).ok())
        .map(|nodes| sanitize_nodes(nodes, require_public))
        .unwrap_or_default()
}

fn sanitize_nodes(nodes: Vec<MirrorNode>, require_public: bool) -> Vec<MirrorNode> {
    nodes
        .into_iter()
        .filter(|node| match validate_mirror_node(node, require_public) {
            Ok(()) => true,
            Err(err) => {
                warn!(node = %node.id, url = %node.base_url, error = %err, "dropping invalid mirror node");
                false
            }
        })
        .collect()
}

/// 候选节点的结构性校验：id / 能力声明 / URL 格式。
/// `require_public = true` 用于远程清单，强制 HTTPS + 公网地址；
/// 用户本地显式配置（`mirrors.json`）允许 HTTP 与内网自建镜像。
fn validate_mirror_node(node: &MirrorNode, require_public: bool) -> Result<()> {
    ensure!(
        !node.id.is_empty() && node.id.len() <= 64,
        "mirror id must be 1..=64 chars"
    );
    ensure!(
        node.id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
        "mirror id contains invalid characters"
    );
    ensure!(node.group.len() <= 64, "mirror group is too long");
    ensure!(
        !node.capabilities.is_empty(),
        "mirror declares no capability"
    );
    let url = reqwest::Url::parse(&node.base_url)
        .with_context(|| format!("invalid mirror base_url: {}", node.base_url))?;
    ensure!(
        url.query().is_none(),
        "mirror base_url must not carry a query"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "mirror base_url must not carry credentials or a fragment"
    );
    if require_public {
        // HTTPS + 公网地址（拒绝内网/loopback/link-local）
        crate::core::network::validate(&url, None)?;
    } else {
        ensure!(
            matches!(url.scheme(), "http" | "https"),
            "mirror base_url must be http(s)"
        );
    }
    Ok(())
}

/// 远程候选池整体校验：数量上限、id/URL 唯一、逐项合法。
fn validate_remote_mirror_list(nodes: &[MirrorNode]) -> Result<()> {
    ensure!(!nodes.is_empty(), "remote mirror list is empty");
    ensure!(
        nodes.len() <= MAX_REMOTE_MIRRORS,
        "remote mirror list exceeds {MAX_REMOTE_MIRRORS} entries"
    );
    let mut ids = HashSet::new();
    let mut urls = HashSet::new();
    for node in nodes {
        validate_mirror_node(node, true)?;
        ensure!(
            ids.insert(node.id.to_ascii_lowercase()),
            "duplicate mirror id: {}",
            node.id
        );
        ensure!(
            urls.insert(node.base_url.trim_end_matches('/').to_string()),
            "duplicate mirror base_url: {}",
            node.base_url
        );
    }
    Ok(())
}

/// 从远程 URL 拉取最新 `mirrors.json`（直连失败时自动通过 `fallback_prefixes` 自举拉取）
/// 校验通过后写入 `remote-mirrors.json` 缓存并返回最新节点列表。
pub async fn fetch_remote_mirrors(
    remote_url: &str,
    fallback_prefixes: &[String],
) -> Result<Vec<MirrorNode>> {
    // 远程清单是"不可信输入"：限制大小、校验每个节点的 URL 与字段，
    // 并使用带 DNS / 重定向校验的客户端，避免被清单指向内网地址。
    let client = crate::core::network::forwarding_client(Duration::from_secs(10))?;

    let mut urls = vec![remote_url.to_string()];
    let public_github_source = reqwest::Url::parse(remote_url).ok().is_some_and(|url| {
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && matches!(
                url.host_str(),
                Some("github.com" | "raw.githubusercontent.com")
            )
    });
    if public_github_source {
        for prefix in fallback_prefixes {
            let p = prefix.trim_end_matches('/');
            urls.push(format!("{p}/{remote_url}"));
        }
    }

    let mut last_error = None;
    for url in urls {
        let resp = match client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => resp,
            Ok(resp) => {
                last_error = Some(format!("{url}: HTTP {}", resp.status()));
                continue;
            }
            Err(err) => {
                last_error = Some(format!("{url}: {err}"));
                continue;
            }
        };
        let body = match crate::core::network::bounded_bytes(resp, MAX_REMOTE_MIRRORS_BYTES).await {
            Ok(body) => body,
            Err(err) => {
                last_error = Some(format!("{url}: {err}"));
                continue;
            }
        };
        let nodes: Vec<MirrorNode> = match serde_json::from_slice(&body) {
            Ok(nodes) => nodes,
            Err(err) => {
                last_error = Some(format!("{url}: invalid JSON ({err})"));
                continue;
            }
        };
        if let Err(err) = validate_remote_mirror_list(&nodes) {
            last_error = Some(format!("{url}: invalid mirror list ({err:#})"));
            continue;
        }
        let cache_path = default_remote_cache_path();
        crate::env::state::atomic_write(&cache_path, &serde_json::to_vec_pretty(&nodes)?)?;
        return Ok(nodes);
    }

    anyhow::bail!(
        "无法拉取远程候选池清单，请检查地址和网络连接（{}）",
        last_error.unwrap_or_else(|| "no attempt".into())
    )
}

/// 检测是否已开启 Windows 开机自启（使用 `winreg` 原生 API）
#[cfg(windows)]
pub fn is_autostart_enabled() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(key) = hkcu.open_subkey(RUN_SUBKEY) else {
        return false;
    };
    key.get_value::<String, _>(RUN_VALUE_NAME).is_ok()
}

#[cfg(not(windows))]
pub fn is_autostart_enabled() -> bool {
    crate::env::platform::is_autostart_enabled()
}

/// 设置或取消 Windows 开机静默自启（`"<exe>" serve --silent`）
#[cfg(windows)]
pub fn set_autostart(enabled: bool) -> Result<()> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu.open_subkey_with_flags(RUN_SUBKEY, KEY_WRITE)?;
    if enabled {
        let exe = std::env::current_exe()?;
        let cmd_val = format!("\"{}\" serve --silent", exe.display());
        key.set_value(RUN_VALUE_NAME, &cmd_val)?;
    } else {
        let _ = key.delete_value(RUN_VALUE_NAME);
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_autostart(enabled: bool) -> Result<()> {
    crate::env::platform::set_autostart(enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_list_rejects_local_and_plain_http_nodes() {
        let cap = crate::core::model::Capability::GithubRaw;
        let local = MirrorNode::new("local", "http://127.0.0.1:8080", "g", [cap]);
        assert!(validate_remote_mirror_list(&[local]).is_err());

        let plain = MirrorNode::new("plain", "http://mirror.example.com/", "g", [cap]);
        assert!(validate_remote_mirror_list(&[plain]).is_err());

        let good = MirrorNode::new("good", "https://mirror.example.com/", "g", [cap]);
        assert!(validate_remote_mirror_list(&[good]).is_ok());
    }

    #[test]
    fn local_mirror_config_may_be_private_but_remote_may_not() {
        let cap = crate::core::model::Capability::GithubRaw;
        let local = MirrorNode::new("local", "http://127.0.0.1:8080", "g", [cap]);
        // 用户本地显式配置：允许自建/内网镜像
        assert!(validate_mirror_node(&local, false).is_ok());
        // 远程清单：拒绝
        assert!(validate_mirror_node(&local, true).is_err());
    }

    #[test]
    fn corrupt_config_is_moved_aside_instead_of_overwritten() {
        let path =
            std::env::temp_dir().join(format!("dev_accel_bad_cfg_{}.json", std::process::id()));
        std::fs::write(&path, "{ not json").unwrap();
        let cfg = UserConfig::load_or_default(&path);
        assert!(!cfg.github_accel);
        assert!(!path.exists(), "corrupt config must be renamed away");
        let backups: Vec<_> = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name().to_string_lossy().starts_with(&format!(
                    "dev_accel_bad_cfg_{}.json.corrupt-",
                    std::process::id()
                ))
            })
            .collect();
        assert_eq!(backups.len(), 1, "exactly one backup should be written");
        let _ = std::fs::remove_file(backups[0].path());
    }

    #[test]
    fn test_user_config_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("dev_accel_cfg_{}.json", std::process::id()));
        let mut cfg = UserConfig {
            github_accel: true,
            git_accel: true,
            enabled_ecosystems: HashSet::new(),
            public_git_repositories: HashSet::new(),
            remote_mirrors_url: Some("https://example.com/mirrors.json".into()),
        };
        cfg.enabled_ecosystems.insert("npm".into());
        cfg.save_to(&tmp).unwrap();

        let loaded = UserConfig::load_or_default(&tmp);
        assert!(loaded.github_accel);
        assert!(loaded.git_accel);
        assert!(loaded.enabled_ecosystems.contains("npm"));

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn test_merge_node_layers_priority_and_dedup() {
        use crate::core::model::Capability;
        let custom = vec![MirrorNode::new(
            "n1",
            "https://custom-n1/",
            "custom",
            [Capability::GithubRelease],
        )];
        let cached = vec![
            MirrorNode::new(
                "n1",
                "https://cached-n1/",
                "cached",
                [Capability::GithubRelease],
            ),
            MirrorNode::new("n2", "https://cached-n2/", "cached", [Capability::GitClone]),
        ];
        let builtins = vec![
            MirrorNode::new(
                "n2",
                "https://builtin-n2/",
                "builtin",
                [Capability::GitClone],
            ),
            MirrorNode::new(
                "n3",
                "https://builtin-n3/",
                "builtin",
                [Capability::DockerRegistry],
            ),
        ];

        let merged = merge_node_layers(custom, cached, builtins);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].id, "n1");
        assert_eq!(merged[0].base_url, "https://custom-n1/");
        assert_eq!(merged[1].id, "n2");
        assert_eq!(merged[1].base_url, "https://cached-n2/");
        assert_eq!(merged[2].id, "n3");
        assert_eq!(merged[2].base_url, "https://builtin-n3/");
    }
}
