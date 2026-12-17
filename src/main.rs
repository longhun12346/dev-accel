#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::Result;
use clap::{Parser, Subcommand};
use dev_accel::core::{
    builtins::default_nodes, model::Capability, probe::Prober, scheduler::Scheduler,
};
use dev_accel::env::config::{
    default_config_path, fetch_remote_mirrors, load_merged_nodes, UserConfig,
};
use dev_accel::env::doctor::run_doctor;
use dev_accel::env::runtime::{default_runtime_path, open_in_browser, RuntimeInfo};
use dev_accel::env::state::EnvStateSnapshot;
use dev_accel::env::watchdog::{
    default_state_path, lock_recovery, restore_snapshot, run_watchdog_loop_with_start,
    spawn_watchdog,
};
use dev_accel::gateway::server::GatewayServer;
use dev_accel::logging::init_logging;
use dev_accel::ui::tray::spawn_tray_thread;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

#[derive(Parser)]
#[command(name = "dev-accel", version, about = "开发者常驻型本地智能加速网关")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum ProbeFilter {
    All,
    Release,
    Raw,
    Git,
    Docker,
}

#[derive(Subcommand)]
enum Commands {
    /// 对内置候选池执行本机防假阳性探活与测速评分
    Probe {
        /// 仅探测指定能力（all / release / raw / git / docker）
        #[arg(long, default_value = "all")]
        cap: ProbeFilter,
    },
    /// 启动本地统一加速网关（CONNECT MITM、/ui、/pac、/v2/ Docker 网关、/gh/ GitHub 转发）
    Serve {
        /// 监听端口（仅绑定 127.0.0.1）
        #[arg(long, default_value_t = 18080)]
        port: u16,
        /// 禁用托盘或菜单栏图标（适合纯命令行/自动化测试）
        #[arg(long)]
        no_tray: bool,
        /// 静默常驻托盘启动，不自动打开浏览器（用于开机自启）
        #[arg(long)]
        silent: bool,
    },
    /// 运行本机环境体检（检查 Git / Docker / 遗留接管状态）
    Doctor,
    /// 打开正在运行的认证控制台，不将控制台 Token 输出到终端或日志
    Open,
    /// 按本地 state.json 安全还原遗留的系统/工具接管配置
    Restore,
    /// 独立看门狗子进程（内部使用，主进程异常退出时自动还原系统接管配置）
    #[command(hide = true)]
    Watchdog {
        #[arg(long)]
        pid: u32,
        #[arg(long)]
        state: Option<PathBuf>,
        #[arg(long)]
        pid_start: Option<u64>,
    },
}

fn main() -> Result<()> {
    // Release 无黑框模式下，若用户从命令行传入子命令（如 probe / doctor / restore），自动附加到父控制台输出
    #[cfg(all(windows, not(debug_assertions)))]
    if std::env::args().len() > 1 {
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(
                windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
            );
        }
    }

    let log_path = init_logging().ok();
    if let Some(ref p) = log_path {
        info!(pid = std::process::id(), log_file = %p.display(), "dev-accel started");
    }

    let cli = Cli::parse();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    #[cfg(target_os = "macos")]
    if matches!(
        &cli.command,
        None | Some(Commands::Serve { no_tray: false, .. })
    ) {
        return dev_accel::ui::macos::run(&runtime, run_cli(cli));
    }
    runtime.block_on(run_cli(cli))
}

