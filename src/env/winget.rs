use crate::env::state::{atomic_write, TakeoverEntry};
use anyhow::{Context, Result};
use jsonc_parser::cst::{CstObject, CstRootNode};
use std::path::{Path, PathBuf};

/// `winget` settings.json 默认路径
pub fn default_winget_settings_path() -> PathBuf {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    local_app_data
        .join("Packages")
        .join("Microsoft.DesktopAppInstaller_8wekyb3d8bbwe")
        .join("LocalState")
        .join("settings.json")
}

struct Settings {
    root: CstRootNode,
    bom: bool,
}

impl Settings {
    fn read(path: &Path) -> Result<Self> {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                r#"{"$schema":"https://aka.ms/winget-settings.schema.json"}"#.into()
            }
            Err(e) => return Err(e.into()),
        };
        let text = raw.trim_start_matches('\u{feff}');
        Ok(Self {
            root: CstRootNode::parse(text, &Default::default())?,
            bom: text.len() != raw.len(),
        })
    }

    fn object(&self) -> Result<CstObject> {
        self.root
            .object_value()
            .context("winget settings root must be an object")
    }

    fn downloader(&self) -> Result<Option<String>> {
        let Some(network) = self.object()?.get("network") else {
            return Ok(None);
        };
        let network = network
            .object_value()
            .context("network must be an object")?;
        let Some(prop) = network.get("downloader") else {
            return Ok(None);
        };
        let value = prop
            .value()
            .and_then(|v| v.as_string_lit())
            .context("downloader must be a string")?;
        Ok(Some(value.decoded_value().map_err(|e| {
            anyhow::anyhow!("invalid downloader: {e:?}")
        })?))
    }

    fn write(&self, path: &Path, downloader: Option<&str>) -> Result<()> {
        let network = self
            .object()?
            .object_value_or_create("network")
            .context("network must be an object")?;
        match (network.get("downloader"), downloader) {
            (Some(prop), Some(value)) => prop.set_value(value.into()),
            (None, Some(value)) => {
                network.append("downloader", value.into());
            }
            (Some(prop), None) => prop.remove(),
            (None, None) => return Ok(()),
        }
        let mut output = String::new();
        if self.bom {
            output.push('\u{feff}');
        }
        output.push_str(&self.root.to_string());
        atomic_write(path, output.as_bytes())
    }
}

pub fn get_winget_downloader(path: &Path) -> Result<Option<String>> {
    Settings::read(path)?.downloader()
}

pub fn apply_winget_wininet(path: &Path) -> Result<TakeoverEntry> {
    let settings = Settings::read(path)?;
    let original_value = settings.downloader()?;
    settings.write(path, Some("wininet"))?;
    Ok(TakeoverEntry {
        key: "winget:network.downloader".into(),
        original_value,
        applied_value: "wininet".into(),
    })
}

pub fn restore_winget_downloader(path: &Path, entry: &TakeoverEntry) -> Result<bool> {
    let settings = Settings::read(path)?;
    if !entry.can_safely_restore(settings.downloader()?.as_deref()) {
        return Ok(false);
    }
    settings.write(path, entry.original_value.as_deref())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonc_takeover_preserves_unrelated_bytes() {
        let jsonc = r#"{
            // comment line
            "$schema": "https://aka.ms/winget-settings.schema.json",
            /* block comment */
            "network": {
                "downloader": "do"
            }
        }"#;
        let jsonc = format!("\u{feff}{}", jsonc.replace('\n', "\r\n"));
        let tmp = std::env::temp_dir().join(format!("dev_accel_wg_{}.json", std::process::id()));
        std::fs::write(&tmp, &jsonc).unwrap();

        assert_eq!(get_winget_downloader(&tmp).unwrap().as_deref(), Some("do"));

        let entry = apply_winget_wininet(&tmp).unwrap();
        assert_eq!(entry.original_value.as_deref(), Some("do"));
        assert_eq!(
            get_winget_downloader(&tmp).unwrap().as_deref(),
            Some("wininet")
        );

        assert!(restore_winget_downloader(&tmp, &entry).unwrap());
        assert_eq!(get_winget_downloader(&tmp).unwrap().as_deref(), Some("do"));

        assert_eq!(std::fs::read_to_string(&tmp).unwrap(), jsonc);
        let _ = std::fs::remove_file(&tmp);
    }
}
