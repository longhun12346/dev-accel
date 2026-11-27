use crate::env::state::TakeoverEntry;
use anyhow::Result;
use std::path::Path;
use std::process::Command;

const WININET_REG_PATH: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
const AUTO_CONFIG_VALUE: &str = "AutoConfigURL";

/// 读取当前用户的 Windows WinINET `AutoConfigURL` (PAC) 配置
#[cfg(windows)]
pub fn get_pac_url() -> Result<Option<String>> {
    let output = Command::new("reg")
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
                return Ok(Some(parts[2..].join(" ")));
            }
        }
    }
    Ok(None)
}

#[cfg(not(windows))]
pub fn get_pac_url() -> Result<Option<String>> {
    Ok(None)
}

/// 接管 Windows WinINET PAC (`AutoConfigURL`)，返回可安全回滚的快照条目
#[cfg(windows)]
pub fn apply_pac_url(pac_url: &str) -> Result<TakeoverEntry> {
    let original = get_pac_url()?;
    let status = Command::new("reg")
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
            let status = Command::new("reg")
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
            let _ = Command::new("reg")
                .args(["delete", WININET_REG_PATH, "/v", AUTO_CONFIG_VALUE, "/f"])
                .status()?;
        }
    }
    Ok(true)
}

#[cfg(not(windows))]
pub fn restore_pac_url(_entry: &TakeoverEntry) -> Result<bool> {
    Ok(false)
}

/// 将本地 Root CA 安装到当前用户（CurrentUser\Root）受信任根证书存储（无需管理员权限）
#[cfg(windows)]
pub fn install_user_root_ca(root_cert_path: &Path) -> Result<()> {
    let status = Command::new("certutil")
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
