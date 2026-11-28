use anyhow::Result;
use clap::{Parser, Subcommand};
use dev_accel::core::{
    builtins::default_nodes,
    model::Capability,
    probe::Prober,
    scheduler::Scheduler,
};
use dev_accel::env::doctor::run_doctor;
use dev_accel::env::runtime::{default_runtime_path, open_in_browser, RuntimeInfo};
use dev_accel::env::state::EnvStateSnapshot;
use dev_accel::env::watchdog::{
    default_state_path, is_process_alive, restore_snapshot, run_watchdog_loop, spawn_watchdog,
};
use dev_accel::env::wininet::is_user_root_ca_installed;
use dev_accel::gateway::server::GatewayServer;
use dev_accel::logging::init_logging;
use dev_accel::ui::tray::spawn_tray_thread;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

#[derive(Parser)]
#[command(name = "dev-accel", version, about = "面向 Windows 开发者的常驻型本地智能加速网关")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// 对内置候选池执行本机防假阳性探活与测速评分
    Probe {
        /// 仅探测指定能力（all / release / raw / git / docker）
        #[arg(long, default_value = "all")]
        cap: String,
    },
    /// 启动本地统一加速网关（CONNECT MITM、/ui、/pac、/v2/ Docker 网关、/gh/ GitHub 转发）
    Serve {
        /// 监听端口（仅绑定 127.0.0.1）
        #[arg(long, default_value_t = 18080)]
        port: u16,
        /// 禁用 Windows 系统托盘图标（适合纯命令行/自动化测试）
        #[arg(long)]
        no_tray: bool,
    },
    /// 运行本机环境体检（检查 Git / Docker / 遗留接管状态）
    Doctor,
    /// 按本地 state.json 安全还原遗留的系统/工具接管配置
    Restore,
    /// 独立看门狗子进程（内部使用，主进程异常退出时自动还原系统接管配置）
    #[command(hide = true)]
    Watchdog {
        #[arg(long)]
        pid: u32,
        #[arg(long)]
        state: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let log_path = init_logging().ok();
    if let Some(ref p) = log_path {
        info!(pid = std::process::id(), log_file = %p.display(), "dev-accel started");
    }

    let cli = Cli::parse();
    match cli.command {
        Some(Commands::Probe { cap }) => run_probe(&cap).await?,
        Some(Commands::Serve { port, no_tray }) => run_serve(port, no_tray).await?,
        Some(Commands::Doctor) => run_doctor()?,
        Some(Commands::Restore) => {
            let path = default_state_path();
            match EnvStateSnapshot::load_from(&path)? {
                Some(snap) => {
                    restore_snapshot(&snap);
                    let _ = std::fs::remove_file(&path);
                    println!("已按 {} 执行安全还原并清理快照。", path.display());
                }
                None => println!("未发现遗留状态快照 ({})，无需还原。", path.display()),
            }
        }
        Some(Commands::Watchdog { pid, state }) => {
            let path = state.unwrap_or_else(default_state_path);
            run_watchdog_loop(pid, &path)?;
        }
        None => {
            // 无参数双击运行：直接启动常驻本地网关与系统托盘
            run_serve(18080, false).await?;
        }
    }
    Ok(())
}

