//! Persistent tool scopes, never environment-/project-masked effective values.
use super::{
    runtime::silent_command,
    state::{atomic_write, EnvStateSnapshot, TakeoverEntry},
    watchdog::default_state_path,
};
use anyhow::{ensure, Context, Result};
use std::{path::Path, process::Command};

fn npm_command() -> Result<Command> {
    #[cfg(windows)]
    {
        // Execute npm's Node entry directly: cmd.exe would interpret &, %, etc.
        let shim = which::which("npm.cmd").context("未检测到 npm")?;
        let cli = shim
            .parent()
            .context("invalid npm installation")?
            .join("node_modules/npm/bin/npm-cli.js");
        ensure!(
            cli.is_file(),
            "找不到 npm 的原生 CLI 入口，请检查 Node/npm 安装"
        );
        let node = which::which("node").context("未检测到 Node.js")?;
        let mut command = silent_command(&node.to_string_lossy());
        command.arg(cli);
        Ok(command)
    }
    #[cfg(not(windows))]
    {
        let npm = which::which("npm").context("未检测到 npm")?;
        Ok(silent_command(&npm.to_string_lossy()))
    }
}

fn path_string(path: &Path) -> Result<String> {
    Ok(std::path::absolute(path)?
        .to_str()
        .context("non-UTF-8 tool configuration path")?
        .to_owned())
}

fn npm_path() -> Result<String> {
    let output = npm_command()?
        .args(["config", "get", "userconfig"])
        .output()?;
    ensure!(output.status.success(), "npm 用户配置路径读取失败");
    let value = String::from_utf8(output.stdout)?;
    path_string(Path::new(value.trim()))
}

fn ini_value(path: &str, key: &str) -> Result<Option<String>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let parsed = ini::Ini::load_from_str_opt(
        raw.trim_start_matches('\u{feff}'),
        ini::ParseOption {
            enabled_escape: false,
            ..Default::default()
        },
    )
    .map_err(|_| anyhow::anyhow!("tool INI configuration cannot be parsed"))?;
    Ok(parsed.general_section().get(key).map(str::to_owned))
}

fn set_npm(path: &str, value: Option<&str>) -> Result<()> {
    let mut command = npm_command()?;
    command
        .args(["config", "--location=user"])
        .arg(format!("--userconfig={path}"));
    match value {
        Some(value) => command.args(["set", "registry", value]),
        None => command.args(["delete", "registry"]),
    };
    let output = command.output()?;
    ensure!(
        output.status.success(),
        "npm 用户 registry 更新失败 ({})",
        output.status
    );
    Ok(())
}

pub fn apply_npm_registry(value: &str) -> Result<TakeoverEntry> {
    let path = npm_path()?;
    let original_value = ini_value(&path, "registry")?;
    set_npm(&path, Some(value))?;
    Ok(TakeoverEntry {
        key: "npm:registry".into(),
        original_value,
        target: Some(path),
        applied_value: value.into(),
    })
}

pub fn restore_npm_registry(entry: &TakeoverEntry) -> Result<bool> {
    let path = entry.target.clone().map(Ok).unwrap_or_else(npm_path)?;
    if !entry.can_safely_restore(ini_value(&path, "registry")?.as_deref()) {
        return Ok(false);
    }
    set_npm(&path, entry.original_value.as_deref())?;
    Ok(true)
}

fn python_command() -> Result<Command> {
    for program in ["python", "python3"] {
        if let Ok(path) = which::which(program) {
            // Do not invoke Windows' Store app-execution alias.
            if path.to_string_lossy().contains("WindowsApps") {
                continue;
            }
            let mut command = silent_command(&path.to_string_lossy());
            command.env("PYTHONIOENCODING", "utf-8");
            return Ok(command);
        }
    }
    anyhow::bail!("未检测到 Python，请安装 Python 与 pip 后重试")
}

