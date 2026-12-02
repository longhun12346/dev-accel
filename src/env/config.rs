use crate::core::model::MirrorNode;
use crate::env::runtime::default_app_data_dir;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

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
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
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
    let custom: Vec<MirrorNode> = load_nodes_file(&default_mirrors_path());
    let cached: Vec<MirrorNode> = load_nodes_file(&default_remote_cache_path());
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

fn load_nodes_file(path: &Path) -> Vec<MirrorNode> {
    if !path.exists() {
        return Vec::new();
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// 从远程 URL 拉取最新 `mirrors.json`（直连失败时自动通过 `fallback_prefixes` 自举拉取）
/// 校验通过后写入 `remote-mirrors.json` 缓存并返回最新节点列表。
pub async fn fetch_remote_mirrors(
    remote_url: &str,
    fallback_prefixes: &[String],
) -> Result<Vec<MirrorNode>> {
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(4))
        .timeout(std::time::Duration::from_secs(10))
        .user_agent("dev-accel/0.1")
        .build()?;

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

    for url in urls {
        if let Ok(resp) = client.get(&url).send().await {
            if resp.status().is_success() {
                if let Ok(nodes) = resp.json::<Vec<MirrorNode>>().await {
                    if !nodes.is_empty() {
                        let cache_path = default_remote_cache_path();
                        crate::env::state::atomic_write(
                            &cache_path,
                            &serde_json::to_vec_pretty(&nodes)?,
                        )?;
                        return Ok(nodes);
                    }
                }
            }
        }
    }

    anyhow::bail!("无法拉取远程候选池清单: {remote_url}")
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
