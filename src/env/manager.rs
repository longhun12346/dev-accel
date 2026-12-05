use crate::env::ca::LocalCaBundle;
use crate::env::config::{default_config_path, default_mirrors_path, UserConfig};
use crate::env::git::get_global_git_config;
use crate::env::platform::{
    self, global_proxy_enabled as is_global_proxy_enabled, install_ca as install_user_root_ca,
    is_ca_installed as is_user_root_ca_installed, proxy_url as get_pac_url,
    uninstall_ca as uninstall_user_root_ca,
};
use crate::env::platform::{is_autostart_enabled, set_autostart, takeover_env};
use crate::env::runtime::default_app_data_dir;
use crate::env::state::{EnvStateSnapshot, TakeoverEntry};
use crate::env::user_env::takeover_tool;
use crate::env::watchdog::{default_state_path, restore_entry, restore_snapshot};
use crate::logging::default_log_path;
use anyhow::Result;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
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
    pub platform: platform::Capabilities,
    pub ca_installed: bool,
    pub autostart_enabled: bool,
    pub global_proxy_enabled: bool,
    pub github_accel_enabled: bool,
    pub git_accel_enabled: bool,
    pub docker_mirror_url: String,
    pub winget_downloader: String,
    pub pac_url: String,
    /// 运行期是否临时替换了用户原有的 PAC（公司内网分流将失效，直到关闭加速）
    pub pac_replaced: bool,
    pub git_proxy: String,
    pub log_path: String,
    pub mirrors_path: String,
    pub takeover_count: usize,
    pub takeover_keys: Vec<String>,
    /// 各包管理器/工具生态开关状态（npm / pypi / go / hf / rustup）
    pub eco_enabled: HashMap<String, bool>,
}

/// 统一管理外部系统/工具配置接管与安全回滚
pub struct EnvManager {
    port: u16,
    snapshot: Mutex<EnvStateSnapshot>,
    changed_ecosystems: Mutex<HashSet<String>>,
    sys_cache: RwLock<Option<CachedSystemProbe>>,
}

impl EnvManager {
    /// Restore opt-in tool preferences only after healthy mirror selection.
    /// CA availability must not prevent non-TLS-interception ecosystems.
    pub async fn apply_saved_ecosystems(
        &self,
        ecosystems: &[crate::core::ecosystem::EcosystemStatus],
    ) {
        for ecosystem in ecosystems {
            if ecosystem.supports_toggle {
                if let Some(best) = &ecosystem.best.as_ref().filter(|best| best.ok) {
                    if let Err(error) = self
                        .set_ecosystem_accel_inner(
                            &ecosystem.id,
                            true,
                            Some(&best.mirror_url),
                            true,
                        )
                        .await
                    {
                        tracing::warn!(id = %ecosystem.id, %error, "生态偏好恢复失败，可从面板重试");
                    }
                }
            }
        }
    }
    pub fn new(port: u16) -> Self {
        Self {
            port,
            snapshot: Mutex::new(EnvStateSnapshot {
                pid: std::process::id(),
                pid_start: crate::env::watchdog::process_start_time(std::process::id()),
                entries: Vec::new(),
            }),
            changed_ecosystems: Mutex::new(HashSet::new()),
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
        let probed = tokio::task::spawn_blocking(|| CachedSystemProbe {
            fetched_at: Instant::now(),
            ca_installed: is_user_root_ca_installed(),
            autostart_enabled: is_autostart_enabled(),
            global_proxy_enabled: is_global_proxy_enabled(),
            winget_downloader: platform::winget_status(),
            pac_url: get_pac_url()
                .ok()
                .flatten()
                .unwrap_or_else(|| "未设置".into()),
            git_proxy: get_global_git_config("http.https://github.com.proxy")
                .ok()
                .flatten()
                .unwrap_or_else(|| "未设置".into()),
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
        let pac_replaced = existing_pac_replaced(&snap.entries);
        let github_accel_enabled = snap.entries.iter().any(|e| platform::github_key(&e.key));
        let git_accel_enabled = snap.entries.iter().any(|e| platform::git_key(&e.key));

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
            platform: platform::capabilities(),
            ca_installed,
            autostart_enabled,
            global_proxy_enabled,
            github_accel_enabled,
            git_accel_enabled,
            docker_mirror_url: format!("http://127.0.0.1:{}", self.port),
            winget_downloader,
            pac_url: crate::gateway::traffic::redact_target(&pac_url),
            pac_replaced,
            git_proxy: crate::gateway::traffic::redact_target(&git_proxy),
            log_path: default_log_path().display().to_string(),
            mirrors_path: default_mirrors_path().display().to_string(),
            takeover_count: snap.entries.len(),
            takeover_keys: snap.entries.iter().map(|entry| entry.key.clone()).collect(),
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
                let mut snapshot = self.snapshot.lock().await;
                if let Err(error) = platform::resume_github(&mut snapshot, self.port) {
                    tracing::warn!(%error, "请从面板重新开启 GitHub 下载加速");
                }
            }
            if cfg.git_accel {
                let mut snapshot = self.snapshot.lock().await;
                let ca_path = default_app_data_dir().join("ca/root-ca.crt");
                if let Err(error) = platform::apply_git(
                    &mut snapshot,
                    &format!("http://127.0.0.1:{}", self.port),
                    &ca_path,
                ) {
                    tracing::warn!(%error, "请从面板重新开启 Git Clone 加速");
                }
            }
        }
    }

    fn update_user_config<F: FnOnce(&mut UserConfig)>(&self, f: F) -> Result<()> {
        let path = default_config_path();
        let mut cfg = UserConfig::load_for_update(&path)?;
        f(&mut cfg);
        cfg.save_to(&path)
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
            anyhow::bail!("请先安装受限本地根证书，再开启 GitHub 下载加速");
        }
        let mut snap = self.snapshot.lock().await;
        let existing: HashSet<_> = snap.entries.iter().map(|entry| entry.key.clone()).collect();
        if enabled {
            platform::apply_github(&mut snap, self.port)?;
            if existing_pac_replaced(&snap.entries) {
                tracing::warn!(
                    "已临时替换系统原有 PAC：加速期间非 GitHub 域名的企业代理分流会失效，关闭加速后自动还原"
                );
            }
        } else {
            self.update_user_config(|c| c.github_accel = false)?;
            snap.restore_selected(&default_state_path(), platform::github_key, restore_entry)?;
            self.invalidate_sys_cache().await;
            return Ok(());
        }
        if let Err(error) = self.update_user_config(|c| c.github_accel = true) {
            snap.restore_selected(
                &default_state_path(),
                |key| platform::github_key(key) && !existing.contains(key),
                restore_entry,
            )?;
            return Err(error);
        }
        self.invalidate_sys_cache().await;
        Ok(())
    }

