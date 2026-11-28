use serde::Serialize;
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;

const MAX_RECORDS: usize = 60;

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
            target: target.into(),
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
