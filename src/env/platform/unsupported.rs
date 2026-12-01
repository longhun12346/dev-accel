use super::*;
fn unsupported<T>() -> Result<T> {
    anyhow::bail!("当前平台尚不支持系统集成，请使用显式代理或 /gh/ 网关")
}
pub fn capabilities() -> Capabilities {
    Capabilities {
        os: std::env::consts::OS,
        system_proxy: false,
        ca_install: false,
        autostart: false,
        user_env: false,
        tray: false,
        winget: false,
        env_hint: "请手动配置环境变量".into(),
    }
}
pub fn is_ca_installed() -> bool {
    false
}
pub fn install_ca(_: &Path) -> Result<()> {
    unsupported()
}
pub fn uninstall_ca() -> Result<()> {
    unsupported()
}
pub fn proxy_url() -> Result<Option<String>> {
    Ok(None)
}
pub fn global_proxy_enabled() -> bool {
    false
}
pub fn is_autostart_enabled() -> bool {
    false
}
pub fn set_autostart(_: bool) -> Result<()> {
    unsupported()
}
pub fn apply_github(_: &mut EnvStateSnapshot, _: u16) -> Result<()> {
    unsupported()
}
pub fn git_key(_: &str) -> bool {
    false
}
pub fn github_key(_: &str) -> bool {
    false
}
pub fn restore(_: &TakeoverEntry) -> Option<Result<bool>> {
    None
}
pub fn get_user_env(_: &str) -> Result<Option<String>> {
    unsupported()
}
pub fn apply_user_env(_: &str, _: &str) -> Result<TakeoverEntry> {
    unsupported()
}
pub fn restore_user_env(_: &TakeoverEntry) -> Result<bool> {
    unsupported()
}
pub fn winget_status() -> String {
    "不支持".into()
}
