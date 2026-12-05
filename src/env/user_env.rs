use crate::env::state::TakeoverEntry;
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
        target: None,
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

pub(super) use super::tool_config::takeover_tool;
pub use super::tool_config::{
    apply_goproxy, apply_npm_registry, apply_pip_index, restore_goproxy, restore_npm_registry,
    restore_pip_index,
};
