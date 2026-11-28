use crate::env::ca::LocalCaBundle;
use crate::env::git::{apply_git_github_proxy, restore_git_github_proxy};
use crate::env::runtime::default_app_data_dir;
use crate::env::state::{EnvStateSnapshot, TakeoverEntry};
use crate::env::watchdog::default_state_path;
use crate::env::winget::{
    apply_winget_wininet, default_winget_settings_path, restore_winget_downloader,
};
use crate::env::wininet::{
    apply_pac_url, install_user_root_ca, is_global_proxy_enabled, is_user_root_ca_installed,
    restore_pac_url, uninstall_user_root_ca,
};
use anyhow::Result;
use serde::Serialize;
use tokio::sync::Mutex;

#[derive(Debug, Clone, Serialize)]
pub struct EnvStatusView {
    pub ca_installed: bool,
    pub global_proxy_enabled: bool,
    pub github_accel_enabled: bool,
    pub git_accel_enabled: bool,
    pub docker_mirror_url: String,
}

/// 统一管理外部系统/工具配置接管与安全回滚
pub struct EnvManager {
    port: u16,
    snapshot: Mutex<EnvStateSnapshot>,
}

impl EnvManager {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            snapshot: Mutex::new(EnvStateSnapshot {
                pid: std::process::id(),
                entries: Vec::new(),
            }),
        }
    }

    pub async fn status(&self) -> EnvStatusView {
        let snap = self.snapshot.lock().await;
        let github_accel_enabled = snap
            .entries
            .iter()
            .any(|e| e.key == "wininet:AutoConfigURL");
        let git_accel_enabled = snap
            .entries
            .iter()
            .any(|e| e.key == "git:http.https://github.com.proxy");

        EnvStatusView {
            ca_installed: is_user_root_ca_installed(),
            global_proxy_enabled: is_global_proxy_enabled(),
            github_accel_enabled,
            git_accel_enabled,
            docker_mirror_url: format!("http://127.0.0.1:{}", self.port),
        }
    }

    pub fn install_ca(&self) -> Result<()> {
        let ca_dir = default_app_data_dir().join("ca");
        let _ = LocalCaBundle::load_or_generate(&ca_dir)?;
        install_user_root_ca(&ca_dir.join("root-ca.crt"))
    }

    pub fn uninstall_ca(&self) -> Result<()> {
        if is_user_root_ca_installed() {
            uninstall_user_root_ca()?;
        }
        Ok(())
    }

    /// 开关 GitHub & winget 加速（联动 WinINET PAC + winget `wininet`）
    pub async fn set_github_accel(&self, enabled: bool) -> Result<()> {
        let mut snap = self.snapshot.lock().await;
        let wg_path = default_winget_settings_path();

        if enabled {
            let pac_url = format!("http://127.0.0.1:{}/pac", self.port);
            if !snap.entries.iter().any(|e| e.key == "wininet:AutoConfigURL") {
                let pac_entry = apply_pac_url(&pac_url)?;
                snap.entries.push(pac_entry);
            }
            if !snap.entries.iter().any(|e| e.key == "winget:network.downloader") {
                if let Ok(wg_entry) = apply_winget_wininet(&wg_path) {
                    snap.entries.push(wg_entry);
                }
            }
        } else {
            let mut remaining = Vec::new();
            for entry in snap.entries.drain(..) {
                match entry.key.as_str() {
                    "wininet:AutoConfigURL" => {
                        let _ = restore_pac_url(&entry);
                    }
                    "winget:network.downloader" => {
                        let _ = restore_winget_downloader(&wg_path, &entry);
                    }
                    _ => remaining.push(entry),
                }
            }
            snap.entries = remaining;
        }

        self.persist_locked(&snap)
    }

    /// 开关 Git Clone 加速（联动 `http.https://github.com.proxy`）
    pub async fn set_git_accel(&self, enabled: bool) -> Result<()> {
        let mut snap = self.snapshot.lock().await;
        let proxy_url = format!("http://127.0.0.1:{}", self.port);

        if enabled {
            if !snap
                .entries
                .iter()
                .any(|e| e.key == "git:http.https://github.com.proxy")
            {
                let entry: TakeoverEntry = apply_git_github_proxy(&proxy_url)?;
                snap.entries.push(entry);
            }
        } else {
            let mut remaining = Vec::new();
            for entry in snap.entries.drain(..) {
                if entry.key == "git:http.https://github.com.proxy" {
                    let _ = restore_git_github_proxy(&entry);
                } else {
                    remaining.push(entry);
                }
            }
            snap.entries = remaining;
        }

        self.persist_locked(&snap)
    }

    /// 一键开启推荐加速（安装受限根证书 + 开启 GitHub/winget + 开启 Git Clone）
    pub async fn enable_recommended(&self) -> Result<()> {
        if !is_user_root_ca_installed() {
            self.install_ca()?;
        }
        self.set_github_accel(true).await?;
        self.set_git_accel(true).await?;
        Ok(())
    }

    /// 安全还原所有由本程序接管的外部配置并清理 `state.json`
    pub async fn restore_all(&self) -> Result<()> {
        self.set_github_accel(false).await?;
        self.set_git_accel(false).await?;
        let state_path = default_state_path();
        if state_path.exists() {
            let _ = std::fs::remove_file(state_path);
        }
        Ok(())
    }

    fn persist_locked(&self, snap: &EnvStateSnapshot) -> Result<()> {
        let state_path = default_state_path();
        if snap.entries.is_empty() {
            if state_path.exists() {
                let _ = std::fs::remove_file(state_path);
            }
        } else {
            snap.save_to(&state_path)?;
        }
        Ok(())
    }
}
