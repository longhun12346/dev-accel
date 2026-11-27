use anyhow::Result;
use clap::{Parser, Subcommand};
use dev_accel::core::{
    builtins::default_nodes,
    model::Capability,
    probe::Prober,
    scheduler::Scheduler,
};
use dev_accel::env::doctor::run_doctor;
use dev_accel::env::state::EnvStateSnapshot;
use dev_accel::env::watchdog::{default_state_path, restore_snapshot, run_watchdog_loop};
use dev_accel::gateway::server::GatewayServer;
use dev_accel::ui::tray::spawn_tray_thread;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tracing_subscriber::EnvFilter;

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
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("dev_accel=info".parse()?))
        .init();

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
            println!("dev-accel 已就绪。可用子命令：");
            println!("  dev-accel probe [--cap all|release|raw|git|docker]  执行本机探活与测速评分");
            println!("  dev-accel serve [--port 18080]                      启动本地智能加速网关");
            println!("  dev-accel doctor                                    运行本机环境体检");
            println!("  dev-accel restore                                   安全还原遗留接管配置");
        }
    }
    Ok(())
}

async fn run_serve(port: u16, no_tray: bool) -> Result<()> {
    let prober = Prober::new(Duration::from_secs(8))?;
    let scheduler = Arc::new(Scheduler::new(default_nodes(), prober));

    println!("正在执行启动期并发探活...");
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

    let server = Arc::new(GatewayServer::new(scheduler, port)?);
    let token = server.api_token().to_string();
    let ui_url = format!("http://127.0.0.1:{port}/ui?token={token}");
    if !no_tray {
        spawn_tray_thread(ui_url.clone());
    }
    println!("\ndev-accel 本地网关已启动: http://127.0.0.1:{port}");
    println!("  - Web 管理面板:   {ui_url}");
    println!("  - PAC 脚本:       http://127.0.0.1:{port}/pac");
    println!("  - Docker 网关:    http://127.0.0.1:{port}/v2/");
    println!("  - GitHub 转发:    http://127.0.0.1:{port}/gh/https://github.com/...");
    server.run().await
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
