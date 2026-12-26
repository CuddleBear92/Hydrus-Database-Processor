//! Bounded named operation events, excluding repeated read/heartbeat samples.
use hydrus_recovery::Progress;
use serde::Serialize;
use serde_json::{json, Value};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
#[derive(Serialize)]
struct Phase {
    elapsed_ms: u64,
    database: Option<String>,
    status: Option<String>,
    label: String,
}
#[derive(Default)]
pub struct Phases {
    events: Vec<Phase>,
    omitted: usize,
}
impl Phases {
    pub fn observe(&mut self, p: &Progress, elapsed_ms: u64) {
        if p.heartbeat
            || p.coverage_only
            || p.bytes_total.is_some()
            || p.pages_total.is_some()
            || p.tables_done.is_some()
        {
            return;
        }
        // Avoid making an exported report grow with millions of progress samples.
        if self.events.len() >= 4096 {
            self.omitted += 1;
            return;
        }
        self.events.push(Phase {
            elapsed_ms,
            database: p.database.clone(),
            status: p.status.clone(),
            label: p.message.clone(),
        });
    }
    pub fn add_to(
        &self,
        report: &mut Value,
        preview: u64,
        started_at: u64,
        started: Instant,
        operation: &str,
    ) {
        report["processor_preview"] = json!(preview);
        report["operation_name"] = json!(operation);
        report["operation_started_unix_ms"] = json!(started_at);
        report["operation_completed_unix_ms"] = json!(unix_ms());
        report["operation_elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
        report["operation_phases"] = json!(self.events);
        report["operation_phases_omitted"] = json!(self.omitted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn named_phases_are_recorded_but_heartbeats_are_not() {
        let mut phases = Phases::default();
        let mut p = Progress {
            message: "PRAGMA integrity_check(50)".into(),
            bytes_done: None,
            bytes_total: None,
            pages_done: None,
            pages_total: None,
            coverage_bytes_done: None,
            coverage_bytes_total: None,
            tables_done: None,
            tables_total: None,
            coverage_only: false,
            database: Some("client.db".into()),
            status: Some("checking".into()),
            heartbeat: false,
        };
        phases.observe(&p, 5);
        p.heartbeat = true;
        phases.observe(&p, 10);
        p.heartbeat = false;
        p.status = Some("ok".into());
        p.message = "Complete".into();
        phases.observe(&p, 20);
        let mut r = json!({"check":"integrity_check"});
        phases.add_to(&mut r, 14, 1234, Instant::now(), "Offline inspection");
        assert_eq!(r["processor_preview"], 14);
        assert_eq!(r["operation_started_unix_ms"], 1234);
        assert!(r["operation_completed_unix_ms"].as_u64().unwrap() >= 1234);
        assert_eq!(r["operation_phases"].as_array().unwrap().len(), 2);
        assert_eq!(r["operation_phases"][1]["elapsed_ms"], 20);
    }
}
