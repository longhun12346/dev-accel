use crate::env::git::restore_git_github_proxy;
use crate::env::runtime::{default_app_data_dir, default_runtime_path};
use crate::env::state::EnvStateSnapshot;
use crate::env::winget::{default_winget_settings_path, restore_winget_downloader};
use crate::env::wininet::restore_pac_url;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use tracing::{info, warn};

/// 默认状态快照路径（位于用户本地应用数据目录）
pub fn default_state_path() -> PathBuf {
    default_app_data_dir().join("state.json")
}

/// 启动独立看门狗子进程，监控主进程存活并在异常崩溃时按 `state.json` 安全还原配置
pub fn spawn_watchdog(parent_pid: u32, state_path: &Path) -> Result<()> {
    let exe = std::env::current_exe()?;
    Command::new(exe)
        .args([
            "watchdog",
            "--pid",
            &parent_pid.to_string(),
            "--state",
            &state_path.to_string_lossy(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// 看门狗主循环：轮询监控目标 PID，进程消失后若 `state.json` 仍存在则执行安全回滚
pub fn run_watchdog_loop(target_pid: u32, state_path: &Path) -> Result<()> {
    info!(target_pid, path = %state_path.display(), "watchdog started");
    loop {
        if !is_process_alive(target_pid) {
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }

    if let Some(snapshot) = EnvStateSnapshot::load_from(state_path)? {
        if snapshot.pid == target_pid {
            warn!(target_pid, "main process exited unexpectedly, restoring env snapshot");
            restore_snapshot(&snapshot);
            let _ = std::fs::remove_file(state_path);
        }
    }
    let _ = std::fs::remove_file(default_runtime_path());
    Ok(())
}

/// 按快照安全还原所有接管项（仅还原当前值仍等于程序写入值的配置）
pub fn restore_snapshot(snapshot: &EnvStateSnapshot) {
    let wg_path = default_winget_settings_path();
    for entry in &snapshot.entries {
        let res = match entry.key.as_str() {
            "git:http.https://github.com.proxy" => restore_git_github_proxy(entry),
            "wininet:AutoConfigURL" => restore_pac_url(entry),
            "winget:network.downloader" => restore_winget_downloader(&wg_path, entry),
            _ => continue,
        };
        match res {
            Ok(true) => info!(key = %entry.key, "restored takeover entry"),
            Ok(false) => info!(key = %entry.key, "skipped restore (modified by user)"),
            Err(e) => warn!(key = %entry.key, error = %e, "failed to restore entry"),
        }
    }
}

#[cfg(windows)]
pub fn is_process_alive(pid: u32) -> bool {
    // 使用 tasklist 精准过滤 PID，避免引入额外 Win32 FFI 依赖
    let filter = format!("PID eq {pid}");
    Command::new("tasklist")
        .args(["/FI", &filter, "/NH"])
        .output()
        .map(|o| {
            let out = String::from_utf8_lossy(&o.stdout);
            out.contains(&pid.to_string())
        })
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn is_process_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}