async fn run_cli(cli: Cli) -> Result<()> {
    match cli.command {
        Some(Commands::Probe { cap }) => run_probe(cap).await?,
        Some(Commands::Serve {
            port,
            no_tray,
            silent,
        }) => run_serve(port, no_tray, silent).await?,
        Some(Commands::Doctor) => run_doctor()?,
        Some(Commands::Open) => {
            let info = RuntimeInfo::load_from(&default_runtime_path())?
                .ok_or_else(|| anyhow::anyhow!("网关尚未运行，请先启动 dev-accel serve"))?;
            anyhow::ensure!(
                info.is_running().await?,
                "网关已停止，请先启动 dev-accel serve"
            );
            open::that_detached(&info.ui_url)
                .map_err(|_| anyhow::anyhow!("无法打开系统默认浏览器，请检查桌面会话"))?;
            println!("已请求打开本地控制台");
        }
        Some(Commands::Restore) => {
            let path = default_state_path();
            let _recovery_lock = lock_recovery(&path)?;
            match EnvStateSnapshot::load_from(&path)? {
                Some(mut snap) => {
                    anyhow::ensure!(
                        !dev_accel::env::watchdog::is_process_alive_with_start(
                            snap.pid,
                            snap.pid_start
                        ),
                        "网关仍在运行，请从面板还原配置"
                    );
                    restore_snapshot(&mut snap, &path)?;
                    println!("已按 {} 执行安全还原并清理快照。", path.display());
                }
                None => println!("未发现遗留状态快照 ({})，无需还原。", path.display()),
            }
        }
        Some(Commands::Watchdog {
            pid,
            state,
            pid_start,
        }) => {
            let path = state.unwrap_or_else(default_state_path);
            run_watchdog_loop_with_start(pid, pid_start, &path)?;
        }
        None => {
            // 无参数双击运行：直接启动常驻本地网关与系统托盘
            run_serve(18080, false, false).await?;
        }
    }
    Ok(())
}

