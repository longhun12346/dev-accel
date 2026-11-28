use crate::env::runtime::silent_command;
use crate::env::state::TakeoverEntry;
use anyhow::Result;
use std::path::Path;

#[cfg(windows)]
const WININET_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
#[cfg(windows)]
const AUTO_CONFIG_VALUE: &str = "AutoConfigURL";
#[cfg(windows)]
const ROOT_CA_CN: &str = "dev-accel Local Root CA";

/// 通知 Windows WinINET 立即刷新代理设置（使 PAC 变更对浏览器和 winget 立刻生效）
#[cfg(windows)]
pub fn notify_wininet_refresh() {
    use windows_sys::Win32::Networking::WinInet::{
        InternetSetOptionW, INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED,
    };
    unsafe {
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_SETTINGS_CHANGED,
            std::ptr::null_mut(),
            0,
        );
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_REFRESH,
            std::ptr::null_mut(),
            0,
        );
    }
}

#[cfg(not(windows))]
pub fn notify_wininet_refresh() {}

/// 读取当前用户的 Windows WinINET `AutoConfigURL` (PAC) 配置（使用 `winreg` 原生 API，空字符串视为 None）
#[cfg(windows)]
pub fn get_pac_url() -> Result<Option<String>> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(key) = hkcu.open_subkey(WININET_SUBKEY) else {
        return Ok(None);
    };
    let val: String = match key.get_value(AUTO_CONFIG_VALUE) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    let trimmed = val.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

#[cfg(not(windows))]
pub fn get_pac_url() -> Result<Option<String>> {
    Ok(None)
}

/// 检测系统是否开启了全局代理（如 Clash/v2ray）
#[cfg(windows)]
pub fn is_global_proxy_enabled() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(key) = hkcu.open_subkey(WININET_SUBKEY) else {
        return false;
    };
    let enabled: u32 = key.get_value("ProxyEnable").unwrap_or(0);
    enabled != 0
}

#[cfg(not(windows))]
pub fn is_global_proxy_enabled() -> bool {
    false
}

/// 接管 Windows WinINET PAC (`AutoConfigURL`)，并广播刷新
#[cfg(windows)]
pub fn apply_pac_url(pac_url: &str) -> Result<TakeoverEntry> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};
    use winreg::RegKey;

    let original = get_pac_url()?;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu.open_subkey_with_flags(WININET_SUBKEY, KEY_WRITE)?;
    key.set_value(AUTO_CONFIG_VALUE, &pac_url)?;
    notify_wininet_refresh();
    Ok(TakeoverEntry {
        key: "wininet:AutoConfigURL".to_string(),
        original_value: original,
        applied_value: pac_url.to_string(),
    })
}

#[cfg(not(windows))]
pub fn apply_pac_url(pac_url: &str) -> Result<TakeoverEntry> {
    Ok(TakeoverEntry {
        key: "wininet:AutoConfigURL".to_string(),
        original_value: None,
        applied_value: pac_url.to_string(),
    })
}

/// 安全还原 Windows WinINET PAC（仅当当前值仍等于本程序写入值时才还原）
#[cfg(windows)]
pub fn restore_pac_url(entry: &TakeoverEntry) -> Result<bool> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};
    use winreg::RegKey;

    let current = get_pac_url()?;
    if !entry.can_safely_restore(current.as_deref()) {
        return Ok(false);
    }
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu.open_subkey_with_flags(WININET_SUBKEY, KEY_WRITE)?;
    match &entry.original_value {
        Some(orig) => key.set_value(AUTO_CONFIG_VALUE, orig)?,
        None => {
            let _ = key.delete_value(AUTO_CONFIG_VALUE);
        }
    }
    notify_wininet_refresh();
    Ok(true)
}

#[cfg(not(windows))]
pub fn restore_pac_url(_entry: &TakeoverEntry) -> Result<bool> {
    Ok(false)
}

/// 检测本地 Root CA 是否已被当前用户受信任根存储信任
#[cfg(windows)]
pub fn is_user_root_ca_installed() -> bool {
    silent_command("certutil")
        .args(["-user", "-verifystore", "Root", ROOT_CA_CN])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn is_user_root_ca_installed() -> bool {
    false
}

/// 将本地 Root CA 安装到当前用户（CurrentUser\Root）受信任根证书存储（无需管理员权限）
#[cfg(windows)]
pub fn install_user_root_ca(root_cert_path: &Path) -> Result<()> {
    let status = silent_command("certutil")
        .args([
            "-user",
            "-addstore",
            "Root",
            &root_cert_path.to_string_lossy(),
        ])
        .status()?;
    if !status.success() {
        anyhow::bail!("certutil failed to install root CA into CurrentUser\\Root");
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn install_user_root_ca(_root_cert_path: &Path) -> Result<()> {
    Ok(())
}

/// 从当前用户受信任根证书存储卸载本地 Root CA
#[cfg(windows)]
pub fn uninstall_user_root_ca() -> Result<()> {
    let status = silent_command("certutil")
        .args(["-user", "-delstore", "Root", ROOT_CA_CN])
        .status()?;
    if !status.success() {
        anyhow::bail!("certutil failed to uninstall root CA from CurrentUser\\Root");
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn uninstall_user_root_ca() -> Result<()> {
    Ok(())
}
