use crate::env::runtime::silent_command;
use crate::env::state::TakeoverEntry;
use anyhow::Result;

const GIT_GITHUB_PROXY_KEY: &str = "http.https://github.com.proxy";

/// 读取全局 git config 指定键的当前值
pub fn get_global_git_config(key: &str) -> Result<Option<String>> {
    let output = silent_command("git")
        .args(["config", "--global", "--get", key])
        .output()?;
    if output.status.success() {
        let val = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if val.is_empty() {
            Ok(None)
        } else {
            Ok(Some(val))
        }
    } else if output.status.code() == Some(1) && output.stderr.is_empty() {
        Ok(None)
    } else {
        anyhow::bail!("git config read failed ({})", output.status)
    }
}

/// 接管 `http.https://github.com.proxy`，并返回用于安全回滚的快照条目
pub fn apply_git_github_proxy(proxy_url: &str) -> Result<TakeoverEntry> {
    let original = get_global_git_config(GIT_GITHUB_PROXY_KEY)?;
    let status = silent_command("git")
        .args(["config", "--global", GIT_GITHUB_PROXY_KEY, proxy_url])
        .status()?;
    if !status.success() {
        anyhow::bail!("failed to set git config {GIT_GITHUB_PROXY_KEY}");
    }
    Ok(TakeoverEntry {
        key: format!("git:{GIT_GITHUB_PROXY_KEY}"),
        original_value: original,
        applied_value: proxy_url.to_string(),
    })
}

/// 安全还原 `http.https://github.com.proxy`（仅当当前值仍等于程序写入值时才还原）
pub fn restore_git_github_proxy(entry: &TakeoverEntry) -> Result<bool> {
    let current = get_global_git_config(GIT_GITHUB_PROXY_KEY)?;
    if !entry.can_safely_restore(current.as_deref()) {
        return Ok(false);
    }

    match &entry.original_value {
        Some(orig) => {
            let status = silent_command("git")
                .args(["config", "--global", GIT_GITHUB_PROXY_KEY, orig])
                .status()?;
            if !status.success() {
                anyhow::bail!("failed to restore git config {GIT_GITHUB_PROXY_KEY}");
            }
        }
        None => {
            let status = silent_command("git")
                .args(["config", "--global", "--unset", GIT_GITHUB_PROXY_KEY])
                .status()?;
            anyhow::ensure!(status.success(), "git config unset failed ({status})");
        }
    }
    Ok(true)
}
