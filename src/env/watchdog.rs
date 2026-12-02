use crate::env::git::{restore_git_config, restore_git_github_proxy, GIT_GITHUB_CA_KEY};
use crate::env::platform;
use crate::env::runtime::{
    default_app_data_dir, default_runtime_path, silent_command, RuntimeInfo,
};
use crate::env::state::{EnvStateSnapshot, TakeoverEntry};
use crate::env::user_env::{restore_goproxy, restore_npm_registry, restore_pip_index};
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::Stdio;
#[cfg(not(windows))]
use std::time::Duration;
use tracing::{info, warn};

/// 默认状态快照路径（位于用户本地应用数据目录）
pub fn default_state_path() -> PathBuf {
    default_app_data_dir().join("state.json")
}

/// 确保启动、离线还原与上一实例的看门狗不会同时处理同一快照。
pub fn lock_recovery(path: &Path) -> Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    Ok(lock)
}

/// 启动独立看门狗子进程，监控主进程存活并在异常崩溃时按 `state.json` 安全还原配置
pub fn spawn_watchdog(parent_pid: u32, state_path: &Path) -> Result<()> {
    let exe = std::env::current_exe()?;
    silent_command(&exe.to_string_lossy())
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

/// 看门狗主循环：Windows 下通过 Win32 `WaitForSingleObject` 零轮询阻塞等待目标 PID 退出（0% CPU），
/// 进程消失后若 `state.json` 仍存在则立即执行安全回滚。
pub fn run_watchdog_loop(target_pid: u32, state_path: &Path) -> Result<()> {
    info!(target_pid, path = %state_path.display(), "watchdog started (zero-polling)");
    wait_for_process_exit(target_pid);
    let _recovery_lock = lock_recovery(state_path)?;

    if let Some(mut snapshot) = EnvStateSnapshot::load_from(state_path)? {
        if snapshot.pid == target_pid {
            warn!(
                target_pid,
                "main process exited unexpectedly, restoring env snapshot"
            );
            restore_unattended(&mut snapshot, state_path)?;
        }
    }
    let runtime_path = default_runtime_path();
    if RuntimeInfo::load_from(&runtime_path)?.is_some_and(|rt| rt.pid == target_pid) {
        std::fs::remove_file(runtime_path)?;
    }
    Ok(())
}

#[cfg(windows)]
const PROCESS_SYNCHRONIZE: u32 = 0x0010_0000;

#[cfg(windows)]
fn wait_for_process_exit(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, INFINITE};
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !handle.is_null() {
            WaitForSingleObject(handle, INFINITE);
            CloseHandle(handle);
        }
    }
}

#[cfg(not(windows))]
fn wait_for_process_exit(pid: u32) {
    while is_process_alive(pid) {
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// 按快照安全还原所有接管项（仅还原当前值仍等于程序写入值的配置）
pub fn restore_snapshot(snapshot: &mut EnvStateSnapshot, path: &Path) -> Result<()> {
    snapshot.restore_selected(path, |_| true, restore_entry)
}
pub fn restore_unattended(snapshot: &mut EnvStateSnapshot, path: &Path) -> Result<()> {
    snapshot.restore_selected(
        path,
        |_| true,
        |entry| platform::restore_unattended(entry).unwrap_or_else(|| restore_tool_entry(entry)),
    )
}

pub(crate) fn restore_entry(entry: &TakeoverEntry) -> Result<bool> {
    if let Some(result) = platform::restore(entry) {
        return result;
    }
    restore_tool_entry(entry)
}
fn restore_tool_entry(entry: &TakeoverEntry) -> Result<bool> {
    match entry.key.as_str() {
        "git:http.https://github.com.proxy" => restore_git_github_proxy(entry),
        "git:http.https://github.com.sslCAInfo" => restore_git_config(entry, GIT_GITHUB_CA_KEY),
        "npm:registry" => restore_npm_registry(entry),
        "pip:global.index-url" => restore_pip_index(entry),
        "go:GOPROXY" => restore_goproxy(entry),
        k if k.starts_with("env:") => platform::restore_user_env(entry),
        k => anyhow::bail!("unknown takeover key {k}"),
    }
}

#[cfg(windows)]
pub fn is_process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let alive = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        alive
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn is_process_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(target_os = "macos")]
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // kill(pid, 0) checks existence without sending a signal; EPERM also means alive.
    unsafe {
        libc::kill(pid as i32, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}
