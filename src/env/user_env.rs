use crate::env::runtime::silent_command;
use crate::env::state::{EnvStateSnapshot, TakeoverEntry};
use anyhow::Result;

#[cfg(windows)]
const USER_ENV_SUBKEY: &str = "Environment";

/// 读取当前用户环境变量（`HKCU\Environment`，使用 `winreg` 原生 API）
#[cfg(windows)]
pub fn get_user_env(name: &str) -> Result<Option<String>> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = match hkcu.open_subkey(USER_ENV_SUBKEY) {
        Ok(key) => key,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let val: String = match key.get_value(name) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let trimmed = val.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

#[cfg(not(windows))]
pub fn get_user_env(name: &str) -> Result<Option<String>> {
    crate::env::platform::get_user_env(name)
}

/// 写入当前用户环境变量并广播 `WM_SETTINGCHANGE`
#[cfg(windows)]
pub fn apply_user_env(name: &str, value: &str) -> Result<TakeoverEntry> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let original = get_user_env(name)?;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu.create_subkey(USER_ENV_SUBKEY)?;
    key.set_value(name, &value)?;
    broadcast_env_change();
    Ok(TakeoverEntry {
        key: format!("env:{name}"),
        original_value: original,
        applied_value: value.to_string(),
    })
}

#[cfg(not(windows))]
pub fn apply_user_env(name: &str, value: &str) -> Result<TakeoverEntry> {
    crate::env::platform::apply_user_env(name, value)
}

/// 安全还原当前用户环境变量
#[cfg(windows)]
pub fn restore_user_env(entry: &TakeoverEntry) -> Result<bool> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};
    use winreg::RegKey;

    let Some(name) = entry.key.strip_prefix("env:") else {
        return Ok(false);
    };
    let current = get_user_env(name)?;
    if !entry.can_safely_restore(current.as_deref()) {
        return Ok(false);
    }
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu.open_subkey_with_flags(USER_ENV_SUBKEY, KEY_WRITE)?;
    match &entry.original_value {
        Some(orig) => key.set_value(name, orig)?,
        None => {
            key.delete_value(name)?;
        }
    }
    broadcast_env_change();
    Ok(true)
}

#[cfg(not(windows))]
pub fn restore_user_env(entry: &TakeoverEntry) -> Result<bool> {
    crate::env::platform::restore_user_env(entry)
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

fn npm_command() -> std::process::Command {
    #[cfg(windows)]
    {
        let mut cmd = silent_command("cmd");
        cmd.args(["/C", "npm"]);
        cmd
    }
    #[cfg(not(windows))]
    {
        silent_command("npm")
    }
}

/// === npm (原生 CLI: npm config) ===
pub fn apply_npm_registry(mirror_url: &str) -> Result<TakeoverEntry> {
    let original = get_npm_registry()?;
    let status = npm_command()
        .args(["config", "set", "registry", mirror_url])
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
    let status = match &entry.original_value {
        Some(orig) => npm_command()
            .args(["config", "set", "registry", orig])
            .status()?,
        None => npm_command()
            .args(["config", "delete", "registry"])
            .status()?,
    };
    anyhow::ensure!(status.success(), "npm 配置还原失败 ({status})");
    Ok(true)
}

fn get_npm_registry() -> Result<Option<String>> {
    let out = npm_command().args(["config", "get", "registry"]).output()?;
    if !out.status.success() {
        anyhow::bail!("npm 配置读取失败 ({})", out.status);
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
    let status = match &entry.original_value {
        Some(orig) => silent_command("pip")
            .args(["config", "set", "global.index-url", orig])
            .status()?,
        None => silent_command("pip")
            .args(["config", "unset", "global.index-url"])
            .status()?,
    };
    anyhow::ensure!(status.success(), "pip 配置还原失败 ({status})");
    Ok(true)
}

fn get_pip_index() -> Result<Option<String>> {
    let out = silent_command("pip")
        .args(["config", "get", "global.index-url"])
        .output()?;
    if !out.status.success() {
        if String::from_utf8_lossy(&out.stderr)
            .lines()
            .any(|line| line.trim() == "ERROR: No such key - global.index-url")
        {
            return Ok(None);
        }
        anyhow::bail!("pip 配置读取失败 ({})", out.status);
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
    let status = match &entry.original_value {
        Some(orig) => silent_command("go")
            .args(["env", "-w", &format!("GOPROXY={orig}")])
            .status()?,
        None => silent_command("go")
            .args(["env", "-u", "GOPROXY"])
            .status()?,
    };
    anyhow::ensure!(status.success(), "go 配置还原失败 ({status})");
    Ok(true)
}

fn get_goproxy() -> Result<Option<String>> {
    let out = silent_command("go").args(["env", "GOPROXY"]).output()?;
    if !out.status.success() {
        anyhow::bail!("go 配置读取失败 ({})", out.status);
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if val.is_empty() {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}

pub(super) fn takeover_tool(snapshot: &mut EnvStateSnapshot, key: &str, value: &str) -> Result<()> {
    if snapshot.entries.iter().any(|entry| entry.key == key) {
        return Ok(());
    }
    let (original, applied) = match key {
        "npm:registry" => (get_npm_registry()?, value.to_owned()),
        "pip:global.index-url" => (get_pip_index()?, value.to_owned()),
        "go:GOPROXY" => (get_goproxy()?, format!("{value},direct")),
        _ => anyhow::bail!("unsupported tool key"),
    };
    snapshot.takeover(
        &crate::env::watchdog::default_state_path(),
        TakeoverEntry {
            key: key.into(),
            original_value: original,
            applied_value: applied,
        },
        || match key {
            "npm:registry" => apply_npm_registry(value).map(|_| ()),
            "pip:global.index-url" => apply_pip_index(value).map(|_| ()),
            "go:GOPROXY" => apply_goproxy(value).map(|_| ()),
            _ => unreachable!(),
        },
        crate::env::watchdog::restore_entry,
    )
}
