use crate::env::runtime::default_app_data_dir;
use anyhow::Result;
use std::io;
use std::path::PathBuf;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

/// 返回默认运行日志目录：`%LOCALAPPDATA%\dev-accel\logs\`
pub fn default_log_dir() -> PathBuf {
    default_app_data_dir().join("logs")
}

/// 返回默认运行日志路径提示（按天轮转：`dev-accel.log.YYYY-MM-DD`）
pub fn default_log_path() -> PathBuf {
    default_log_dir().join("dev-accel.log")
}

/// 初始化双路运行日志：控制台（stderr）+ `tracing-appender` 按天自动轮转日志文件
pub fn init_logging() -> Result<PathBuf> {
    let log_dir = default_log_dir();
    std::fs::create_dir_all(&log_dir)?;

    let file_appender = tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("dev-accel.log")
        .max_log_files(7)
        .build(&log_dir)?;

    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("dev_accel=info,warn"));

    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_target(true)
        .with_writer(io::stderr);

    let file_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_target(true)
        .with_writer(file_appender);

    let _ = tracing_subscriber::registry()
        .with(env_filter)
        .with(stderr_layer)
        .with(file_layer)
        .try_init();

    Ok(default_log_path())
}
