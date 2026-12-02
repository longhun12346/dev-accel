//! Apple frameworks own trust and network settings; no shell-output protocol parsing.
use super::*;
use crate::env::{
    runtime::{default_app_data_dir, silent_command},
    state::atomic_write,
    watchdog::default_state_path,
};
use anyhow::{ensure, Context};
use core_foundation::string::CFString;
use core_foundation::{
    base::{CFType, TCFType},
    data::CFData,
    dictionary::CFDictionary,
    propertylist,
};
use plist::Value;
use rustls::pki_types::{pem::PemObject, CertificateDer};
use security_framework::{
    certificate::SecCertificate,
    trust_settings::{Domain, TrustSettings, TrustSettingsForCertificate},
};
use std::{collections::BTreeMap, io::Cursor, path::PathBuf, ptr};
use system_configuration::{
    network_configuration::SCNetworkService,
    preferences::SCPreferences,
    sys::{network_configuration as net, preferences as prefs},
};

pub fn capabilities() -> Capabilities {
    Capabilities {
        os: "macos",
        system_proxy: true,
        ca_install: true,
        autostart: true,
        user_env: true,
        tray: true,
        winget: false,
        env_hint: format!(
            "终端需 source '{}'；launchctl 环境仅对之后启动的 GUI 应用生效",
            default_app_data_dir().join("env.sh").display()
        ),
    }
}

fn root_cert(path: &Path) -> Result<SecCertificate> {
    parse_cert(std::io::BufReader::new(std::fs::File::open(path)?))
}
fn parse_cert(file: impl std::io::BufRead) -> Result<SecCertificate> {
    let der = CertificateDer::from_pem_reader(file)?;
    Ok(SecCertificate::from_der(&der)?)
}
fn local_root() -> Result<SecCertificate> {
    root_cert(&default_app_data_dir().join("ca/root-ca.crt"))
}
pub fn is_ca_installed() -> bool {
    let Ok(root) = local_root() else { return false };
    // Query settings for the exact certificate, including an unconditional root.
    match TrustSettings::new(Domain::User).tls_trust_settings_for_certificate(&root) {
        Ok(Some(TrustSettingsForCertificate::TrustRoot)) => true,
        Ok(None) => {
            use core_foundation::array::CFArray;
            use security_framework_sys::trust_settings::*;
            let mut array = ptr::null();
            // Only an empty settings array means unconditional trust. Entries
            // for another policy (also reported as None) do not imply TLS trust.
            let status = unsafe {
                SecTrustSettingsCopyTrustSettings(
                    root.as_concrete_TypeRef(),
                    kSecTrustSettingsDomainUser,
                    &mut array,
                )
            };
            status == 0
                && !array.is_null()
                && unsafe { CFArray::<CFDictionary>::wrap_under_create_rule(array) }.is_empty()
        }
        _ => false,
    }
}
pub fn install_ca(path: &Path) -> Result<()> {
    let cert = root_cert(path)?;
    if let Err(err) = cert.add_to_keychain(None) {
        // errSecDuplicateItem: an existing exact certificate can still need trust.
        if err.code() != -25299 {
            return Err(err.into());
        }
    }
    TrustSettings::new(Domain::User)
        .set_trust_settings_always(&cert)
        .context("无法设置用户证书信任；需要 GUI 登录会话并允许 macOS 授权提示")?;
    Ok(())
}
pub fn uninstall_ca() -> Result<()> {
    let cert = local_root()?;
    // Apple's security tool removes trust and the exact SHA-1-matched certificate.
    let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &cert.to_der());
    let fingerprint: String = digest.as_ref().iter().map(|b| format!("{b:02X}")).collect();
    let status = silent_command("/usr/bin/security")
        .args(["delete-certificate", "-t", "-Z", &fingerprint])
        .status()?;
    ensure!(
        status.success(),
        "无法移除该证书及其用户信任设置 ({status})"
    );
    Ok(())
}

