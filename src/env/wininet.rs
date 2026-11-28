use crate::env::runtime::silent_command;
use crate::env::state::TakeoverEntry;
use anyhow::Result;
use std::path::Path;

const WININET_REG_PATH: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
const AUTO_CONFIG_VALUE: &str = "AutoConfigURL";
const ROOT_CA_CN: &str = "dev-accel Local Root CA";

/// 通知 Windows WinINET 立即刷新代理设置（使 PAC 变更对浏览器和 winget 立刻生效）
#[cfg(windows)]
pub fn notify_wininet_refresh() {
    use windows_sys::Win32::Networking::WinInet::{
        InternetSetOptionW, INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED,
    };
    unsafe {
        InternetSetOptionW(std::ptr::null_mut(), INTERNET_OPTION_SETTINGS_CHANGED, std::ptr::null_mut(), 0);
        InternetSetOptionW(std::ptr::null_mut(), INTERNET_OPTION_REFRESH, std::ptr::null_mut(), 0);
    }
}

#[cfg(not(windows))]
pub fn notify_wininet_refresh() {}

/// 读取当前用户的 Windows WinINET `AutoConfigURL` (PAC) 配置（空字符串视为 None）
#[cfg(windows)]
pub fn get_pac_url() -> Result<Option<String>> {
    let output = silent_command("reg")
        .args(["query", WININET_REG_PATH, "/v", AUTO_CONFIG_VALUE])
        .output()?;
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if line.contains(AUTO_CONFIG_VALUE) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                let val = parts[2..].join(" ").trim().to_string();
                if !val.is_empty() {
                    return Ok(Some(val));
                }
            }
        }
    }
    Ok(None)
}

#[cfg(not(windows))]
pub fn get_pac_url() -> Result<Option<String>> {
    Ok(None)
}

/// 检测系统是否开启了全局代理（如 Clash/v2ray）
#[cfg(windows)]
pub fn is_global_proxy_enabled() -> bool {
    let output = silent_command("reg")
        .args(["query", WININET_REG_PATH, "/v", "ProxyEnable"])
        .output();
    if let Ok(o) = output {
        if o.status.success() {
            let stdout = String::from_utf8_lossy(&o.stdout);
            return stdout.contains("0x1");
        }
    }
    false
}

#[cfg(not(windows))]
pub fn is_global_proxy_enabled() -> bool {
    false
}

/// 接管 Windows WinINET PAC (`AutoConfigURL`)，并广播刷新
#[cfg(windows)]
pub fn apply_pac_url(pac_url: &str) -> Result<TakeoverEntry> {
    let original = get_pac_url()?;
    let status = silent_command("reg")
        .args([
            "add",
            WININET_REG_PATH,
            "/v",
            AUTO_CONFIG_VALUE,
            "/t",
            "REG_SZ",
            "/d",
            pac_url,
            "/f",
        ])
        .status()?;
    if !status.success() {
        anyhow::bail!("failed to set Windows AutoConfigURL");
    }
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
    let current = get_pac_url()?;
    if !entry.can_safely_restore(current.as_deref()) {
        return Ok(false);
    }
    match &entry.original_value {
        Some(orig) => {
            let status = silent_command("reg")
                .args([
                    "add",
                    WININET_REG_PATH,
                    "/v",
                    AUTO_CONFIG_VALUE,
                    "/t",
                    "REG_SZ",
                    "/d",
                    orig,
                    "/f",
                ])
                .status()?;
            if !status.success() {
                anyhow::bail!("failed to restore Windows AutoConfigURL");
            }
        }
        None => {
            let _ = silent_command("reg")
                .args(["delete", WININET_REG_PATH, "/v", AUTO_CONFIG_VALUE, "/f"])
                .status()?;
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
        .args(["-user", "-addstore", "Root", &root_cert_path.to_string_lossy()])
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
