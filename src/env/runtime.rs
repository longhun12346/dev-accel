use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 运行期单实例元数据（持久化在 `%LOCALAPPDATA%\dev-accel\runtime.json`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub pid: u32,
    pub port: u16,
    pub ui_url: String,
}

pub fn default_app_data_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("DEV_ACCEL_HOME") {
        return PathBuf::from(path);
    }
    #[cfg(windows)]
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(base).join("dev-accel");
    }
    directories::BaseDirs::new()
        .map(|dirs| dirs.data_local_dir().join("dev-accel"))
        .unwrap_or_else(|| std::env::temp_dir().join("dev-accel"))
}

pub fn default_runtime_path() -> PathBuf {
    default_app_data_dir().join("runtime.json")
}

impl RuntimeInfo {
    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::env::state::atomic_write(path, &serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    pub fn load_from(path: &Path) -> Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(path)?;
        Ok(Some(serde_json::from_str(&raw)?))
    }
}

/// 创建静默子进程命令（Windows 下强制附加 `CREATE_NO_WINDOW`，彻底杜绝 GUI 进程调用子命令时闪现黑框）
pub fn silent_command(program: &str) -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 使用系统默认浏览器打开 URL（底层直接调用 ShellExecuteW，不经过 cmd.exe，无特殊字符转义风险）
pub fn open_in_browser(url: &str) {
    let _ = open::that_detached(url);
}