// Authorization and CF handles never escape a synchronous call or cross threads.
struct NetworkSession {
    preferences: SCPreferences,
    authorization: security_framework_sys::authorization::AuthorizationRef,
}
impl NetworkSession {
    fn open(write: bool, interactive: bool) -> Result<Self> {
        let mut authorization = ptr::null_mut();
        if write {
            use security_framework::authorization::{AuthorizationItemSetBuilder, Flags};
            let rights = AuthorizationItemSetBuilder::new()
                .add_right("system.preferences.network")?
                .build();
            // SAFETY: rights storage and output pointer live through the call.
            let flags = if interactive {
                Flags::EXTEND_RIGHTS | Flags::INTERACTION_ALLOWED
            } else {
                Flags::EXTEND_RIGHTS
            };
            let status = unsafe {
                security_framework_sys::authorization::AuthorizationCreate(
                    &rights.set,
                    ptr::null(),
                    flags.bits(),
                    &mut authorization,
                )
            };
            ensure!(status == 0, "网络设置授权失败 ({status})；原配置快照将保留");
        }
        let name = CFString::new("dev-accel");
        // SAFETY: name and authorization are valid during creation; null uses system defaults.
        let raw = unsafe {
            prefs::SCPreferencesCreateWithAuthorization(
                ptr::null(),
                name.as_concrete_TypeRef(),
                ptr::null(),
                authorization.cast(),
            )
        };
        if raw.is_null() {
            if !authorization.is_null() {
                unsafe {
                    security_framework_sys::authorization::AuthorizationFree(authorization, 0);
                }
            }
            anyhow::bail!("无法访问 macOS 网络配置");
        }
        let session = Self {
            preferences: unsafe { SCPreferences::wrap_under_create_rule(raw) },
            authorization,
        };
        if write {
            ensure!(
                unsafe { prefs::SCPreferencesLock(raw, 0) } != 0,
                "网络设置正在被其他进程修改，请重试"
            );
        }
        Ok(session)
    }
    fn services(&self) -> Vec<String> {
        use core_foundation::array::CFArray;
        use system_configuration::network_configuration::SCNetworkSet;
        let raw = unsafe { net::SCNetworkSetCopyCurrent(self.preferences.as_concrete_TypeRef()) };
        if raw.is_null() {
            return vec![];
        }
        let location = unsafe { SCNetworkSet::wrap_under_create_rule(raw) };
        let raw = unsafe { net::SCNetworkSetCopyServices(location.as_concrete_TypeRef()) };
        if raw.is_null() {
            return vec![];
        }
        unsafe { CFArray::<SCNetworkService>::wrap_under_create_rule(raw) }
            .iter()
            // system-configuration 0.8.0's enabled() inverts Apple's Boolean.
            .filter(|s| unsafe { net::SCNetworkServiceGetEnabled(s.as_concrete_TypeRef()) != 0 })
            .filter_map(|s| s.id().map(|id| id.to_string()))
            .collect()
    }
    fn protocol(&self, id: &str) -> Option<CFType> {
        let id = CFString::new(id);
        // SAFETY: preference session owns configuration; copy results are retained and released.
        let raw = unsafe {
            net::SCNetworkServiceCopy(
                self.preferences.as_concrete_TypeRef(),
                id.as_concrete_TypeRef(),
            )
        };
        if raw.is_null() {
            return None;
        }
        let service = unsafe { SCNetworkService::wrap_under_create_rule(raw) };
        let kind = CFString::new("Proxies");
        let protocol = unsafe {
            net::SCNetworkServiceCopyProtocol(
                service.as_concrete_TypeRef(),
                kind.as_concrete_TypeRef(),
            )
        };
        (!protocol.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(protocol.cast()) })
    }
    fn config(&self, protocol: &CFType) -> Result<Value> {
        let raw = unsafe { net::SCNetworkProtocolGetConfiguration(protocol.as_CFTypeRef().cast()) };
        if raw.is_null() {
            return Ok(Value::Dictionary(Default::default()));
        }
        let bytes =
            propertylist::create_data(raw.cast(), propertylist::kCFPropertyListXMLFormat_v1_0)
                .map_err(|e| anyhow::anyhow!("network plist: {e:?}"))?;
        Ok(Value::from_reader(Cursor::new(bytes.bytes()))?)
    }
    fn set_config(&self, protocol: &CFType, config: &Value) -> Result<()> {
        let mut bytes = Vec::new();
        config.to_writer_binary(&mut bytes)?;
        let (raw, _) = propertylist::create_with_data(CFData::from_buffer(&bytes), 0)
            .map_err(|e| anyhow::anyhow!("network plist: {e:?}"))?;
        let value = unsafe { CFType::wrap_under_create_rule(raw) };
        ensure!(
            value.downcast::<CFDictionary>().is_some(),
            "proxy config must be a dictionary"
        );
        ensure!(
            unsafe {
                net::SCNetworkProtocolSetConfiguration(protocol.as_CFTypeRef().cast(), raw.cast())
            } != 0,
            "无法写入 PAC 配置"
        );
        Ok(())
    }
    fn commit(&self) -> Result<()> {
        ensure!(
            unsafe { prefs::SCPreferencesCommitChanges(self.preferences.as_concrete_TypeRef()) }
                != 0,
            "无法提交网络配置"
        );
        ensure!(
            unsafe { prefs::SCPreferencesApplyChanges(self.preferences.as_concrete_TypeRef()) }
                != 0,
            "无法应用网络配置"
        );
        Ok(())
    }
}
impl Drop for NetworkSession {
    fn drop(&mut self) {
        if !self.authorization.is_null() {
            unsafe {
                security_framework_sys::authorization::AuthorizationFree(self.authorization, 0);
            }
        }
    }
}
const PAC_KEYS: [&str; 2] = ["ProxyAutoConfigEnable", "ProxyAutoConfigURLString"];
fn pac_fields(config: &Value) -> Result<BTreeMap<String, Value>> {
    let dictionary = config
        .as_dictionary()
        .context("proxy config must be dictionary")?;
    Ok(PAC_KEYS
        .iter()
        .filter_map(|key| dictionary.get(key).map(|v| ((*key).into(), v.clone())))
        .collect())
}
pub fn github_key(key: &str) -> bool {
    key.starts_with("macos:pac:")
}
pub fn git_key(key: &str) -> bool {
    matches!(
        key,
        "git:http.https://github.com.proxy" | "git:http.https://github.com.sslCAInfo"
    )
}
pub fn apply_github(snapshot: &mut EnvStateSnapshot, port: u16) -> Result<()> {
    apply_pac(snapshot, port, true)
}
pub(super) fn apply_pac(
    snapshot: &mut EnvStateSnapshot,
    port: u16,
    interactive: bool,
) -> Result<()> {
    let session = NetworkSession::open(true, interactive)?;
    let mut entries = Vec::new();
    for id in session.services() {
        let key = format!("macos:pac:{id}");
        let Some(protocol) = session.protocol(&id) else {
            continue;
        };
        if unsafe { net::SCNetworkProtocolGetEnabled(protocol.as_CFTypeRef().cast()) } == 0 {
            continue;
        }
        if snapshot.entries.iter().any(|e| e.key == key) {
            continue;
        }
        let mut config = session.config(&protocol)?;
        let before = serde_json::to_string(&pac_fields(&config)?)?;
        let dictionary = config
            .as_dictionary_mut()
            .context("invalid proxy configuration")?;
        dictionary.insert(PAC_KEYS[0].into(), Value::Integer(1.into()));
        dictionary.insert(
            PAC_KEYS[1].into(),
            Value::String(format!("http://127.0.0.1:{port}/pac")),
        );
        let entry = TakeoverEntry {
            key,
            original_value: Some(before),
            applied_value: serde_json::to_string(&pac_fields(&config)?)?,
        };
        session.set_config(&protocol, &config)?;
        entries.push(entry);
    }
    if entries.is_empty() {
        ensure!(
            snapshot.entries.iter().any(|e| github_key(&e.key)),
            "没有已启用代理协议的网络服务"
        );
        return Ok(());
    }
    let previous_len = snapshot.entries.len();
    let keys: std::collections::HashSet<_> =
        entries.iter().map(|entry| entry.key.clone()).collect();
    snapshot.entries.extend(entries);
    if let Err(error) = snapshot.persist(&default_state_path()) {
        // SCPreferences changes are still private to this uncommitted session.
        snapshot.entries.truncate(previous_len);
        return Err(error);
    }
    if let Err(error) = session.commit() {
        drop(session);
        snapshot.restore_selected(
            &default_state_path(),
            |key| keys.contains(key),
            |entry| restore_pac(entry, interactive).context("invalid PAC entry")?,
        )?;
        return Err(error);
    }
    Ok(())
}
pub fn restore(entry: &TakeoverEntry) -> Option<Result<bool>> {
    restore_pac(entry, true)
}
pub(super) fn restore_pac(entry: &TakeoverEntry, interactive: bool) -> Option<Result<bool>> {
    entry.key.strip_prefix("macos:pac:").map(|id| {
        (|| {
            let session = NetworkSession::open(false, false)?;
            let Some(protocol) = session.protocol(id) else {
                return Ok(false);
            };
            let config = session.config(&protocol)?;
            if !entry.can_safely_restore(Some(&serde_json::to_string(&pac_fields(&config)?)?)) {
                return Ok(false);
            }
            let session = NetworkSession::open(true, interactive)?;
            let Some(protocol) = session.protocol(id) else {
                return Ok(false);
            };
            let mut config = session.config(&protocol)?;
            if !entry.can_safely_restore(Some(&serde_json::to_string(&pac_fields(&config)?)?)) {
                return Ok(false);
            }
            let original: BTreeMap<String, Value> = serde_json::from_str(
                entry
                    .original_value
                    .as_deref()
                    .context("missing original PAC")?,
            )?;
            let dictionary = config
                .as_dictionary_mut()
                .context("invalid proxy configuration")?;
            for key in PAC_KEYS {
                dictionary.remove(key);
            }
            dictionary.extend(
                original
                    .into_iter()
                    .filter(|(key, _)| PAC_KEYS.contains(&key.as_str())),
            );
            session.set_config(&protocol, &config)?;
            session.commit()?;
            Ok(true)
        })()
    })
}
pub fn proxy_url() -> Result<Option<String>> {
    let session = NetworkSession::open(false, false)?;
    for id in session.services() {
        let Some(protocol) = session.protocol(&id) else {
            continue;
        };
        let config = session.config(&protocol)?;
        if let Some(url) = config
            .as_dictionary()
            .filter(|d| d.get(PAC_KEYS[0]).and_then(Value::as_signed_integer) == Some(1))
            .and_then(|d| d.get(PAC_KEYS[1]))
            .and_then(Value::as_string)
        {
            return Ok(Some(url.into()));
        }
    }
    Ok(None)
}
pub fn global_proxy_enabled() -> bool {
    let Ok(session) = NetworkSession::open(false, false) else {
        return false;
    };
    session.services().iter().any(|id| {
        session
            .protocol(id)
            .and_then(|p| session.config(&p).ok())
            .and_then(|c| c.as_dictionary().cloned())
            .is_some_and(|d| {
                ["HTTPEnable", "HTTPSEnable", "SOCKSEnable"]
                    .iter()
                    .any(|key| d.get(key).and_then(Value::as_signed_integer) == Some(1))
            })
    })
}
pub fn winget_status() -> String {
    "不适用（macOS）".into()
}

