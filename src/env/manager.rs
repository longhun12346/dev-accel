use crate::env::ca::LocalCaBundle;
use crate::env::config::{
    default_config_path, default_mirrors_path, is_autostart_enabled, set_autostart, UserConfig,
};
use crate::env::git::{apply_git_github_proxy, get_global_git_config, restore_git_github_proxy};
use crate::env::runtime::default_app_data_dir;
use crate::env::state::{EnvStateSnapshot, TakeoverEntry};
use crate::env::user_env::{
    apply_goproxy, apply_npm_registry, apply_pip_index, apply_user_env, restore_goproxy,
    restore_npm_registry, restore_pip_index, restore_user_env,
};
use crate::env::watchdog::default_state_path;
use crate::env::winget::{
    apply_winget_wininet, default_winget_settings_path, get_winget_downloader,
    restore_winget_downloader,
};
use crate::env::wininet::{
    apply_pac_url, get_pac_url, install_user_root_ca, is_global_proxy_enabled,
    is_user_root_ca_installed, restore_pac_url, uninstall_user_root_ca,
};
use crate::logging::default_log_path;
use anyhow::Result;
use serde::Serialize;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock};

const STATUS_CACHE_TTL: Duration = Duration::from_secs(10);

struct CachedSystemProbe {
    fetched_at: Instant,
    ca_installed: bool,
    autostart_enabled: bool,
    global_proxy_enabled: bool,
    winget_downloader: String,
    pac_url: String,
    git_proxy: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvStatusView {
    pub ca_installed: bool,
    pub autostart_enabled: bool,
    pub global_proxy_enabled: bool,
    pub github_accel_enabled: bool,
    pub git_accel_enabled: bool,
    pub docker_mirror_url: String,
    pub winget_downloader: String,
    pub pac_url: String,
    pub git_proxy: String,
    pub log_path: String,
    pub mirrors_path: String,
    /// 各包管理器/工具生态开关状态（npm / pypi / go / hf / rustup）
    pub eco_enabled: HashMap<String, bool>,
}

/// 统一管理外部系统/工具配置接管与安全回滚
pub struct EnvManager {
    port: u16,
    snapshot: Mutex<EnvStateSnapshot>,
    sys_cache: RwLock<Option<CachedSystemProbe>>,
}

impl EnvManager {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            snapshot: Mutex::new(EnvStateSnapshot {
                pid: std::process::id(),
                entries: Vec::new(),
            }),
            sys_cache: RwLock::new(None),
        }
    }

    async fn invalidate_sys_cache(&self) {
        *self.sys_cache.write().await = None;
    }

    async fn read_system_probe(&self) -> (bool, bool, bool, String, String, String) {
        {
            let guard = self.sys_cache.read().await;
            if let Some(c) = guard.as_ref() {
                if c.fetched_at.elapsed() < STATUS_CACHE_TTL {
                    return (
                        c.ca_installed,
                        c.autostart_enabled,
                        c.global_proxy_enabled,
                        c.winget_downloader.clone(),
                        c.pac_url.clone(),
                        c.git_proxy.clone(),
                    );
                }
            }
        }

        // 在阻塞线程池中探测系统外部命令，避免阻塞 Tokio 事件循环
        let probed = tokio::task::spawn_blocking(|| {
            let wg_path = default_winget_settings_path();
            CachedSystemProbe {
                fetched_at: Instant::now(),
                ca_installed: is_user_root_ca_installed(),
                autostart_enabled: is_autostart_enabled(),
                global_proxy_enabled: is_global_proxy_enabled(),
                winget_downloader: get_winget_downloader(&wg_path)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "默认".into()),
                pac_url: get_pac_url()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "未设置".into()),
                git_proxy: get_global_git_config("http.https://github.com.proxy")
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "未设置".into()),
            }
        })
        .await
        .unwrap_or_else(|_| CachedSystemProbe {
            fetched_at: Instant::now(),
            ca_installed: false,
            autostart_enabled: false,
            global_proxy_enabled: false,
            winget_downloader: "默认".into(),
            pac_url: "未设置".into(),
            git_proxy: "未设置".into(),
        });

        let out = (
            probed.ca_installed,
            probed.autostart_enabled,
            probed.global_proxy_enabled,
            probed.winget_downloader.clone(),
            probed.pac_url.clone(),
            probed.git_proxy.clone(),
        );
        *self.sys_cache.write().await = Some(probed);
        out
    }

    pub async fn status(&self) -> EnvStatusView {
        let (
            ca_installed,
            autostart_enabled,
            global_proxy_enabled,
            winget_downloader,
            pac_url,
            git_proxy,
        ) = self.read_system_probe().await;

        let snap = self.snapshot.lock().await;
        let github_accel_enabled = snap
            .entries
            .iter()
            .any(|e| e.key == "wininet:AutoConfigURL");
        let git_accel_enabled = snap
            .entries
            .iter()
            .any(|e| e.key == "git:http.https://github.com.proxy");

        let mut eco_enabled = HashMap::new();
        eco_enabled.insert(
            "npm".to_string(),
            snap.entries.iter().any(|e| e.key == "npm:registry"),
        );
        eco_enabled.insert(
            "pypi".to_string(),
            snap.entries
                .iter()
                .any(|e| e.key == "pip:global.index-url" || e.key == "env:UV_DEFAULT_INDEX"),
        );
        eco_enabled.insert(
            "cargo".to_string(),
            snap.entries
                .iter()
                .any(|e| e.key == "env:CARGO_SOURCE_CRATES_IO_REPLACE_WITH"),
        );
        eco_enabled.insert(
            "go".to_string(),
            snap.entries.iter().any(|e| e.key == "go:GOPROXY"),
        );
        eco_enabled.insert(
            "hf".to_string(),
            snap.entries.iter().any(|e| e.key == "env:HF_ENDPOINT"),
        );
        eco_enabled.insert(
            "rustup".to_string(),
            snap.entries
                .iter()
                .any(|e| e.key == "env:RUSTUP_DIST_SERVER"),
        );

        EnvStatusView {
            ca_installed,
            autostart_enabled,
            global_proxy_enabled,
            github_accel_enabled,
            git_accel_enabled,
            docker_mirror_url: format!("http://127.0.0.1:{}", self.port),
            winget_downloader,
            pac_url,
            git_proxy,
            log_path: default_log_path().display().to_string(),
            mirrors_path: default_mirrors_path().display().to_string(),
            eco_enabled,
        }
    }

    pub async fn set_autostart_enabled(&self, enabled: bool) -> Result<()> {
        set_autostart(enabled)?;
        self.invalidate_sys_cache().await;
        Ok(())
    }

    /// 启动时自动按上次保存的 `config.json` 偏好恢复开启对应加速项（不重复弹错）
    pub async fn apply_saved_preferences(&self) {
        let cfg = UserConfig::load_or_default(&default_config_path());
        if is_user_root_ca_installed() {
            if cfg.github_accel {
                let _ = self.set_github_accel(true).await;
            }
            if cfg.git_accel {
                let _ = self.set_git_accel(true).await;
            }
        }
    }

    fn update_user_config<F: FnOnce(&mut UserConfig)>(&self, f: F) {
        let path = default_config_path();
        let mut cfg = UserConfig::load_or_default(&path);
        f(&mut cfg);
        let _ = cfg.save_to(&path);
    }

    pub async fn install_ca(&self) -> Result<()> {
        let ca_dir = default_app_data_dir().join("ca");
        let _ = LocalCaBundle::load_or_generate(&ca_dir)?;
        install_user_root_ca(&ca_dir.join("root-ca.crt"))?;
        self.invalidate_sys_cache().await;
        Ok(())
    }

    pub async fn uninstall_ca(&self) -> Result<()> {
        if is_user_root_ca_installed() {
            uninstall_user_root_ca()?;
        }
        self.invalidate_sys_cache().await;
        Ok(())
    }

    /// 开关 GitHub & winget 加速（联动 WinINET PAC + winget `wininet`）
    pub async fn set_github_accel(&self, enabled: bool) -> Result<()> {
        if enabled && !is_user_root_ca_installed() {
            anyhow::bail!("请先安装受限本地根证书，再开启 GitHub & winget 加速（避免 HTTPS 证书错误）");
        }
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

        self.persist_locked(&snap)?;
        self.update_user_config(|c| c.github_accel = enabled);
        self.invalidate_sys_cache().await;
        Ok(())
    }

    /// 开关 Git Clone 加速（联动 `http.https://github.com.proxy`）
    pub async fn set_git_accel(&self, enabled: bool) -> Result<()> {
        if enabled && !is_user_root_ca_installed() {
            anyhow::bail!("请先安装受限本地根证书，再开启 Git Clone 加速（避免 Git TLS 校验失败）");
        }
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

        self.persist_locked(&snap)?;
        self.update_user_config(|c| c.git_accel = enabled);
        self.invalidate_sys_cache().await;
        Ok(())
    }

    /// 一键开启推荐加速（安装受限根证书 + 开启 GitHub/winget + 开启 Git Clone）
    pub async fn enable_recommended(&self) -> Result<()> {
        if !is_user_root_ca_installed() {
            self.install_ca().await?;
        }
        self.set_github_accel(true).await?;
        self.set_git_accel(true).await?;
        Ok(())
    }

    /// 开关指定包管理器/工具生态的镜像加速（全部纳入 state.json 安全回滚）
    pub async fn set_ecosystem_accel(
        &self,
        eco_id: &str,
        enabled: bool,
        mirror_url: Option<&str>,
    ) -> Result<()> {
        let mut snap = self.snapshot.lock().await;

        let keys_for_eco: &[&str] = match eco_id {
            "npm" => &["npm:registry"],
            "pypi" => &["pip:global.index-url", "env:UV_DEFAULT_INDEX"],
            "go" => &["go:GOPROXY"],
            "hf" => &["env:HF_ENDPOINT"],
            "rustup" => &["env:RUSTUP_DIST_SERVER", "env:RUSTUP_UPDATE_ROOT"],
            "cargo" => anyhow::bail!("Cargo 不自动改写 ~/.cargo/config.toml，请点击卡片下方按钮复制配置片段"),
            _ => anyhow::bail!("不支持的生态标识: {eco_id}"),
        };

        if enabled {
            let url = mirror_url
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("暂无可用镜像地址，请等待测速完成"))?;

            // 若已有旧接管项，先移除避免重复
            if snap.entries.iter().any(|e| keys_for_eco.contains(&e.key.as_str())) {
                return Ok(());
            }

            match eco_id {
                "npm" => snap.entries.push(apply_npm_registry(url)?),
                "pypi" => {
                    // 同时覆盖 pip（立即生效）与 uv（UV_DEFAULT_INDEX 环境变量，新开终端生效）
                    if let Ok(pip_entry) = apply_pip_index(url) {
                        snap.entries.push(pip_entry);
                    }
                    snap.entries.push(apply_user_env("UV_DEFAULT_INDEX", url)?);
                }
                "go" => snap.entries.push(apply_goproxy(url)?),
                "hf" => snap.entries.push(apply_user_env("HF_ENDPOINT", url)?),
                "rustup" => {
                    let base = url.trim_end_matches('/');
                    snap.entries.push(apply_user_env("RUSTUP_DIST_SERVER", base)?);
                    snap.entries
                        .push(apply_user_env("RUSTUP_UPDATE_ROOT", &format!("{base}/rustup"))?);
                }
                _ => unreachable!(),
            }
        } else {
            let mut remaining = Vec::new();
            for entry in snap.entries.drain(..) {
                if keys_for_eco.contains(&entry.key.as_str()) {
                    match entry.key.as_str() {
                        "npm:registry" => {
                            let _ = restore_npm_registry(&entry);
                        }
                        "pip:global.index-url" => {
                            let _ = restore_pip_index(&entry);
                        }
                        "go:GOPROXY" => {
                            let _ = restore_goproxy(&entry);
                        }
                        k if k.starts_with("env:") => {
                            let _ = restore_user_env(&entry);
                        }
                        _ => {}
                    }
                } else {
                    remaining.push(entry);
                }
            }
            snap.entries = remaining;
        }

        self.persist_locked(&snap)?;
        self.update_user_config(|c| {
            if enabled {
                c.enabled_ecosystems.insert(eco_id.to_string());
            } else {
                c.enabled_ecosystems.remove(eco_id);
            }
        });
        Ok(())
    }

    /// 安全还原所有由本程序接管的外部配置并清理 `state.json`
    pub async fn restore_all(&self) -> Result<()> {
        self.set_github_accel(false).await?;
        self.set_git_accel(false).await?;
        for eco in ["npm", "pypi", "cargo", "go", "hf", "rustup"] {
            let _ = self.set_ecosystem_accel(eco, false, None).await;
        }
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
