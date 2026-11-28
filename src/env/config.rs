use crate::core::model::MirrorNode;
use crate::env::runtime::{default_app_data_dir, silent_command};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const RUN_REG_PATH: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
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
}

pub fn default_config_path() -> PathBuf {
    default_app_data_dir().join("config.json")
}

pub fn default_mirrors_path() -> PathBuf {
    default_app_data_dir().join("mirrors.json")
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
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

/// 加载内置节点并与用户自定义 `%LOCALAPPDATA%\dev-accel\mirrors.json` 合并去重
pub fn load_merged_nodes(builtins: Vec<MirrorNode>) -> Vec<MirrorNode> {
    let custom_path = default_mirrors_path();
    if !custom_path.exists() {
        return builtins;
    }
    let custom: Vec<MirrorNode> = std::fs::read_to_string(&custom_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let mut seen = HashSet::new();
    let mut merged = Vec::with_capacity(custom.len() + builtins.len());
    // 用户自定义节点优先（同名覆盖内置节点）
    for node in custom.into_iter().chain(builtins) {
        if seen.insert(node.id.clone()) {
            merged.push(node);
        }
    }
    merged
}

/// 检测是否已开启 Windows 开机自启
#[cfg(windows)]
pub fn is_autostart_enabled() -> bool {
    silent_command("reg")
        .args(["query", RUN_REG_PATH, "/v", RUN_VALUE_NAME])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn is_autostart_enabled() -> bool {
    false
}

/// 设置或取消 Windows 开机静默自启（`"<exe>" serve --silent`）
#[cfg(windows)]
pub fn set_autostart(enabled: bool) -> Result<()> {
    if enabled {
        let exe = std::env::current_exe()?;
        let cmd_val = format!("\"{}\" serve --silent", exe.display());
        let status = silent_command("reg")
            .args([
                "add",
                RUN_REG_PATH,
                "/v",
                RUN_VALUE_NAME,
                "/t",
                "REG_SZ",
                "/d",
                &cmd_val,
                "/f",
            ])
            .status()?;
        if !status.success() {
            anyhow::bail!("设置开机自启失败");
        }
    } else {
        let _ = silent_command("reg")
            .args(["delete", RUN_REG_PATH, "/v", RUN_VALUE_NAME, "/f"])
            .status()?;
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_autostart(_enabled: bool) -> Result<()> {
    Ok(())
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
        };
        cfg.enabled_ecosystems.insert("npm".into());
        cfg.save_to(&tmp).unwrap();

        let loaded = UserConfig::load_or_default(&tmp);
        assert!(loaded.github_accel);
        assert!(loaded.git_accel);
        assert!(loaded.enabled_ecosystems.contains("npm"));

        let _ = std::fs::remove_file(&tmp);
    }
}