#[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct LaunchAgent {
    label: String,
    program_arguments: Vec<String>,
    run_at_load: bool,
}
fn agent_path() -> Result<PathBuf> {
    Ok(directories::BaseDirs::new()
        .context("missing user home")?
        .home_dir()
        .join("Library/LaunchAgents/io.github.longhun12346.dev-accel.plist"))
}
fn agent() -> Result<LaunchAgent> {
    Ok(LaunchAgent {
        label: "io.github.longhun12346.dev-accel".into(),
        program_arguments: vec![
            std::env::current_exe()?.to_string_lossy().into_owned(),
            "serve".into(),
            "--silent".into(),
        ],
        run_at_load: true,
    })
}
pub fn is_autostart_enabled() -> bool {
    agent_path()
        .ok()
        .and_then(|p| plist::from_file::<_, LaunchAgent>(p).ok())
        .is_some_and(|value| agent().ok().as_ref() == Some(&value))
}
pub fn set_autostart(enabled: bool) -> Result<()> {
    let path = agent_path()?;
    let wanted = agent()?;
    if path.exists() {
        let current: LaunchAgent =
            plist::from_file(&path).context("现有 LaunchAgent 不属于 dev-accel，拒绝覆盖")?;
        ensure!(current == wanted, "用户修改了 LaunchAgent，拒绝覆盖");
    }
    if enabled {
        let mut bytes = Vec::new();
        plist::to_writer_xml(&mut bytes, &wanted)?;
        atomic_write(&path, &bytes)?;
    } else if path.exists() {
        std::fs::remove_file(path)?;
    }
    // Do not bootstrap a second instance or bootout the running gateway. Next login applies this file.
    Ok(())
}

