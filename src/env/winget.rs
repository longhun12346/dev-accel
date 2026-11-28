use crate::env::state::TakeoverEntry;
use anyhow::Result;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// `winget` settings.json 默认路径
pub fn default_winget_settings_path() -> PathBuf {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    local_app_data
        .join("Packages")
        .join("Microsoft.DesktopAppInstaller_8wekyb3d8bbwe")
        .join("LocalState")
        .join("settings.json")
}

/// 剥离 JSONC 中的 `//` 行注释与 `/* ... */` 块注释（保留字符串字面量内的内容）
pub fn strip_jsonc_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;

    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }

        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }

        if c == '/' {
            match chars.peek() {
                Some('/') => {
                    chars.next();
                    for nc in chars.by_ref() {
                        if nc == '\n' {
                            out.push('\n');
                            break;
                        }
                    }
                    continue;
                }
                Some('*') => {
                    chars.next();
                    while let Some(nc) = chars.next() {
                        if nc == '*' && chars.peek() == Some(&'/') {
                            chars.next();
                            break;
                        }
                    }
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    out
}

/// 读取 winget 当前 `network.downloader` 值
pub fn get_winget_downloader(path: &Path) -> Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(path)?;
    let cleaned = strip_jsonc_comments(&raw);
    let val: Value = serde_json::from_str(&cleaned)?;
    Ok(val
        .get("network")
        .and_then(|n| n.get("downloader"))
        .and_then(|d| d.as_str())
        .map(ToOwned::to_owned))
}

/// 将 winget `network.downloader` 设为 `"wininet"`，返回可安全回滚的快照条目
pub fn apply_winget_wininet(path: &Path) -> Result<TakeoverEntry> {
    let original = get_winget_downloader(path)?;

    let mut root: Map<String, Value> = if path.exists() {
        let raw = std::fs::read_to_string(path)?;
        let cleaned = strip_jsonc_comments(&raw);
        serde_json::from_str::<Value>(&cleaned)?
            .as_object()
            .cloned()
            .unwrap_or_default()
    } else {
        let mut m = Map::new();
        m.insert(
            "$schema".to_string(),
            Value::String("https://aka.ms/winget-settings.schema.json".to_string()),
        );
        m
    };

    let network = root
        .entry("network".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(net_obj) = network.as_object_mut() {
        net_obj.insert("downloader".to_string(), Value::String("wininet".to_string()));
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(&Value::Object(root))?)?;

    Ok(TakeoverEntry {
        key: "winget:network.downloader".to_string(),
        original_value: original,
        applied_value: "wininet".to_string(),
    })
}

/// 安全还原 winget `network.downloader`（仅当当前值仍等于本程序写入值时才还原）
pub fn restore_winget_downloader(path: &Path, entry: &TakeoverEntry) -> Result<bool> {
    let current = get_winget_downloader(path)?;
    if !entry.can_safely_restore(current.as_deref()) {
        return Ok(false);
    }
    if !path.exists() {
        return Ok(false);
    }

    let raw = std::fs::read_to_string(path)?;
    let cleaned = strip_jsonc_comments(&raw);
    let mut root: Map<String, Value> = serde_json::from_str::<Value>(&cleaned)?
        .as_object()
        .cloned()
        .unwrap_or_default();

    if let Some(net_obj) = root.get_mut("network").and_then(|v| v.as_object_mut()) {
        match &entry.original_value {
            Some(orig) => {
                net_obj.insert("downloader".to_string(), Value::String(orig.clone()));
            }
            None => {
                net_obj.remove("downloader");
            }
        }
    }

    std::fs::write(path, serde_json::to_string_pretty(&Value::Object(root))?)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strip_jsonc_and_takeover_restore() {
        let jsonc = r#"{
            // comment line
            "$schema": "https://aka.ms/winget-settings.schema.json",
            /* block comment */
            "network": {
                "downloader": "do"
            }
        }"#;
        let tmp = std::env::temp_dir().join(format!("dev_accel_wg_{}.json", std::process::id()));
        std::fs::write(&tmp, jsonc).unwrap();

        assert_eq!(get_winget_downloader(&tmp).unwrap().as_deref(), Some("do"));

        let entry = apply_winget_wininet(&tmp).unwrap();
        assert_eq!(entry.original_value.as_deref(), Some("do"));
        assert_eq!(get_winget_downloader(&tmp).unwrap().as_deref(), Some("wininet"));

        assert!(restore_winget_downloader(&tmp, &entry).unwrap());
        assert_eq!(get_winget_downloader(&tmp).unwrap().as_deref(), Some("do"));

        let _ = std::fs::remove_file(&tmp);
    }
}