fn pip_action(action: &str, path: Option<&str>, value: Option<&str>) -> Result<serde_json::Value> {
    let mut command = python_command()?;
    command.args(["-c", include_str!("pip_config.py"), action]);
    if let Some(path) = path {
        command.arg(path);
    }
    if let Some(value) = value {
        command.arg(value);
    }
    let output = command.output()?;
    ensure!(
        output.status.success(),
        "pip 原生用户配置操作失败 ({})",
        output.status
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn pip_path() -> Result<String> {
    let value = pip_action("path", None, None)?;
    Ok(value
        .as_str()
        .context("pip did not return a configuration path")?
        .into())
}

fn pip_value(path: &str) -> Result<Option<String>> {
    let value = pip_action("get", Some(path), None)?;
    Ok(value.as_str().map(str::to_owned))
}

fn set_pip(path: &str, value: Option<&str>) -> Result<()> {
    let content = pip_action(
        if value.is_some() { "set" } else { "unset" },
        Some(path),
        value,
    )?;
    atomic_write(
        Path::new(path),
        content
            .as_str()
            .context("invalid pip INI content")?
            .as_bytes(),
    )
}

pub fn apply_pip_index(value: &str) -> Result<TakeoverEntry> {
    let path = pip_path()?;
    let original_value = pip_value(&path)?;
    set_pip(&path, Some(value))?;
    Ok(TakeoverEntry {
        key: "pip:global.index-url".into(),
        original_value,
        target: Some(path),
        applied_value: value.into(),
    })
}

pub fn restore_pip_index(entry: &TakeoverEntry) -> Result<bool> {
    let path = entry.target.clone().map(Ok).unwrap_or_else(pip_path)?;
    if !entry.can_safely_restore(pip_value(&path)?.as_deref()) {
        return Ok(false);
    }
    set_pip(&path, entry.original_value.as_deref())?;
    Ok(true)
}

fn go_path() -> Result<String> {
    let output = go_command()?.args(["env", "GOENV"]).output()?;
    ensure!(output.status.success(), "Go 用户配置路径读取失败");
    let value = String::from_utf8(output.stdout)?;
    ensure!(
        value.trim() != "off" && !value.trim().is_empty(),
        "GOENV 持久化配置已禁用"
    );
    path_string(Path::new(value.trim()))
}

fn set_go(path: &str, value: Option<&str>) -> Result<()> {
    let mut command = go_command()?;
    command.env("GOENV", path).env_remove("GOPROXY");
    match value {
        Some(value) => command.args(["env", "-w", &format!("GOPROXY={value}")]),
        None => command.args(["env", "-u", "GOPROXY"]),
    };
    let output = command.output()?;
    ensure!(
        output.status.success(),
        "Go 用户 GOPROXY 更新失败 ({})",
        output.status
    );
    Ok(())
}

fn go_command() -> Result<Command> {
    let executable = which::which("go").context("未检测到 Go")?;
    #[cfg(windows)]
    ensure!(
        executable
            .extension()
            .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("exe")),
        "Go 配置操作需要原生 go.exe，不经 cmd.exe 执行"
    );
    Ok(silent_command(&executable.to_string_lossy()))
}

pub fn apply_goproxy(value: &str) -> Result<TakeoverEntry> {
    let path = go_path()?;
    let original_value = ini_value(&path, "GOPROXY")?;
    let applied_value = format!("{value},direct");
    set_go(&path, Some(&applied_value))?;
    Ok(TakeoverEntry {
        key: "go:GOPROXY".into(),
        original_value,
        target: Some(path),
        applied_value,
    })
}

pub fn restore_goproxy(entry: &TakeoverEntry) -> Result<bool> {
    let path = entry.target.clone().map(Ok).unwrap_or_else(go_path)?;
    if !entry.can_safely_restore(ini_value(&path, "GOPROXY")?.as_deref()) {
        return Ok(false);
    }
    set_go(&path, entry.original_value.as_deref())?;
    Ok(true)
}

pub(super) fn takeover_tool(snapshot: &mut EnvStateSnapshot, key: &str, value: &str) -> Result<()> {
    if snapshot.entries.iter().any(|entry| entry.key == key) {
        return Ok(());
    }
    let (target, original, applied) = match key {
        "npm:registry" => {
            let path = npm_path()?;
            let original = ini_value(&path, "registry")?;
            (path, original, value.into())
        }
        "pip:global.index-url" => {
            let path = pip_path()?;
            let original = pip_value(&path)?;
            (path, original, value.into())
        }
        "go:GOPROXY" => {
            let path = go_path()?;
            let original = ini_value(&path, "GOPROXY")?;
            (path, original, format!("{value},direct"))
        }
        _ => anyhow::bail!("unsupported tool key"),
    };
    snapshot.takeover(
        &default_state_path(),
        TakeoverEntry {
            key: key.into(),
            original_value: original,
            target: Some(target.clone()),
            applied_value: applied.clone(),
        },
        || match key {
            "npm:registry" => set_npm(&target, Some(&applied)),
            "pip:global.index-url" => set_pip(&target, Some(&applied)),
            "go:GOPROXY" => set_go(&target, Some(&applied)),
            _ => unreachable!(),
        },
        super::watchdog::restore_entry,
    )
}
