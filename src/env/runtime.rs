use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 运行期单实例元数据（持久化在 `%LOCALAPPDATA%\dev-accel\runtime.json`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub pid: u32,
    pub port: u16,
    pub ui_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_start: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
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
    /// Verify the instance, not just the PID (which can have been reused).
    /// Legacy versions are checked through their authenticated status endpoint.
    pub async fn is_running(&self) -> Result<bool> {
        if !crate::env::watchdog::is_process_alive_with_start(self.pid, self.pid_start) {
            return Ok(false);
        }
        let ui = reqwest::Url::parse(&self.ui_url)?;
        anyhow::ensure!(
            ui.scheme() == "http"
                && ui.host_str() == Some("127.0.0.1")
                && ui.port_or_known_default() == Some(self.port)
                && ui.username().is_empty()
                && ui.password().is_none(),
            "invalid local instance metadata"
        );
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(2))
            .build()?;
        let path = if self.instance_id.is_some() {
            "/health"
        } else {
            "/api/status"
        };
        let mut request = client.get(format!("http://127.0.0.1:{}{path}", self.port));
        if self.instance_id.is_none() {
            let token = ui
                .query_pairs()
                .find(|(key, _)| key == "token")
                .map(|(_, value)| value.into_owned())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow::anyhow!("legacy runtime has no authentication token"))?;
            request = request.header("X-Dev-Accel-Token", token);
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) if error.is_connect() => return Ok(false),
            Err(_) => anyhow::bail!("无法确认现有实例状态，请安全退出旧实例后重试"),
        };
        if !response.status().is_success() {
            return Ok(false);
        }
        let value: serde_json::Value = serde_json::from_slice(
            &crate::core::network::bounded_bytes(response, 256 * 1024).await?,
        )?;
        Ok(match &self.instance_id {
            Some(expected) => {
                value.get("instance_id").and_then(|value| value.as_str()) == Some(expected.as_str())
            }
            None => {
                value
                    .get("capabilities")
                    .is_some_and(serde_json::Value::is_array)
                    && value.get("env").is_some_and(serde_json::Value::is_object)
            }
        })
    }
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

pub fn try_lock_instance() -> Result<Option<std::fs::File>> {
    let path = default_app_data_dir().join("instance.lock");
    std::fs::create_dir_all(path.parent().unwrap())?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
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

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