const MANAGED_ENV: [&str; 4] = [
    "HF_ENDPOINT",
    "RUSTUP_DIST_SERVER",
    "RUSTUP_UPDATE_ROOT",
    "UV_DEFAULT_INDEX",
];

fn allowed_env(name: &str) -> Result<()> {
    ensure!(
        MANAGED_ENV.contains(&name),
        "unsupported managed environment variable"
    );
    Ok(())
}

fn shell_export(name: &str, value: &str) -> Result<String> {
    allowed_env(name)?;
    ensure!(
        !value.chars().any(char::is_control),
        "invalid environment variable value"
    );
    Ok(format!("export {name}={}\n", shlex::try_quote(value)?))
}

// Each variable has its own file so reverting one never rewrites another.
fn prepare_shell(dir: &Path) -> Result<()> {
    let mut loader =
        String::from("# Generated by dev-accel. Source this file to load active overrides.\n");
    for name in MANAGED_ENV {
        let path = dir.join("env.d").join(name);
        let path = shlex::try_quote(path.to_str().context("non-UTF-8 environment path")?)?;
        loader.push_str(&format!("if [ -f {path} ]; then . {path}; fi\n"));
    }
    let path = dir.join("env.sh");
    match std::fs::read(&path) {
        Ok(bytes) => ensure!(bytes == loader.as_bytes(), "现有 env.sh 已修改，拒绝覆盖"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            atomic_write(&path, loader.as_bytes())?
        }
        Err(e) => return Err(e.into()),
    }
    Ok(())
}
fn launchctl(args: &[&str]) -> Result<std::process::Output> {
    Ok(silent_command("/bin/launchctl").args(args).output()?)
}
fn change_launch_env(name: &str, value: Option<&str>) -> Result<()> {
    let output = match value {
        Some(value) => launchctl(&["setenv", name, value])?,
        None => launchctl(&["unsetenv", name])?,
    };
    ensure!(
        output.status.success(),
        "launchctl: {} ({})",
        String::from_utf8_lossy(&output.stderr).trim(),
        output.status
    );
    Ok(())
}
pub fn get_user_env(name: &str) -> Result<Option<String>> {
    allowed_env(name)?;
    let output = launchctl(&["getenv", name])?;
    if output.status.code() == Some(1) && output.stderr.is_empty() && output.stdout.is_empty() {
        return Ok(None);
    }
    ensure!(
        output.status.success(),
        "launchctl getenv failed ({})",
        output.status
    );
    if output.stdout.is_empty() {
        return Ok(None);
    }
    let value = String::from_utf8(output.stdout)?;
    Ok(Some(value.strip_suffix('\n').unwrap_or(&value).into()))
}
pub fn apply_user_env(name: &str, value: &str) -> Result<TakeoverEntry> {
    apply_env(name, value, |_| Ok(()))
}
pub(super) fn apply_env(
    name: &str,
    value: &str,
    journal: impl FnOnce(&TakeoverEntry) -> Result<()>,
) -> Result<TakeoverEntry> {
    let text = shell_export(name, value)?;
    let original = get_user_env(name)?;
    let dir = default_app_data_dir();
    prepare_shell(&dir)?;
    let path = dir.join("env.d").join(name);
    ensure!(
        !path.try_exists()?,
        "环境覆盖文件已存在，拒绝覆盖 {}",
        path.display()
    );
    let entry = TakeoverEntry {
        key: format!("env:{name}"),
        original_value: original,
        applied_value: value.into(),
    };
    journal(&entry)?;
    atomic_write(&path, text.as_bytes())?;
    if let Err(error) = change_launch_env(name, Some(value)) {
        std::fs::remove_file(path)?;
        return Err(error);
    }
    Ok(entry)
}
pub fn restore_user_env(entry: &TakeoverEntry) -> Result<bool> {
    let name = entry.key.strip_prefix("env:").context("invalid env key")?;
    let managed = shell_export(name, &entry.applied_value)?;
    let path = default_app_data_dir().join("env.d").join(name);
    // Reconcile the shell export and launchd independently, including partial writes.
    match std::fs::read(&path) {
        Ok(bytes) if bytes == managed.as_bytes() => std::fs::remove_file(&path)?,
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if entry.can_safely_restore(get_user_env(name)?.as_deref()) {
        change_launch_env(name, entry.original_value.as_deref())?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launch_agent_roundtrip_escapes_paths() {
        let agent = LaunchAgent {
            label: "test".into(),
            program_arguments: vec!["/Users/A&B/dev-accel".into()],
            run_at_load: true,
        };
        let mut bytes = Vec::new();
        plist::to_writer_xml(&mut bytes, &agent).unwrap();
        assert_eq!(plist::from_bytes::<LaunchAgent>(&bytes).unwrap(), agent);
    }

    #[test]
    fn generated_chain_validates_with_apple_tls_policy() {
        use security_framework::{
            policy::SecPolicy, secure_transport::SslProtocolSide, trust::SecTrust,
        };
        let ca = crate::env::ca::LocalCaBundle::generate().unwrap();
        let (leaf, _) = ca.issue_leaf_for_host("github.com").unwrap();
        let chain = [
            parse_cert(leaf.as_bytes()).unwrap(),
            parse_cert(ca.intermediate_cert_pem.as_bytes()).unwrap(),
        ];
        let root = parse_cert(ca.root_cert_pem.as_bytes()).unwrap();
        for (host, expected) in [("github.com", true), ("example.org", false)] {
            let policy = SecPolicy::create_ssl(SslProtocolSide::SERVER, Some(host));
            let mut trust = SecTrust::create_with_certificates(&chain, &[policy]).unwrap();
            trust
                .set_anchor_certificates(std::slice::from_ref(&root))
                .unwrap();
            trust.set_trust_anchor_certificates_only(true).unwrap();
            trust.set_network_fetch_allowed(false).unwrap();
            let result = trust.evaluate_with_error();
            assert_eq!(result.is_ok(), expected, "{host}: {result:?}");
        }
    }
    #[test]
    fn shell_loader_preserves_paths_and_user_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("A &' B");
        prepare_shell(&dir).unwrap();
        let variable = dir.join("env.d/HF_ENDPOINT");
        let value = "https://example.org/?a='b'&c=$(false)";
        atomic_write(
            &variable,
            shell_export("HF_ENDPOINT", value).unwrap().as_bytes(),
        )
        .unwrap();
        let script = dir.join("env.sh");
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", ". \"$1\" && printf '%s' \"$HF_ENDPOINT\"", "sh"])
            .arg(&script)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, value.as_bytes());
        std::fs::write(&script, "# my edits").unwrap();
        assert!(prepare_shell(&dir).is_err());
        assert_eq!(std::fs::read_to_string(script).unwrap(), "# my edits");
        assert!(shell_export("PATH", value).is_err());
    }
}
