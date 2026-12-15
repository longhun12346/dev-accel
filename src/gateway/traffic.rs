use serde::Serialize;
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;

const MAX_RECORDS: usize = 60;

pub(crate) fn redact_target(target: &str) -> String {
    if let Ok(mut url) = reqwest::Url::parse(target) {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.set_query(None);
        url.set_fragment(None);
        return url.to_string();
    }
    if target.contains("://") {
        // Invalid URLs cannot safely be partially parsed; never echo a
        // malformed authority containing credentials into diagnostics.
        return "<invalid URL>".into();
    }
    target.split(['?', '#']).next().unwrap_or("").to_owned()
}

#[derive(Debug, Clone, Serialize)]
pub struct TrafficRecord {
    pub ts_secs: u64,
    pub method: String,
    pub target: String,
    pub via: String,
    pub accelerated: bool,
    pub status: u16,
    pub note: String,
    /// 直连请求实际命中的选路 IP（未启用选路时为 `None`）。
    /// 没有它，日志只能看到「DIRECT」，看不出走的是哪个地址。
    pub ip: Option<String>,
}

/// 内存环形缓冲区，记录最近的转发请求供 Web 面板实时展示
pub struct TrafficLog {
    records: RwLock<VecDeque<TrafficRecord>>,
}

impl Default for TrafficLog {
    fn default() -> Self {
        Self::new()
    }
}

impl TrafficLog {
    pub fn new() -> Self {
        Self {
            records: RwLock::new(VecDeque::with_capacity(MAX_RECORDS)),
        }
    }

    pub async fn push(
        &self,
        method: &str,
        target: impl Into<String>,
        via: impl Into<String>,
        accelerated: bool,
        status: u16,
        note: impl Into<String>,
    ) {
        self.push_with_ip(method, target, via, accelerated, status, note, None)
            .await;
    }

    /// 带选路 IP 的记录。直连路径用这个，把「DIRECT」细化成「DIRECT @ 140.82.x.x」。
    #[allow(clippy::too_many_arguments)]
    pub async fn push_with_ip(
        &self,
        method: &str,
        target: impl Into<String>,
        via: impl Into<String>,
        accelerated: bool,
        status: u16,
        note: impl Into<String>,
        ip: Option<String>,
    ) {
        let ts_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let rec = TrafficRecord {
            ts_secs,
            method: method.to_string(),
            target: redact_target(&target.into()),
            via: via.into(),
            accelerated,
            status,
            note: note.into(),
            ip,
        };
        let mut guard = self.records.write().await;
        if guard.len() >= MAX_RECORDS {
            guard.pop_back();
        }
        guard.push_front(rec);
    }

    pub async fn recent(&self, limit: usize) -> Vec<TrafficRecord> {
        let guard = self.records.read().await;
        guard.iter().take(limit).cloned().collect()
    }
}

#[cfg(test)]
#[path = "traffic_tests.rs"]
mod tests;