    /// 开关 Git Clone 加速（联动 `http.https://github.com.proxy`）
    pub async fn set_git_accel(&self, enabled: bool) -> Result<()> {
        if enabled && !is_user_root_ca_installed() {
            anyhow::bail!("请先安装受限本地根证书，再开启 Git Clone 加速（避免 Git TLS 校验失败）");
        }
        let mut snap = self.snapshot.lock().await;
        let existing: HashSet<_> = snap.entries.iter().map(|entry| entry.key.clone()).collect();
        if enabled {
            let ca_path = default_app_data_dir().join("ca/root-ca.crt");
            platform::apply_git(
                &mut snap,
                &format!("http://127.0.0.1:{}", self.port),
                &ca_path,
            )?;
        } else {
            self.update_user_config(|c| c.git_accel = false)?;
            snap.restore_selected(&default_state_path(), platform::git_key, restore_entry)?;
            self.invalidate_sys_cache().await;
            return Ok(());
        }
        if let Err(error) = self.update_user_config(|c| c.git_accel = true) {
            snap.restore_selected(
                &default_state_path(),
                |key| platform::git_key(key) && !existing.contains(key),
                restore_entry,
            )?;
            return Err(error);
        }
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
        self.set_ecosystem_accel_inner(eco_id, enabled, mirror_url, false)
            .await
    }

