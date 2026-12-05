use crate::env::git::get_global_git_config;
use crate::env::platform::{
    self, global_proxy_enabled as is_global_proxy_enabled,
    is_ca_installed as is_user_root_ca_installed, proxy_url as get_pac_url,
};
use crate::env::state::EnvStateSnapshot;
use crate::env::watchdog::default_state_path;
use crate::logging::default_log_path;
use anyhow::Result;
use std::process::Command;

/// 执行本机环境体检（`dev-accel doctor`），检查 Git / Docker / 遗留接管状态等
pub fn run_doctor() -> Result<()> {
    println!("=== dev-accel 本机环境体检 ===\n");

    // 1. Git 检查
    match Command::new("git").arg("--version").output() {
        Ok(o) if o.status.success() => {
            let ver = String::from_utf8_lossy(&o.stdout).trim().to_string();
            println!("[OK]   Git 已安装: {ver}");
            let ssl_backend = get_global_git_config("http.sslbackend")?
                .unwrap_or_else(|| "Git 默认 TLS 后端".into());
            let gh_proxy = get_global_git_config("http.https://github.com.proxy")?
                .unwrap_or_else(|| "<未设置>".into());
            let gh_proxy = crate::gateway::traffic::redact_target(&gh_proxy);
            println!("       - http.sslbackend:              {ssl_backend}");
            println!("       - http.https://github.com.proxy: {gh_proxy}");
        }
        _ => println!("[WARN] 未检测到 Git，Git Clone 加速不可用"),
    }

    // 2. Docker 检查
    match Command::new("docker").arg("--version").output() {
        Ok(o) if o.status.success() => {
            let ver = String::from_utf8_lossy(&o.stdout).trim().to_string();
            println!("[OK]   Docker 已安装: {ver}");
        }
        _ => println!("[INFO] 未检测到 Docker CLI（本地 /v2/ 网关仍可独立启动供单测或远程调用）"),
    }

    // 3. winget / WinINET / 根证书检查
    println!("[INFO] 平台: {}", platform::capabilities().os);
    if platform::capabilities().winget {
        println!("[INFO] winget downloader: {}", platform::winget_status());
    }
    println!("[INFO] {}", platform::capabilities().env_hint);

    let pac = get_pac_url()
        .ok()
        .flatten()
        .unwrap_or_else(|| "<未设置>".into());
    let pac = crate::gateway::traffic::redact_target(&pac);
    println!("[INFO] 系统 PAC:     {pac}");
    if is_global_proxy_enabled() {
        println!("[WARN] 检测到系统已开启其他代理，请注意与 PAC 冲突");
    }
    println!(
        "[INFO] 受限本地根证书信任状态:    {}",
        if is_user_root_ca_installed() {
            "已信任"
        } else {
            "未安装"
        }
    );
    println!(
        "[INFO] 运行日志文件路径:          {}",
        default_log_path().display()
    );

    // 4. 检查是否存在异常退出遗留的接管状态快照
    let state_path = default_state_path();
    match EnvStateSnapshot::load_from(&state_path)? {
        Some(snap) => {
            println!(
                "[WARN] 检测到未清理的接管状态快照: {} (pid={}, entries={})",
                state_path.display(),
                snap.pid,
                snap.entries.len()
            );
            println!("       提示: 若 dev-accel 未在运行，可执行 `dev-accel restore` 安全还原。");
        }
        None => {
            println!("[OK]   无遗留的异常接管状态快照 ({})", state_path.display());
        }
    }

    println!("\n体检完成。");
    Ok(())
}
