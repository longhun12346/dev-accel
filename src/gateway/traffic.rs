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
mod tests {
    use super::*;

    #[test]
    fn logs_never_contain_query_or_userinfo() {
        assert_eq!(
            redact_target("https://user:password@github.com/a?token=secret#fragment"),
            "https://github.com/a"
        );
        assert_eq!(redact_target("/v2/a?token=secret"), "/v2/a");
    }

    #[tokio::test]
    async fn test_traffic_log_ring_buffer_order_and_cap() {
        let log = TrafficLog::new();
        for i in 0..75 {
            log.push("GET", format!("/p/{i}"), "gh-proxy.com", true, 200, "test")
                .await;
        }
        let all = log.recent(100).await;
        assert_eq!(all.len(), MAX_RECORDS);
        assert_eq!(all[0].target, "/p/74");
        assert_eq!(all[MAX_RECORDS - 1].target, "/p/15");
    }
}
