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
    let mut file = std::io::BufReader::new(std::fs::File::open(path)?);
    let der = rustls_pemfile::certs(&mut file)
        .next()
        .transpose()?
        .context("missing root CA")?;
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
    fn open(write: bool) -> Result<Self> {
        let mut authorization = ptr::null_mut();
        if write {
            use security_framework::authorization::{AuthorizationItemSetBuilder, Flags};
            let rights = AuthorizationItemSetBuilder::new()
                .add_right("system.preferences.network")?
                .build();
            // SAFETY: rights storage and output pointer live through the call.
            let status = unsafe {
                security_framework_sys::authorization::AuthorizationCreate(
                    &rights.set,
                    ptr::null(),
                    (Flags::INTERACTION_ALLOWED | Flags::EXTEND_RIGHTS).bits(),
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
        Ok(Self {
            preferences: unsafe { SCPreferences::wrap_under_create_rule(raw) },
            authorization,
        })
    }
    fn services(&self) -> Vec<String> {
        SCNetworkService::get_services(&self.preferences)
            .iter()
            // system-configuration 0.8.0's enabled() inverts Apple's Boolean.
            .filter(|s| unsafe { net::SCNetworkServiceGetEnabled(s.as_concrete_TypeRef()) != 0 })
            .filter_map(|s| s.id().map(|id| id.to_string()))
            .collect()
    }
    fn protocol(&self, id: &str) -> Result<CFType> {
        let id = CFString::new(id);
        // SAFETY: preference session owns configuration; copy results are retained and released.
        let raw = unsafe {
            net::SCNetworkServiceCopy(
                self.preferences.as_concrete_TypeRef(),
                id.as_concrete_TypeRef(),
            )
        };
        ensure!(!raw.is_null(), "network service removed");
        let service = unsafe { SCNetworkService::wrap_under_create_rule(raw) };
        let kind = CFString::new("Proxies");
        let protocol = unsafe {
            net::SCNetworkServiceCopyProtocol(
                service.as_concrete_TypeRef(),
                kind.as_concrete_TypeRef(),
            )
        };
        ensure!(!protocol.is_null(), "service has no proxy protocol");
        Ok(unsafe { CFType::wrap_under_create_rule(protocol.cast()) })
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
pub fn apply_github(snapshot: &mut EnvStateSnapshot, port: u16) -> Result<()> {
    let session = NetworkSession::open(true)?;
    let services = session.services();
    ensure!(!services.is_empty(), "没有可用的网络服务");
    for id in services {
        let key = format!("macos:pac:{id}");
        if snapshot.entries.iter().any(|e| e.key == key) {
            continue;
        }
        let protocol = session.protocol(&id)?;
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
        // Persist before applying privileged changes, including partially completed sessions.
        snapshot.entries.push(entry);
        snapshot.persist(&default_state_path())?;
        session.set_config(&protocol, &config)?;
        session.commit()?;
    }
    Ok(())
}
pub fn restore(entry: &TakeoverEntry) -> Option<Result<bool>> {
    entry.key.strip_prefix("macos:pac:").map(|id| {
        (|| {
            let session = NetworkSession::open(false)?;
            let protocol = session.protocol(id)?;
            let config = session.config(&protocol)?;
            if !entry.can_safely_restore(Some(&serde_json::to_string(&pac_fields(&config)?)?)) {
                return Ok(false);
            }
            let session = NetworkSession::open(true)?;
            let protocol = session.protocol(id)?;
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
            dictionary.extend(original);
            session.set_config(&protocol, &config)?;
            session.commit()?;
            Ok(true)
        })()
    })
}
pub fn proxy_url() -> Result<Option<String>> {
    let session = NetworkSession::open(false)?;
    for id in session.services() {
        let config = session.config(&session.protocol(&id)?)?;
        if let Some(url) = config
            .as_dictionary()
            .and_then(|d| d.get(PAC_KEYS[1]))
            .and_then(Value::as_string)
        {
            return Ok(Some(url.into()));
        }
    }
    Ok(None)
}
pub fn global_proxy_enabled() -> bool {
    let Ok(session) = NetworkSession::open(false) else {
        return false;
    };
    session.services().iter().any(|id| {
        session
            .protocol(id)
            .and_then(|p| session.config(&p))
            .ok()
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

fn env_path() -> PathBuf {
    default_app_data_dir().join("environment.json")
}
fn environment() -> Result<BTreeMap<String, String>> {
    match std::fs::read(env_path()) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(e) => Err(e.into()),
    }
}
fn allowed_env(name: &str) -> Result<()> {
    ensure!(
        matches!(
            name,
            "HF_ENDPOINT" | "RUSTUP_DIST_SERVER" | "RUSTUP_UPDATE_ROOT" | "UV_DEFAULT_INDEX"
        ),
        "unsupported managed environment variable"
    );
    Ok(())
}
fn launchctl(args: &[&str]) -> Result<String> {
    let output = silent_command("/bin/launchctl").args(args).output()?;
    ensure!(
        output.status.success(),
        "launchctl failed ({})",
        output.status
    );
    Ok(String::from_utf8(output.stdout)?
        .trim_end_matches('\n')
        .into())
}
pub fn get_user_env(name: &str) -> Result<Option<String>> {
    allowed_env(name)?;
    let value = launchctl(&["getenv", name])?;
    Ok((!value.is_empty()).then_some(value))
}
fn write_environment(values: &BTreeMap<String, String>) -> Result<()> {
    let mut text =
        String::from("# Managed by dev-accel; source this file in new terminal sessions.\n");
    for (key, value) in values {
        text.push_str(&format!("export {key}={}\n", shlex::try_quote(value)?));
    }
    atomic_write(&env_path(), &serde_json::to_vec_pretty(values)?)?;
    atomic_write(&default_app_data_dir().join("env.sh"), text.as_bytes())
}
pub fn apply_user_env(name: &str, value: &str) -> Result<TakeoverEntry> {
    allowed_env(name)?;
    let original = get_user_env(name)?;
    let entry = TakeoverEntry {
        key: format!("env:{name}"),
        original_value: original,
        applied_value: value.into(),
    };
    launchctl(&["setenv", name, value])?;
    let mut values = environment()?;
    values.insert(name.into(), value.into());
    if let Err(e) = write_environment(&values) {
        match &entry.original_value {
            Some(old) => {
                launchctl(&["setenv", name, old])?;
            }
            None => {
                launchctl(&["unsetenv", name])?;
            }
        }
        return Err(e);
    }
    Ok(entry)
}
pub fn restore_user_env(entry: &TakeoverEntry) -> Result<bool> {
    let name = entry.key.strip_prefix("env:").context("invalid env key")?;
    if !entry.can_safely_restore(get_user_env(name)?.as_deref()) {
        return Ok(false);
    }
    match &entry.original_value {
        Some(old) => {
            launchctl(&["setenv", name, old])?;
        }
        None => {
            launchctl(&["unsetenv", name])?;
        }
    }
    let mut values = environment()?;
    values.remove(name);
    write_environment(&values)?;
    Ok(true)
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
}
