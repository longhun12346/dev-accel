use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;

static ATOMIC_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 单项外部配置接管快照：
/// 仅当还原时当前系统值仍等于 `applied_value` 才执行回滚，绝不覆盖用户在运行期间手工做出的新修改。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TakeoverEntry {
    /// 配置项标识（如 `git:http.https://github.com.proxy`、`wininet:AutoConfigURL`、`docker:registry-mirrors`）
    pub key: String,
    /// 接管前的原始值（None 表示原本不存在）
    pub original_value: Option<String>,
    /// 本程序写入的值
    pub applied_value: String,
}

impl TakeoverEntry {
    /// 判断是否允许安全回滚（当前值仍等于本程序写入的值）
    pub fn can_safely_restore(&self, current_value: Option<&str>) -> bool {
        current_value == Some(self.applied_value.as_str())
    }
}

/// 持久化在本地的接管状态快照（供正常退出与看门狗异常恢复使用）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EnvStateSnapshot {
    pub pid: u32,
    /// Linux 上记录进程启动时间（clock ticks），用于识别 PID 复用；其他平台为 None
    #[serde(default)]
    pub pid_start: Option<u64>,
    pub entries: Vec<TakeoverEntry>,
}

impl EnvStateSnapshot {
    /// Write-ahead journal + compensating rollback. Never mutate external state
    /// if the durable original cannot be recorded.
    pub(crate) fn takeover(
        &mut self,
        path: &Path,
        entry: TakeoverEntry,
        apply: impl FnOnce() -> anyhow::Result<()>,
        restore: impl FnMut(&TakeoverEntry) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        if self.entries.iter().any(|e| e.key == entry.key) {
            return Ok(());
        }
        let key = entry.key.clone();
        self.entries.push(entry);
        if let Err(error) = self.persist(path) {
            self.entries.pop();
            return Err(error);
        }
        if let Err(error) = apply() {
            self.restore_selected(path, |id| id == key, restore)?;
            return Err(error);
        }
        Ok(())
    }
    pub fn save_to(&self, path: &Path) -> anyhow::Result<()> {
        atomic_write(path, &serde_json::to_vec_pretty(self)?)
    }

    pub fn persist(&self, path: &Path) -> anyhow::Result<()> {
        if !self.entries.is_empty() {
            return self.save_to(path);
        }
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn restore_selected(
        &mut self,
        path: &Path,
        selected: impl Fn(&str) -> bool,
        mut restore: impl FnMut(&TakeoverEntry) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        let mut errors = Vec::new();
        self.entries.retain(|entry| {
            if !selected(&entry.key) {
                return true;
            }
            match restore(entry) {
                Ok(_) => false, // restored or changed by the user
                Err(e) => {
                    errors.push(format!("{}: {e}", entry.key));
                    true
                }
            }
        });
        self.persist(path)?;
        anyhow::ensure!(
            errors.is_empty(),
            "配置还原失败，已保留快照供重试：{}",
            errors.join(", ")
        );
        Ok(())
    }

    pub fn load_from(path: &Path) -> anyhow::Result<Option<Self>> {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        Ok(Some(serde_json::from_str(&raw)?))
    }
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let _guard = ATOMIC_WRITE_LOCK
        .lock()
        .expect("atomic write mutex poisoned");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    use std::io::Write;
    // Same filesystem for atomic replacement. On Unix the temporary inode
    // starts private (0600), including when it holds a key or dashboard token.
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let temp = file.into_temp_path();
        let mut source: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut target: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let moved = unsafe {
            MoveFileExW(
                source.as_mut_ptr(),
                target.as_mut_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        anyhow::ensure!(moved != 0, "failed to replace {}", path.display());
        std::mem::forget(temp);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        file.persist(path)?;
        // Persist the rename as well as the contents before external mutation.
        std::fs::File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_precedes_write_and_compensates_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut snapshot = EnvStateSnapshot::default();
        let entry = TakeoverEntry {
            key: "test".into(),
            original_value: Some("old".into()),
            applied_value: "new".into(),
        };
        let restored = std::cell::Cell::new(false);
        assert!(snapshot
            .takeover(
                &path,
                entry.clone(),
                || {
                    assert_eq!(
                        EnvStateSnapshot::load_from(&path)?.unwrap().entries,
                        vec![entry.clone()]
                    );
                    anyhow::bail!("partial write failed")
                },
                |_| {
                    restored.set(true);
                    Ok(true)
                }
            )
            .is_err());
        assert!(restored.get());
        assert!(snapshot.entries.is_empty());
        assert!(!path.exists());
        let bad = dir.path().join("file");
        std::fs::write(&bad, "").unwrap();
        assert!(snapshot
            .takeover(
                &bad.join("state.json"),
                entry,
                || panic!("must not write"),
                |_| Ok(true)
            )
            .is_err());
        assert!(snapshot.entries.is_empty());
    }

    #[test]
    fn partial_restore_survives_restart_and_retries_only_pending_entries() {
        let path =
            std::env::temp_dir().join(format!("dev-accel-restore-{}.json", rand::random::<u64>()));
        let mut snap = EnvStateSnapshot {
            pid: 42,
            pid_start: None,
            entries: ["done", "user-edited", "locked", "other"]
                .map(|key| TakeoverEntry {
                    key: key.into(),
                    original_value: Some("before".into()),
                    applied_value: "after".into(),
                })
                .to_vec(),
        };
        snap.save_to(&path).unwrap();
        let result = snap.restore_selected(
            &path,
            |key| key != "other",
            |entry| match entry.key.as_str() {
                "done" => Ok(true),
                "user-edited" => Ok(false),
                "locked" => anyhow::bail!("temporarily locked"),
                _ => unreachable!(),
            },
        );
        assert!(result.unwrap_err().to_string().contains("locked"));
        let mut pending = EnvStateSnapshot::load_from(&path).unwrap().unwrap();
        assert_eq!(
            pending
                .entries
                .iter()
                .map(|e| e.key.as_str())
                .collect::<Vec<_>>(),
            ["locked", "other"]
        );
        pending
            .restore_selected(
                &path,
                |_| true,
                |e| {
                    assert_eq!(e.original_value.as_deref(), Some("before"));
                    Ok(true)
                },
            )
            .unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn test_safe_restore_guard() {
        let entry = TakeoverEntry {
            key: "git:http.https://github.com.proxy".into(),
            original_value: None,
            applied_value: "http://127.0.0.1:18080".into(),
        };

        // 当前值仍为程序写入值 -> 允许还原
        assert!(entry.can_safely_restore(Some("http://127.0.0.1:18080")));
        // 用户在运行期间改成了自定义代理 -> 禁止覆盖
        assert!(!entry.can_safely_restore(Some("http://127.0.0.1:7890")));
        // 已被用户清空 -> 无需还原
        assert!(!entry.can_safely_restore(None));
    }
}
