use crate::env::runtime::default_app_data_dir;
use anyhow::Result;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

const MAX_LOG_SIZE_BYTES: u64 = 5 * 1024 * 1024;

/// 返回默认运行日志文件路径：`%LOCALAPPDATA%\dev-accel\logs\dev-accel.log`
pub fn default_log_path() -> PathBuf {
    default_app_data_dir().join("logs").join("dev-accel.log")
}

struct SharedFileWriter {
    file: Mutex<File>,
}

struct LockedFileGuard<'a>(std::sync::MutexGuard<'a, File>);

impl Write for LockedFileGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl<'a> MakeWriter<'a> for SharedFileWriter {
    type Writer = LockedFileGuard<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        LockedFileGuard(self.file.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// 初始化双路运行日志：同时输出到控制台（stderr）和持久化日志文件（超 5MB 自动轮转 `.log.1`）
pub fn init_logging() -> Result<PathBuf> {
    let log_path = default_log_path();
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)?;
    }

    // 简单按大小轮转，避免常驻运行日志文件无限膨胀
    if let Ok(meta) = fs::metadata(&log_path) {
        if meta.len() >= MAX_LOG_SIZE_BYTES {
            let backup = log_path.with_extension("log.1");
            let _ = fs::remove_file(&backup);
            let _ = fs::rename(&log_path, &backup);
        }
    }

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;

    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("dev_accel=info,warn"));

    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_target(true)
        .with_writer(io::stderr);

    let file_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_target(true)
        .with_writer(SharedFileWriter {
            file: Mutex::new(file),
        });

    let _ = tracing_subscriber::registry()
        .with(env_filter)
        .with(stderr_layer)
        .with(file_layer)
        .try_init();

    Ok(log_path)
}
