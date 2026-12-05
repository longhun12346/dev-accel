use super::*;
use crate::env::{config, user_env, watchdog::default_state_path, winget, wininet};

pub fn capabilities() -> Capabilities {
    Capabilities {
        os: "windows",
        system_proxy: true,
        ca_install: true,
        autostart: true,
        user_env: true,
        tray: true,
        winget: true,
        env_hint: "环境变量在新开终端中生效".into(),
    }
}
pub fn is_ca_installed() -> bool {
    wininet::is_user_root_ca_installed()
}
pub fn install_ca(path: &Path) -> Result<()> {
    wininet::install_user_root_ca(path)
}
pub fn uninstall_ca() -> Result<()> {
    wininet::uninstall_user_root_ca()
}
pub fn proxy_url() -> Result<Option<String>> {
    wininet::get_pac_url()
}
pub fn global_proxy_enabled() -> bool {
    wininet::is_global_proxy_enabled()
}
pub fn is_autostart_enabled() -> bool {
    config::is_autostart_enabled()
}
pub fn set_autostart(enabled: bool) -> Result<()> {
    config::set_autostart(enabled)
}
pub fn github_key(key: &str) -> bool {
    matches!(key, "wininet:AutoConfigURL" | "winget:network.downloader")
}
pub fn git_key(key: &str) -> bool {
    key == "git:http.https://github.com.proxy"
}
pub fn apply_github(snapshot: &mut EnvStateSnapshot, port: u16) -> Result<()> {
    if !snapshot
        .entries
        .iter()
        .any(|e| e.key == "wininet:AutoConfigURL")
    {
        let pac = format!("http://127.0.0.1:{port}/pac");
        snapshot.takeover(
            &default_state_path(),
            TakeoverEntry {
                key: "wininet:AutoConfigURL".into(),
                original_value: wininet::get_pac_url()?,
                target: None,
                applied_value: pac.clone(),
            },
            || wininet::apply_pac_url(&pac).map(|_| ()),
            wininet::restore_pac_url,
        )?;
    }
    if !snapshot
        .entries
        .iter()
        .any(|e| e.key == "winget:network.downloader")
    {
        let path = winget::default_winget_settings_path();
        snapshot.takeover(
            &default_state_path(),
            TakeoverEntry {
                key: "winget:network.downloader".into(),
                original_value: winget::get_winget_downloader(&path)?,
                target: None,
                applied_value: "wininet".into(),
            },
            || winget::apply_winget_wininet(&path).map(|_| ()),
            |entry| winget::restore_winget_downloader(&path, entry),
        )?;
    }
    snapshot.persist(&default_state_path())
}
pub fn restore(entry: &TakeoverEntry) -> Option<Result<bool>> {
    match entry.key.as_str() {
        "wininet:AutoConfigURL" => Some(wininet::restore_pac_url(entry)),
        "winget:network.downloader" => Some(winget::restore_winget_downloader(
            &winget::default_winget_settings_path(),
            entry,
        )),
        _ => None,
    }
}
pub fn get_user_env(name: &str) -> Result<Option<String>> {
    user_env::get_user_env(name)
}
pub fn apply_user_env(name: &str, value: &str) -> Result<TakeoverEntry> {
    user_env::apply_user_env(name, value)
}
pub fn restore_user_env(entry: &TakeoverEntry) -> Result<bool> {
    user_env::restore_user_env(entry)
}
pub fn winget_status() -> String {
    winget::get_winget_downloader(&winget::default_winget_settings_path())
        .ok()
        .flatten()
        .unwrap_or_else(|| "默认".into())
}