async fn run_serve(port: u16, no_tray: bool, silent: bool) -> Result<()> {
    // 1. 单实例检测：若已有存活实例，直接唤起其 Web 面板并退出
    let state_path = default_state_path();
    let runtime_path = default_runtime_path();
    let _instance_guard = dev_accel::env::runtime::try_lock_instance()?;
    if _instance_guard.is_none() {
        if let Some(info) = RuntimeInfo::load_from(&runtime_path)? {
            if info.is_running().await? {
                if !silent && !no_tray {
                    open_in_browser(&info.ui_url);
                }
                println!("dev-accel 已在运行 (pid={})", info.pid);
                return Ok(());
            }
        }
        anyhow::bail!("现有实例仍持有运行锁，可能正在启动或退出，请稍后重试");
    }
    let recovery_lock = lock_recovery(&state_path)?;
    if let Ok(Some(rt)) = RuntimeInfo::load_from(&runtime_path) {
        if rt.pid != std::process::id() && rt.is_running().await? {
            println!("dev-accel 已在运行 (pid={})，正在打开控制台", rt.pid);
            if !silent && !no_tray {
                open_in_browser(&rt.ui_url);
            }
            return Ok(());
        }
    }

    // 2. 启动前清理异常断电遗留的旧状态快照
    if let Some(mut stale) = EnvStateSnapshot::load_from(&state_path)? {
        anyhow::ensure!(
            !dev_accel::env::watchdog::is_process_alive_with_start(stale.pid, stale.pid_start),
            "现有网关仍持有配置快照"
        );
        warn!(
            stale_pid = stale.pid,
            "found stale state snapshot, restoring"
        );
        dev_accel::env::watchdog::restore_unattended(&mut stale, &state_path)
            .map_err(|e| anyhow::anyhow!("{e}。请在登录会话运行 dev-accel restore 后重试。"))?;
    }

    // GitHub 直连选路：配置只在启动时读一次，改动需重启生效
    let ip_router = dev_accel::core::github_ip::IpRouter::new(
        UserConfig::load_or_default(&default_config_path()).github_ip_routing,
    );
    // 启动就先量一轮：面板一打开就能看到可用 IP，第一个请求不必现场等选路。
    // `off` 模式由 `prewarm` 内部直接跳过，不会产生任何探测流量。
    ip_router.prewarm();
    let prober = Prober::new_with_router(Duration::from_secs(8), Some(ip_router))?;
    let nodes = load_merged_nodes(default_nodes());
    let scheduler = Arc::new(Scheduler::new(nodes, prober));

    // Reserve the endpoint before publishing a dashboard URL or changing PAC.
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    let port = listener.local_addr()?.port();
    let server = Arc::new(GatewayServer::new(Arc::clone(&scheduler), port)?);
    let token = server.api_token().to_string();
    let ui_url = format!("http://127.0.0.1:{port}/ui?token={token}");

    // 3. 写入 runtime.json 并拉起独立看门狗子进程
    let pid = std::process::id();
    RuntimeInfo {
        pid,
        port,
        ui_url: ui_url.clone(),
        pid_start: dev_accel::env::watchdog::process_start_time(pid),
        instance_id: Some(server.instance_id()),
    }
    .save_to(&runtime_path)?;
    spawn_watchdog(pid, &state_path)?;
    drop(recovery_lock);

    // 4. 自动按上次保存的偏好恢复开启加速项（已装根证书时）
    server.env_manager().apply_saved_preferences().await;

    // 5. 后台异步执行首轮全生态测速 + 可选远程清单自举刷新 + 每 20 分钟低频定时重测
    let bg_scheduler = Arc::clone(&scheduler);
    let bg_env_manager = server.env_manager();
    tokio::spawn(async move {
        bg_scheduler.probe_all(8).await;
        bg_env_manager
            .apply_saved_ecosystems(&bg_scheduler.ecosystem_snapshot().await)
            .await;

        // 若用户配置了远程 mirrors.json 清单地址，通过自身可用加速源尝试自举拉取并热更新
        let cfg = UserConfig::load_or_default(&default_config_path());
        if let Some(remote_url) = cfg.remote_mirrors_url.filter(|s| !s.trim().is_empty()) {
            let fallbacks: Vec<String> = bg_scheduler
                .select_candidates(Capability::GithubRaw, 3)
                .await
                .into_iter()
                .map(|r| r.node.base_url)
                .collect();
            if fetch_remote_mirrors(&remote_url, &fallbacks).await.is_ok() {
                let merged = load_merged_nodes(default_nodes());
                bg_scheduler.replace_nodes(merged).await;
                bg_scheduler.probe_all(8).await;
            }
        }

        let mut interval = tokio::time::interval(Duration::from_secs(20 * 60));
        interval.tick().await;
        loop {
            interval.tick().await;
            bg_scheduler.probe_all(8).await;
        }
    });

    if !no_tray {
        spawn_tray_thread(
            ui_url.clone(),
            port,
            Arc::clone(&scheduler),
            server.env_manager(),
            tokio::runtime::Handle::current(),
        );
        if !silent {
            open_in_browser(&ui_url);
        }
    }

    println!("\ndev-accel 本地网关已启动: http://127.0.0.1:{port}");
    // stdout/stderr may be captured by a service manager or shell redirection.
    // Keep the authenticated URL only in the private runtime file and browser.
    println!("  - Web 管理面板:   http://127.0.0.1:{port}/ui");
    println!("  - 打开认证控制台: dev-accel open（Token 不输出到终端或日志）");
    println!("  - PAC 脚本:       http://127.0.0.1:{port}/pac");
    println!("  - Docker 网关:    http://127.0.0.1:{port}/v2/");
    println!("  - GitHub 转发:    http://127.0.0.1:{port}/gh/https://github.com/...");

    // 4. 优雅退出监听（Ctrl+C 时主动还原快照并清理 runtime.json）
    let env_mgr = server.env_manager();
    let runtime_path_for_exit = runtime_path.clone();
    tokio::select! {
        res = server.run_on(listener) => {
            let _ = std::fs::remove_file(&runtime_path_for_exit);
            res
        }
        _ = shutdown_signal() => {
            println!("\n收到退出信号，正在安全还原系统接管配置...");
            let result = env_mgr.restore_on_exit().await;
            let _ = std::fs::remove_file(&runtime_path_for_exit);
            result
        }
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let terminate = async {
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(mut signal) => {
                    signal.recv().await;
                }
                Err(_) => std::future::pending().await,
            }
        };
        #[cfg(target_os = "macos")]
        let terminate = async {
            tokio::select! {
                _ = terminate => {},
                _ = dev_accel::ui::macos::shutdown_requested() => {},
            }
        };
        #[cfg(target_os = "linux")]
        let terminate = async {
            tokio::select! {
                _ = terminate => {},
                _ = dev_accel::ui::linux::shutdown_requested() => {},
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate => {},
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

async fn run_probe(cap_filter: ProbeFilter) -> Result<()> {
    let caps = match cap_filter {
        ProbeFilter::Release => vec![Capability::GithubRelease],
        ProbeFilter::Raw => vec![Capability::GithubRaw],
        ProbeFilter::Git => vec![Capability::GitClone],
        ProbeFilter::Docker => vec![Capability::DockerRegistry],
        ProbeFilter::All => vec![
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