    async fn set_ecosystem_accel_inner(
        &self,
        eco_id: &str,
        enabled: bool,
        mirror_url: Option<&str>,
        saved_only: bool,
    ) -> Result<()> {
        let mut snap = self.snapshot.lock().await;
        // Re-check under the same lock as user toggles/restore-all. A stale
        // startup probe must never undo a user's freshly disabled preference.
        if saved_only
            && (self.changed_ecosystems.lock().await.contains(eco_id)
                || !UserConfig::load_or_default(&default_config_path())
                    .enabled_ecosystems
                    .contains(eco_id))
        {
            return Ok(());
        }
        if !saved_only {
            self.changed_ecosystems.lock().await.insert(eco_id.into());
            UserConfig::load_for_update(&default_config_path())?;
        }

        let keys_for_eco: &[&str] = match eco_id {
            "npm" => &["npm:registry"],
            "pypi" => &["pip:global.index-url", "env:UV_DEFAULT_INDEX"],
            "go" => &["go:GOPROXY"],
            "hf" => &["env:HF_ENDPOINT"],
            "rustup" => &["env:RUSTUP_DIST_SERVER", "env:RUSTUP_UPDATE_ROOT"],
            "cargo" => anyhow::bail!(
                "Cargo 不自动改写 ~/.cargo/config.toml，请点击卡片下方按钮复制配置片段"
            ),
            _ => anyhow::bail!("不支持的生态标识: {eco_id}"),
        };

        let existing: HashSet<_> = snap.entries.iter().map(|e| e.key.clone()).collect();
        if enabled {
            let url = mirror_url
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("暂无可用镜像地址，请等待测速完成"))?;

            let result: Result<()> = (|| {
                match eco_id {
                    "npm" => takeover_tool(&mut snap, "npm:registry", url)?,
                    "pypi" => {
                        // 同时覆盖 pip（立即生效）与 uv（UV_DEFAULT_INDEX 环境变量，新开终端生效）
                        takeover_tool(&mut snap, "pip:global.index-url", url)?;
                        takeover_env(&mut snap, "UV_DEFAULT_INDEX", url)?;
                    }
                    "go" => takeover_tool(&mut snap, "go:GOPROXY", url)?,
                    "hf" => takeover_env(&mut snap, "HF_ENDPOINT", url)?,
                    "rustup" => {
                        let base = url.trim_end_matches('/');
                        takeover_env(&mut snap, "RUSTUP_DIST_SERVER", base)?;
                        takeover_env(&mut snap, "RUSTUP_UPDATE_ROOT", &format!("{base}/rustup"))?;
                    }
                    _ => unreachable!(),
                }
                Ok(())
            })();
            if let Err(error) = result {
                snap.restore_selected(
                    &default_state_path(),
                    |key| keys_for_eco.contains(&key) && !existing.contains(key),
                    restore_entry,
                )?;
                return Err(error);
            }
        } else {
            if !saved_only {
                self.update_user_config(|c| {
                    c.enabled_ecosystems.remove(eco_id);
                })?;
            }
            snap.restore_selected(
                &default_state_path(),
                |k| keys_for_eco.contains(&k),
                restore_entry,
            )?;
        }
        if !saved_only && enabled {
            if let Err(error) = self.update_user_config(|c| {
                c.enabled_ecosystems.insert(eco_id.to_string());
            }) {
                snap.restore_selected(
                    &default_state_path(),
                    |key| keys_for_eco.contains(&key) && !existing.contains(key),
                    restore_entry,
                )?;
                return Err(error);
            }
        }
        Ok(())
    }

    /// 安全还原所有由本程序接管的外部配置并清理 `state.json`
    pub async fn restore_all(&self) -> Result<()> {
        let mut snap = self.snapshot.lock().await;
        self.changed_ecosystems
            .lock()
            .await
            .extend(["npm", "pypi", "go", "hf", "rustup"].map(str::to_owned));
        let preferences = self.update_user_config(|c| {
            c.github_accel = false;
            c.git_accel = false;
            c.enabled_ecosystems.clear();
        });
        let restoration = restore_snapshot(&mut snap, &default_state_path());
        self.invalidate_sys_cache().await;
        restoration.and(preferences)
    }

    pub async fn restore_on_exit(&self) -> Result<()> {
        let mut snap = self.snapshot.lock().await;
        restore_snapshot(&mut snap, &default_state_path())
    }
}

/// 用户是否本来就配置了自己的 PAC（Windows AutoConfigURL / GNOME autoconfig-url）。
/// 若是，加速期间等于临时替换，需要在面板与日志里明确提示。
fn existing_pac_replaced(entries: &[TakeoverEntry]) -> bool {
    entries
        .iter()
        .filter(|entry| platform::github_key(&entry.key))
        .filter_map(|entry| entry.original_value.as_deref())
        .any(|original| {
            if original.trim().is_empty() {
                return false;
            }
            if let Ok(map) =
                serde_json::from_str::<std::collections::BTreeMap<String, String>>(original)
            {
                return map
                    .get("autoconfig-url")
                    .map(|value| !value.trim().is_empty())
                    .unwrap_or(false);
            }
            original.starts_with("http://")
                || original.starts_with("https://")
                || original.starts_with("file:")
        })
}
