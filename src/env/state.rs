use serde::{Deserialize, Serialize};
use std::path::Path;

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
    pub entries: Vec<TakeoverEntry>,
}

impl EnvStateSnapshot {
    pub fn save_to(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    pub fn load_from(path: &Path) -> anyhow::Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(path)?;
        Ok(Some(serde_json::from_str(&raw)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
