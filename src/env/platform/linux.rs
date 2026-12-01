//! Linux desktop integration through freedesktop services.
//!
//! PAC uses the GNOME settings service when the schema is available.
//! Environment and autostart use the per-user systemd manager. Trust anchors
//! use the p11-kit `trust` command and remain in the user's anchor directory.
use super::*;
use crate::env::{
    runtime::{default_app_data_dir, silent_command},
    state::atomic_write,
    watchdog::default_state_path,
};
use anyhow::{ensure, Context};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const PAC_KEY: &str = "linux:gsettings:proxy";
const PAC_SCHEMA: &str = "org.gnome.system.proxy";
const MANAGED_ENV: [&str; 4] = [
    "HF_ENDPOINT",
    "RUSTUP_DIST_SERVER",
    "RUSTUP_UPDATE_ROOT",
    "UV_DEFAULT_INDEX",
];
const SERVICE_NAME: &str = "dev-accel.service";
const SERVICE_TEXT_PREFIX: &str = "[Unit]\nDescription=dev-accel local acceleration gateway\nAfter=graphical-session.target\n\n[Service]\nType=simple\nRestart=on-failure\n";

fn command_available(program: &str, args: &[&str]) -> bool {
    silent_command(program)
        .args(args)
        .output()
        .is_ok_and(|output| output.status.success())
}

fn gsettings_available() -> bool {
    command_available("gsettings", &["list-keys", PAC_SCHEMA])
}

fn systemd_user_available() -> bool {
    command_available("systemctl", &["--user", "show-environment"])
}

fn desktop_available() -> bool {
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

pub fn capabilities() -> Capabilities {
    Capabilities {
        os: "linux",
        system_proxy: gsettings_available(),
        ca_install: command_available("trust", &["--version"]),
        autostart: systemd_user_available(),
        user_env: systemd_user_available(),
        tray: desktop_available(),
        winget: false,
        env_hint: format!(
            "终端需 source '{}'；systemd 用户环境仅对之后启动的应用生效",
            default_app_data_dir().join("env.sh").display()
        ),
    }
}

fn trust_path() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| directories::BaseDirs::new().map(|dirs| dirs.home_dir().join(".local/share")))
        .context("missing XDG data directory")?;
    Ok(base
        .join("pki/trust/anchors")
        .join("io.github.longhun12346.dev-accel.pem"))
}

fn root_der(path: &Path) -> Result<Vec<u8>> {
    let mut reader = std::io::BufReader::new(std::fs::File::open(path)?);
    let certificate = rustls_pemfile::certs(&mut reader)
        .next()
        .transpose()?
        .context("missing root CA")?;
    Ok(certificate.to_vec())
}

fn local_root_der() -> Result<Vec<u8>> {
    root_der(&default_app_data_dir().join("ca/root-ca.crt"))
}

pub fn is_ca_installed() -> bool {
    let Ok(path) = trust_path() else {
        return false;
    };
    let Ok(expected) = local_root_der() else {
        return false;
    };
    if !path.exists() || !command_available("trust", &["--version"]) {
        return false;
    }
    silent_command("trust")
        .args(["list", "--filter=ca-anchors", "--format=pem"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            let mut reader = std::io::BufReader::new(output.stdout.as_slice());
            let certs = rustls_pemfile::certs(&mut reader)
                .collect::<std::result::Result<Vec<_>, _>>()
                .ok()?;
            Some(
                certs
                    .iter()
                    .any(|cert| cert.as_ref() == expected.as_slice()),
            )
        })
        .unwrap_or(false)
}

