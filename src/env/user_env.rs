use crate::env::runtime::silent_command;
use crate::env::state::TakeoverEntry;
use anyhow::Result;

const USER_ENV_REG_PATH: &str = r"HKCU\Environment";

/// 读取当前用户环境变量（`HKCU\Environment`）
#[cfg(windows)]
pub fn get_user_env(name: &str) -> Result<Option<String>> {
    let output = silent_command("reg")
        .args(["query", USER_ENV_REG_PATH, "/v", name])
        .output()?;
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(name) {
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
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
pub fn get_user_env(_name: &str) -> Result<Option<String>> {
    Ok(None)
}

/// 写入当前用户环境变量并广播 `WM_SETTINGCHANGE`
#[cfg(windows)]
pub fn apply_user_env(name: &str, value: &str) -> Result<TakeoverEntry> {
    let original = get_user_env(name)?;
    let status = silent_command("reg")
        .args([
            "add",
            USER_ENV_REG_PATH,
            "/v",
            name,
            "/t",
            "REG_SZ",
            "/d",
            value,
            "/f",
        ])
        .status()?;
    if !status.success() {
        anyhow::bail!("failed to set user env {name}");
    }
    broadcast_env_change();
    Ok(TakeoverEntry {
        key: format!("env:{name}"),
        original_value: original,
        applied_value: value.to_string(),
    })
}

#[cfg(not(windows))]
pub fn apply_user_env(name: &str, value: &str) -> Result<TakeoverEntry> {
    Ok(TakeoverEntry {
        key: format!("env:{name}"),
        original_value: None,
        applied_value: value.to_string(),
    })
}

/// 安全还原当前用户环境变量
#[cfg(windows)]
pub fn restore_user_env(entry: &TakeoverEntry) -> Result<bool> {
    let Some(name) = entry.key.strip_prefix("env:") else {
        return Ok(false);
    };
    let current = get_user_env(name)?;
    if !entry.can_safely_restore(current.as_deref()) {
        return Ok(false);
    }
    match &entry.original_value {
        Some(orig) => {
            let status = silent_command("reg")
                .args([
                    "add",
                    USER_ENV_REG_PATH,
                    "/v",
                    name,
                    "/t",
                    "REG_SZ",
                    "/d",
                    orig,
                    "/f",
                ])
                .status()?;
            if !status.success() {
                anyhow::bail!("failed to restore user env {name}");
            }
        }
        None => {
            let _ = silent_command("reg")
                .args(["delete", USER_ENV_REG_PATH, "/v", name, "/f"])
                .status()?;
        }
    }
    broadcast_env_change();
    Ok(true)
}

#[cfg(not(windows))]
pub fn restore_user_env(_entry: &TakeoverEntry) -> Result<bool> {
    Ok(false)
}

#[cfg(windows)]
fn broadcast_env_change() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };
    let env_wide: Vec<u16> = "Environment\0".encode_utf16().collect();
    let mut result: usize = 0;
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            env_wide.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            1000,
            &mut result,
        );
    }
}

/// === npm (原生 CLI: npm config) ===
pub fn apply_npm_registry(mirror_url: &str) -> Result<TakeoverEntry> {
    let original = get_npm_registry()?;
    let status = silent_command("cmd")
        .args(["/C", "npm", "config", "set", "registry", mirror_url])
        .status()?;
    if !status.success() {
        anyhow::bail!("npm config set registry 失败（请确认已安装 npm）");
    }
    Ok(TakeoverEntry {
        key: "npm:registry".to_string(),
        original_value: original,
        applied_value: mirror_url.to_string(),
    })
}

pub fn restore_npm_registry(entry: &TakeoverEntry) -> Result<bool> {
    let current = get_npm_registry()?;
    if !entry.can_safely_restore(current.as_deref()) {
        return Ok(false);
    }
    match &entry.original_value {
        Some(orig) => {
            let _ = silent_command("cmd")
                .args(["/C", "npm", "config", "set", "registry", orig])
                .status()?;
        }
        None => {
            let _ = silent_command("cmd")
                .args(["/C", "npm", "config", "delete", "registry"])
                .status()?;
        }
    }
    Ok(true)
}

fn get_npm_registry() -> Result<Option<String>> {
    let out = silent_command("cmd")
        .args(["/C", "npm", "config", "get", "registry"])
        .output()?;
    if !out.status.success() {
        return Ok(None);
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if val.is_empty() || val == "undefined" {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}

/// === PyPI / pip (原生 CLI: pip config) ===
pub fn apply_pip_index(mirror_url: &str) -> Result<TakeoverEntry> {
    let original = get_pip_index()?;
    let status = silent_command("pip")
        .args(["config", "set", "global.index-url", mirror_url])
        .status()?;
    if !status.success() {
        anyhow::bail!("pip config set 失败（请确认已安装 pip）");
    }
    Ok(TakeoverEntry {
        key: "pip:global.index-url".to_string(),
        original_value: original,
        applied_value: mirror_url.to_string(),
    })
}

pub fn restore_pip_index(entry: &TakeoverEntry) -> Result<bool> {
    let current = get_pip_index()?;
    if !entry.can_safely_restore(current.as_deref()) {
        return Ok(false);
    }
    match &entry.original_value {
        Some(orig) => {
            let _ = silent_command("pip")
                .args(["config", "set", "global.index-url", orig])
                .status()?;
        }
        None => {
            let _ = silent_command("pip")
                .args(["config", "unset", "global.index-url"])
                .status()?;
        }
    }
    Ok(true)
}

fn get_pip_index() -> Result<Option<String>> {
    let out = silent_command("pip")
        .args(["config", "get", "global.index-url"])
        .output()?;
    if !out.status.success() {
        return Ok(None);
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if val.is_empty() {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}

/// === Go Proxy (原生 CLI: go env -w) ===
pub fn apply_goproxy(mirror_url: &str) -> Result<TakeoverEntry> {
    let original = get_goproxy()?;
    let applied = format!("{mirror_url},direct");
    let status = silent_command("go")
        .args(["env", "-w", &format!("GOPROXY={applied}")])
        .status()?;
    if !status.success() {
        anyhow::bail!("go env -w GOPROXY 失败（请确认已安装 Go）");
    }
    Ok(TakeoverEntry {
        key: "go:GOPROXY".to_string(),
        original_value: original,
        applied_value: applied,
    })
}

pub fn restore_goproxy(entry: &TakeoverEntry) -> Result<bool> {
    let current = get_goproxy()?;
    if !entry.can_safely_restore(current.as_deref()) {
        return Ok(false);
    }
    match &entry.original_value {
        Some(orig) => {
            let _ = silent_command("go")
                .args(["env", "-w", &format!("GOPROXY={orig}")])
                .status()?;
        }
        None => {
            let _ = silent_command("go").args(["env", "-u", "GOPROXY"]).status()?;
        }
    }
    Ok(true)
}

fn get_goproxy() -> Result<Option<String>> {
    let out = silent_command("go").args(["env", "GOPROXY"]).output()?;
    if !out.status.success() {
        return Ok(None);
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if val.is_empty() {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}