async fn run_serve(port: u16, no_tray: bool) -> Result<()> {
    // 1. 单实例检测：若已有存活实例，直接唤起其 Web 面板并退出
    let runtime_path = default_runtime_path();
    if let Ok(Some(rt)) = RuntimeInfo::load_from(&runtime_path) {
        if rt.pid != std::process::id() && is_process_alive(rt.pid) {
            println!("dev-accel 已在运行 (pid={})，正在打开控制台: {}", rt.pid, rt.ui_url);
            open_in_browser(&rt.ui_url);
            return Ok(());
        }
    }

    // 2. 启动前清理异常断电遗留的旧状态快照
    let state_path = default_state_path();
    if let Ok(Some(stale)) = EnvStateSnapshot::load_from(&state_path) {
        if !is_process_alive(stale.pid) {
            warn!(stale_pid = stale.pid, "found stale state snapshot, restoring");
            restore_snapshot(&stale);
            let _ = std::fs::remove_file(&state_path);
        }
    }

    let prober = Prober::new(Duration::from_secs(8))?;
    let scheduler = Arc::new(Scheduler::new(default_nodes(), prober));

    println!("正在执行启动期并发探活...");
    match scheduler.probe_direct_github().await {
        Some(ms) if scheduler.should_prefer_direct_github().await => {
            println!("  [DIRECT] github-direct    -> {ms}ms（直连达标，自动直连优先）");
        }
        Some(ms) => {
            println!("  [DIRECT] github-direct    -> {ms}ms（偏慢，启用加速节点）");
        }
        None => {
            println!("  [DIRECT] github-direct    -> 不可达/超时（启用加速节点）");
        }
    }
    for cap in [
        Capability::GithubRelease,
        Capability::GithubRaw,
        Capability::GitClone,
        Capability::DockerRegistry,
    ] {
        let _ = scheduler.probe_capability(cap, 8).await;
        let top = scheduler.select_candidates(cap, 1).await;
        if let Some(best) = top.first() {
            println!(
                "  [READY] {:<16} -> {} ({}ms)",
                cap.as_str(),
                best.node.id,
                best.health.latency_ms
            );
        } else {
            println!("  [WARN]  {:<16} -> 暂无可用镜像节点，将回退直连", cap.as_str());
        }
    }

    // 启动后在后台异步探测 npm / PyPI / Cargo / Go / HF / Rustup 镜像源，不阻塞网关启动
    let eco_scheduler = Arc::clone(&scheduler);
    tokio::spawn(async move {
        let _ = eco_scheduler.probe_ecosystems().await;
    });

    // 常驻期低频后台定时探活（每 20 分钟自动重测一次，应对网络切换与节点老化）
    let bg_scheduler = Arc::clone(&scheduler);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(20 * 60));
        interval.tick().await; // 跳过启动期首次立即触发
        loop {
            interval.tick().await;
            bg_scheduler.probe_all(8).await;
        }
    });

    let server = Arc::new(GatewayServer::new(scheduler, port)?);
    let token = server.api_token().to_string();
    let ui_url = format!("http://127.0.0.1:{port}/ui?token={token}");

    // 3. 写入 runtime.json 并拉起独立看门狗子进程
    let pid = std::process::id();
    let _ = RuntimeInfo {
        pid,
        port,
        ui_url: ui_url.clone(),
    }
    .save_to(&runtime_path);
    let _ = spawn_watchdog(pid, &state_path);

    if !no_tray {
        spawn_tray_thread(ui_url.clone());
        // 首次启动（未安装受限根证书）时自动打开 Web 控制台引导；后续日常启动静默常驻托盘
        if !is_user_root_ca_installed() {
            open_in_browser(&ui_url);
        }
    }

    println!("\ndev-accel 本地网关已启动: http://127.0.0.1:{port}");
    println!("  - Web 管理面板:   {ui_url}");
    println!("  - PAC 脚本:       http://127.0.0.1:{port}/pac");
    println!("  - Docker 网关:    http://127.0.0.1:{port}/v2/");
    println!("  - GitHub 转发:    http://127.0.0.1:{port}/gh/https://github.com/...");

    // 4. 优雅退出监听（Ctrl+C 时主动还原快照并清理 runtime.json）
    let state_path_for_exit = state_path.clone();
    let runtime_path_for_exit = runtime_path.clone();
    tokio::select! {
        res = server.run() => {
            let _ = std::fs::remove_file(&runtime_path_for_exit);
            res
        }
        _ = tokio::signal::ctrl_c() => {
            println!("\n收到退出信号，正在安全还原系统接管配置...");
            if let Ok(Some(snap)) = EnvStateSnapshot::load_from(&state_path_for_exit) {
                restore_snapshot(&snap);
                let _ = std::fs::remove_file(&state_path_for_exit);
            }
            let _ = std::fs::remove_file(&runtime_path_for_exit);
            Ok(())
        }
    }
}

async fn run_probe(cap_filter: &str) -> Result<()> {
    let caps = match cap_filter {
        "release" => vec![Capability::GithubRelease],
        "raw" => vec![Capability::GithubRaw],
        "git" => vec![Capability::GitClone],
        "docker" => vec![Capability::DockerRegistry],
        _ => vec![
            Capability::GithubRelease,
            Capability::GithubRaw,
            Capability::GitClone,
            Capability::DockerRegistry,
        ],
    };

    let prober = Prober::new(Duration::from_secs(8))?;
    let scheduler = Scheduler::new(default_nodes(), prober);

    for cap in caps {
        println!("\n=== 正在探测能力: {} ===", cap.as_str());
        let outcomes = scheduler.probe_capability(cap, 8).await;
        for o in &outcomes {
            if o.ok {
                let extra = o
                    .throughput_bps
                    .map(|b| format!(" ({:.1} KB/s)", b as f64 / 1024.0))
                    .unwrap_or_default();
                println!("  [OK]   {:<24} {:>5}ms{}", o.node_id, o.latency_ms, extra);
            } else {
                println!(
                    "  [FAIL] {:<24} {:>5}ms  ({})",
                    o.node_id,
                    o.latency_ms,
                    o.reason.as_deref().unwrap_or("unknown")
                );
            }
        }

        let top = scheduler.select_candidates(cap, 3).await;
        println!("  -> 优选 Top 3（已按分组分散容灾）:");
        for (idx, item) in top.iter().enumerate() {
            println!(
                "     #{}: {} [group={}, score={:.1}, {}ms]",
                idx + 1,
                item.node.id,
                item.node.group,
                item.health.score,
                item.health.latency_ms
            );
        }
    }
    Ok(())
}