pub fn install_ca(path: &Path) -> Result<()> {
    ensure!(
        command_available("trust", &["--version"]),
        "未检测到 p11-kit trust，请安装 p11-kit 后重试"
    );
    let destination = trust_path()?;
    let bytes = std::fs::read(path)?;
    let created = !destination.exists();
    if let Ok(existing) = std::fs::read(&destination) {
        ensure!(
            existing == bytes,
            "用户信任锚点文件已存在且内容不同，拒绝覆盖"
        );
    } else {
        atomic_write(&destination, &bytes)?;
    }
    let output = silent_command("trust")
        .args(["anchor", "--store", &destination.to_string_lossy()])
        .output()?;
    if !output.status.success() {
        if created {
            let _ = std::fs::remove_file(&destination);
        }
        anyhow::bail!(
            "p11-kit trust anchor 失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

pub fn uninstall_ca() -> Result<()> {
    let destination = trust_path()?;
    if !destination.exists() {
        return Ok(());
    }
    let output = silent_command("trust")
        .args(["anchor", "--remove", &destination.to_string_lossy()])
        .output()?;
    ensure!(
        output.status.success(),
        "p11-kit trust anchor remove 失败: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    std::fs::remove_file(destination)?;
    Ok(())
}

fn gsettings_get(key: &str) -> Result<String> {
    ensure!(
        gsettings_available(),
        "当前桌面没有 GNOME proxy gsettings schema"
    );
    let output = silent_command("gsettings")
        .args(["get", PAC_SCHEMA, key])
        .output()?;
    ensure!(
        output.status.success(),
        "gsettings get {key} 失败: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let value = String::from_utf8(output.stdout)?.trim().to_string();
    Ok(value
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .unwrap_or(&value)
        .replace("\\'", "'"))
}

fn gsettings_set(key: &str, value: &str) -> Result<()> {
    ensure!(
        !value.chars().any(|ch| ch.is_control() || ch == '\''),
        "invalid gsettings value"
    );
    let output = silent_command("gsettings")
        .args(["set", PAC_SCHEMA, key, &format!("'{value}'")])
        .output()?;
    ensure!(
        output.status.success(),
        "gsettings set {key} 失败: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn pac_state() -> Result<BTreeMap<String, String>> {
    Ok([
        ("mode".into(), gsettings_get("mode")?),
        ("autoconfig-url".into(), gsettings_get("autoconfig-url")?),
    ]
    .into_iter()
    .collect())
}

pub fn github_key(key: &str) -> bool {
    key == PAC_KEY
}
pub fn git_key(key: &str) -> bool {
    matches!(
        key,
        "git:http.https://github.com.proxy" | "git:http.https://github.com.sslCAInfo"
    )
}

pub fn apply_github(snapshot: &mut EnvStateSnapshot, port: u16) -> Result<()> {
    ensure!(
        gsettings_available(),
        "当前 Linux 桌面不提供 GNOME PAC 设置接口"
    );
    if snapshot.entries.iter().any(|entry| entry.key == PAC_KEY) {
        return Ok(());
    }
    let original = pac_state()?;
    let applied: BTreeMap<String, String> = BTreeMap::from([
        ("mode".into(), "auto".into()),
        (
            "autoconfig-url".into(),
            format!("http://127.0.0.1:{port}/pac"),
        ),
    ]);
    snapshot.entries.push(TakeoverEntry {
        key: PAC_KEY.into(),
        original_value: Some(serde_json::to_string(&original)?),
        applied_value: serde_json::to_string(&applied)?,
    });
    if let Err(error) = snapshot.persist(&default_state_path()) {
        snapshot.entries.retain(|entry| entry.key != PAC_KEY);
        return Err(error);
    }
    if let Err(error) = (|| {
        gsettings_set("autoconfig-url", &applied["autoconfig-url"])?;
        gsettings_set("mode", "auto")
    })() {
        snapshot.restore_selected(&default_state_path(), github_key, |entry| {
            restore(entry).expect("PAC entry")
        })?;
        return Err(error);
    }
    Ok(())
}

pub fn restore(entry: &TakeoverEntry) -> Option<Result<bool>> {
    if !github_key(&entry.key) {
        return None;
    }
    Some((|| {
        let original: BTreeMap<String, String> = serde_json::from_str(
            entry
                .original_value
                .as_deref()
                .context("missing PAC state")?,
        )?;
        let applied: BTreeMap<String, String> = serde_json::from_str(&entry.applied_value)?;
        let mut restored = false;
        for key in ["autoconfig-url", "mode"] {
            let before = original.get(key).context("missing original PAC field")?;
            let after = applied.get(key).context("missing applied PAC field")?;
            if before != after && gsettings_get(key)? == *after {
                gsettings_set(key, before)?;
                restored = true;
            }
        }
        Ok(restored)
    })())
}

pub fn proxy_url() -> Result<Option<String>> {
    if !gsettings_available() || gsettings_get("mode")? != "auto" {
        return Ok(None);
    }
    Ok(Some(gsettings_get("autoconfig-url")?))
}

pub fn global_proxy_enabled() -> bool {
    gsettings_available()
        && gsettings_get("mode")
            .map(|mode| mode != "none")
            .unwrap_or(false)
}

fn env_file(name: &str) -> Result<PathBuf> {
    ensure!(
        MANAGED_ENV.contains(&name),
        "unsupported managed environment variable"
    );
    Ok(default_app_data_dir().join("env.d").join(name))
}

fn systemd_env(name: &str) -> Result<Option<String>> {
    ensure!(systemd_user_available(), "systemd 用户管理器不可用");
    let output = silent_command("systemctl")
        .args(["--user", "show-environment"])
        .output()?;
    ensure!(
        output.status.success(),
        "systemctl --user show-environment 失败"
    );
    Ok(String::from_utf8(output.stdout)?
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name}=")).map(str::to_owned)))
}

fn set_systemd_env(name: &str, value: Option<&str>) -> Result<()> {
    ensure!(systemd_user_available(), "systemd 用户管理器不可用");
    let mut command = silent_command("systemctl");
    command.arg("--user");
    match value {
        Some(value) => command.args(["set-environment", &format!("{name}={value}")]),
        None => command.args(["unset-environment", name]),
    };
    let output = command.output()?;
    ensure!(
        output.status.success(),
        "systemctl 用户环境操作失败: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn env_export(name: &str, value: &str) -> Result<String> {
    ensure!(
        MANAGED_ENV.contains(&name),
        "unsupported managed environment variable"
    );
    ensure!(
        !value.chars().any(char::is_control),
        "invalid environment value"
    );
    Ok(format!("export {name}={}\n", shlex::try_quote(value)?))
}

fn env_loader() -> Result<String> {
    let mut loader = String::from("# Generated by dev-accel. Source this file in new shells.\n");
    for name in MANAGED_ENV {
        let file_path = env_file(name)?;
        let path = shlex::try_quote(file_path.to_str().context("non-UTF-8 environment path")?)?;
        loader.push_str(&format!("if [ -f {path} ]; then . {path}; fi\n"));
    }
    Ok(loader)
}

fn prepare_env_files() -> Result<()> {
    let path = default_app_data_dir().join("env.sh");
    let expected = env_loader()?;
    match std::fs::read(&path) {
        Ok(actual) => ensure!(
            actual == expected.as_bytes(),
            "现有 env.sh 已被修改，拒绝覆盖"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            atomic_write(&path, expected.as_bytes())?
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub fn get_user_env(name: &str) -> Result<Option<String>> {
    systemd_env(name)
}

pub fn apply_user_env(name: &str, value: &str) -> Result<TakeoverEntry> {
    let original = systemd_env(name)?;
    prepare_env_files()?;
    let path = env_file(name)?;
    ensure!(!path.exists(), "环境变量覆盖文件已存在，拒绝覆盖");
    atomic_write(&path, env_export(name, value)?.as_bytes())?;
    if let Err(error) = set_systemd_env(name, Some(value)) {
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(TakeoverEntry {
        key: format!("env:{name}"),
        original_value: original,
        applied_value: value.into(),
    })
}

pub fn restore_user_env(entry: &TakeoverEntry) -> Result<bool> {
    let name = entry.key.strip_prefix("env:").context("invalid env key")?;
    let current = systemd_env(name)?;
    let can_restore_systemd = entry.can_safely_restore(current.as_deref());
    let mut changed = false;
    let path = env_file(name)?;
    if let Ok(bytes) = std::fs::read(&path) {
        if bytes == env_export(name, &entry.applied_value)?.as_bytes() {
            std::fs::remove_file(path)?;
            changed = true;
        }
    }
    if can_restore_systemd {
        set_systemd_env(name, entry.original_value.as_deref())?;
        changed = true;
    }
    Ok(changed)
}

fn service_path() -> Result<PathBuf> {
    Ok(directories::BaseDirs::new()
        .context("missing user home")?
        .config_dir()
        .join("systemd/user")
        .join(SERVICE_NAME))
}

fn service_text() -> Result<String> {
    let executable = std::env::current_exe()?;
    let executable = executable
        .to_str()
        .context("non-UTF-8 executable path")?
        .replace('\\', "\\\\")
        .replace(' ', "\\x20")
        .replace('\t', "\\x09");
    Ok(format!(
        "{SERVICE_TEXT_PREFIX}ExecStart={executable} serve --silent --no-tray\n\n[Install]\nWantedBy=default.target\n"
    ))
}

pub fn is_autostart_enabled() -> bool {
    let Ok(path) = service_path() else {
        return false;
    };
    path.exists()
        && std::fs::read_to_string(path)
            .ok()
            .zip(service_text().ok())
            .is_some_and(|(actual, expected)| actual == expected)
        && silent_command("systemctl")
            .args(["--user", "is-enabled", SERVICE_NAME])
            .output()
            .is_ok_and(|output| output.status.success())
}

pub fn set_autostart(enabled: bool) -> Result<()> {
    ensure!(systemd_user_available(), "systemd 用户管理器不可用");
    let path = service_path()?;
    let expected = service_text()?;
    if let Ok(actual) = std::fs::read_to_string(&path) {
        ensure!(actual == expected, "现有 systemd 服务已被修改，拒绝覆盖");
    }
    if enabled {
        atomic_write(&path, expected.as_bytes())?;
        let daemon = silent_command("systemctl")
            .args(["--user", "daemon-reload"])
            .status()?;
        ensure!(daemon.success(), "systemctl --user daemon-reload 失败");
        let enable = silent_command("systemctl")
            .args(["--user", "enable", SERVICE_NAME])
            .status()?;
        ensure!(enable.success(), "systemctl --user enable 失败");
    } else {
        let disable = silent_command("systemctl")
            .args(["--user", "disable", SERVICE_NAME])
            .status()?;
        ensure!(disable.success(), "systemctl --user disable 失败");
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        let _ = silent_command("systemctl")
            .args(["--user", "daemon-reload"])
            .status();
    }
    Ok(())
}

pub fn winget_status() -> String {
    "不适用（Linux）".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_path_escapes_spaces() {
        let text = service_text().unwrap();
        assert!(text.contains("ExecStart="));
        assert!(text.contains("serve --silent --no-tray"));
    }

    #[test]
    fn managed_environment_is_allowlisted() {
        assert!(env_export("HF_ENDPOINT", "https://example.test/a b").is_ok());
        assert!(env_export("PATH", "bad").is_err());
    }
}
