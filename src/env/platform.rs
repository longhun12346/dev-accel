//! Platform integrations live here; the gateway and scheduler stay platform-neutral.
use crate::env::state::{EnvStateSnapshot, TakeoverEntry};
use anyhow::Result;
use serde::Serialize;
use std::path::Path;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(windows, target_os = "macos")))]
mod unsupported;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(not(any(windows, target_os = "macos")))]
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
    backend::apply_github(snapshot, port)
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
pub fn restore_user_env(entry: &TakeoverEntry) -> Result<bool> {
    backend::restore_user_env(entry)
}
pub fn winget_status() -> String {
    backend::winget_status()
}
