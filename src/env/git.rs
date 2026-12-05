use crate::env::runtime::silent_command;
use crate::env::state::{EnvStateSnapshot, TakeoverEntry};
use anyhow::Result;
use std::path::Path;

pub const GIT_GITHUB_PROXY_KEY: &str = "http.https://github.com.proxy";
pub const GIT_GITHUB_CA_KEY: &str = "http.https://github.com.sslCAInfo";

/// 读取全局 git config 指定键的当前值
pub fn get_global_git_config(key: &str) -> Result<Option<String>> {
    let output = silent_command("git")
        .args(["config", "--global", "--null", "--get", key])
        .output()?;
    if output.status.success() {
        let raw = output
            .stdout
            .strip_suffix(&[0])
            .ok_or_else(|| anyhow::anyhow!("invalid git config output"))?;
        Ok(Some(std::str::from_utf8(raw)?.to_owned()))
    } else if output.status.code() == Some(1) && output.stderr.is_empty() {
        Ok(None)
    } else {
        anyhow::bail!("git config read failed ({})", output.status)
    }
}

/// 接管 `http.https://github.com.proxy`，并返回用于安全回滚的快照条目
pub fn apply_git_github_proxy(proxy_url: &str) -> Result<TakeoverEntry> {
    apply_git_config(GIT_GITHUB_PROXY_KEY, proxy_url)
}

pub fn apply_git_config(key: &str, value: &str) -> Result<TakeoverEntry> {
    let original = get_global_git_config(key)?;
    set_config(key, value)?;
    Ok(TakeoverEntry {
        key: format!("git:{key}"),
        original_value: original,
        target: None,
        applied_value: value.to_string(),
    })
}

fn set_config(key: &str, value: &str) -> Result<()> {
    let status = silent_command("git")
        .args(["config", "--global", key, value])
        .status()?;
    anyhow::ensure!(status.success(), "failed to set git config {key}");
    Ok(())
}

pub(super) fn takeover(
    snapshot: &mut EnvStateSnapshot,
    path: &Path,
    settings: &[(&str, &str)],
) -> Result<()> {
    let mut pending = Vec::new();
    for &(key, value) in settings {
        let id = format!("git:{key}");
        if !snapshot.entries.iter().any(|entry| entry.key == id) {
            pending.push((
                key,
                TakeoverEntry {
                    key: id,
                    original_value: get_global_git_config(key)?,
                    target: None,
                    applied_value: value.into(),
                },
            ));
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    // Journal every original before the first external write.
    let start = snapshot.entries.len();
    snapshot
        .entries
        .extend(pending.iter().map(|(_, entry)| entry.clone()));
    if let Err(error) = snapshot.persist(path) {
        snapshot.entries.truncate(start);
        return Err(error);
    }
    for (key, entry) in &pending {
        if let Err(error) = set_config(key, &entry.applied_value) {
            snapshot.restore_selected(
                path,
                |id| pending.iter().any(|(_, v)| v.key == id),
                |v| {
                    let (key, _) = pending
                        .iter()
                        .find(|(_, item)| item.key == v.key)
                        .expect("selected entry");
                    restore_git_config(v, key)
                },
            )?;
            return Err(error);
        }
    }
    Ok(())
}

/// 安全还原 `http.https://github.com.proxy`（仅当当前值仍等于程序写入值时才还原）
pub fn restore_git_github_proxy(entry: &TakeoverEntry) -> Result<bool> {
    restore_git_config(entry, GIT_GITHUB_PROXY_KEY)
}

pub fn restore_git_config(entry: &TakeoverEntry, key: &str) -> Result<bool> {
    let current = get_global_git_config(key)?;
    if !entry.can_safely_restore(current.as_deref()) {
        return Ok(false);
    }

    match &entry.original_value {
        Some(orig) => {
            let status = silent_command("git")
                .args(["config", "--global", key, orig])
                .status()?;
            if !status.success() {
                anyhow::bail!("failed to restore git config {key}");
            }
        }
        None => {
            let status = silent_command("git")
                .args(["config", "--global", "--unset", key])
                .status()?;
            anyhow::ensure!(status.success(), "git config unset {key} failed ({status})");
        }
    }
    Ok(true)
}
