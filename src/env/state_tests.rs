use super::*;

#[test]
fn journal_precedes_write_and_compensates_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.json");
    let mut snapshot = EnvStateSnapshot::default();
    let entry = TakeoverEntry {
        key: "test".into(),
        original_value: Some("old".into()),
        target: None,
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
                target: None,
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
        target: None,
        applied_value: "http://127.0.0.1:18080".into(),
    };

    // 当前值仍为程序写入值 -> 允许还原
    assert!(entry.can_safely_restore(Some("http://127.0.0.1:18080")));
    // 用户在运行期间改成了自定义代理 -> 禁止覆盖
    assert!(!entry.can_safely_restore(Some("http://127.0.0.1:7890")));
    // 已被用户清空 -> 无需还原
    assert!(!entry.can_safely_restore(None));
}
