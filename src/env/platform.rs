//! Platform integrations live here; the gateway and scheduler stay platform-neutral.
use crate::env::state::{EnvStateSnapshot, TakeoverEntry};
use anyhow::Result;
use serde::Serialize;
use std::path::Path;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod unsupported;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
use unsupported as backend;
#[cfg(windows)]
use windows as backend;

#[derive(Debug, Clone, Serialize)]
pub struct Capabilities {
    pub os: &'static str,
    pub system_proxy: bool,
    pub ca_install: bool,
    pub autostart: bool,
    pub user_env: bool,
    pub tray: bool,
    pub winget: bool,
    pub env_hint: String,
}

pub fn capabilities() -> Capabilities {
    backend::capabilities()
}
pub fn is_ca_installed() -> bool {
    backend::is_ca_installed()
}
pub fn install_ca(path: &Path) -> Result<()> {
    backend::install_ca(path)
}
pub fn uninstall_ca() -> Result<()> {
    backend::uninstall_ca()
}
pub fn proxy_url() -> Result<Option<String>> {
    backend::proxy_url()
}
pub fn global_proxy_enabled() -> bool {
    backend::global_proxy_enabled()
}
pub fn is_autostart_enabled() -> bool {
    backend::is_autostart_enabled()
}
pub fn set_autostart(enabled: bool) -> Result<()> {
    backend::set_autostart(enabled)
}
pub fn apply_github(snapshot: &mut EnvStateSnapshot, port: u16) -> Result<()> {
    let existing: std::collections::HashSet<_> = snapshot
        .entries
        .iter()
        .map(|entry| entry.key.clone())
        .collect();
    if let Err(error) = backend::apply_github(snapshot, port) {
        snapshot.restore_selected(
            &super::watchdog::default_state_path(),
            |key| github_key(key) && !existing.contains(key),
            super::watchdog::restore_entry,
        )?;
        return Err(error);
    }
    Ok(())
}
pub fn apply_git(snapshot: &mut EnvStateSnapshot, proxy_url: &str, ca_path: &Path) -> Result<()> {
    use super::git::{takeover, GIT_GITHUB_CA_KEY, GIT_GITHUB_PROXY_KEY};
    let path = super::watchdog::default_state_path();
    let proxy = (GIT_GITHUB_PROXY_KEY, proxy_url);
    match std::env::consts::OS {
        "windows" => takeover(snapshot, &path, &[proxy]),
        "macos" | "linux" => {
            let ca = ca_path.canonicalize()?;
            let ca = ca
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("non-UTF-8 CA path"))?;
            takeover(snapshot, &path, &[proxy, (GIT_GITHUB_CA_KEY, ca)])
        }
        _ => anyhow::bail!("当前平台尚不支持 Git 接管"),
    }
}
pub fn git_key(key: &str) -> bool {
    backend::git_key(key)
}
pub fn github_key(key: &str) -> bool {
    backend::github_key(key)
}
pub fn restore(entry: &TakeoverEntry) -> Option<Result<bool>> {
    backend::restore(entry)
}
pub fn get_user_env(name: &str) -> Result<Option<String>> {
    backend::get_user_env(name)
}
pub fn apply_user_env(name: &str, value: &str) -> Result<TakeoverEntry> {
    backend::apply_user_env(name, value)
}
pub(super) fn takeover_env(snapshot: &mut EnvStateSnapshot, name: &str, value: &str) -> Result<()> {
    if snapshot
        .entries
        .iter()
        .any(|entry| entry.key == format!("env:{name}"))
    {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    let result = backend::apply_env(name, value, |entry| {
        snapshot.entries.push(entry.clone());
        snapshot.persist(&super::watchdog::default_state_path())
    });
    #[cfg(target_os = "macos")]
    if let Err(error) = result {
        snapshot.restore_selected(
            &super::watchdog::default_state_path(),
            |key| key == format!("env:{name}"),
            restore_user_env,
        )?;
        return Err(error);
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    snapshot.takeover(
        &super::watchdog::default_state_path(),
        TakeoverEntry {
            key: format!("env:{name}"),
            original_value: get_user_env(name)?,
            target: None,
            applied_value: value.into(),
        },
        || apply_user_env(name, value).map(|_| ()),
        restore_user_env,
    )?;
    #[cfg(target_os = "linux")]
    snapshot.takeover(
        &super::watchdog::default_state_path(),
        TakeoverEntry {
            key: format!("env:{name}"),
            original_value: get_user_env(name)?,
            target: None,
            applied_value: value.into(),
        },
        || apply_user_env(name, value).map(|_| ()),
        restore_user_env,
    )?;
    Ok(())
}
pub(super) fn resume_github(snapshot: &mut EnvStateSnapshot, port: u16) -> Result<()> {
    #[cfg(target_os = "macos")]
    return backend::apply_pac(snapshot, port, false);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        apply_github(snapshot, port)
    }
    #[cfg(target_os = "linux")]
    apply_github(snapshot, port)
}
pub(super) fn restore_unattended(entry: &TakeoverEntry) -> Option<Result<bool>> {
    #[cfg(target_os = "macos")]
    return backend::restore_pac(entry, false);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        restore(entry)
    }
    #[cfg(target_os = "linux")]
    restore(entry)
}
pub fn restore_user_env(entry: &TakeoverEntry) -> Result<bool> {
    backend::restore_user_env(entry)
}
pub fn winget_status() -> String {
    backend::winget_status()
}
