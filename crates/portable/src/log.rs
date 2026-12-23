//! Small durable, rotating application operation log; no report or credentials.
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

const LIMIT: u64 = 5 * 1024 * 1024;
const MAX_MESSAGE: usize = 2000;
#[derive(Clone)]
pub struct OperationLog {
    dir: PathBuf,
    inner: Arc<Mutex<Option<String>>>,
    limit: u64,
}
impl OperationLog {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            inner: Arc::new(Mutex::new(None)),
            limit: LIMIT,
        }
    }
    pub fn dir(&self) -> &Path {
        &self.dir
    }
    pub fn error(&self) -> Option<String> {
        self.inner.lock().ok().and_then(|s| s.clone())
    }
    pub fn record(&self, message: &str) -> bool {
        let Ok(mut state) = self.inner.lock() else {
            return false;
        };
        if state.is_some() {
            return false;
        }
        if let Err(e) = self.append(message) {
            *state = Some(e.to_string());
            return false;
        }
        true
    }
    pub fn panic_record(&self, message: &str) {
        // Panic can occur while another thread holds this mutex. Never deadlock.
        if let Ok(_guard) = self.inner.try_lock() {
            let _ = self.append(message);
        }
    }
    fn append(&self, message: &str) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let timestamp = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .unwrap_or_else(|_| "unknown-time".into());
        let line = format!(
            "{timestamp} {}\n",
            message
                .chars()
                .take(MAX_MESSAGE)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
        );
        let current = self.dir.join("operations.log");
        if fs::metadata(&current).map(|m| m.len()).unwrap_or(0) + line.len() as u64 > self.limit {
            let older = self.dir.join("operations.log.2");
            let previous = self.dir.join("operations.log.1");
            if older.exists() {
                fs::remove_file(&older)?;
            }
            if previous.exists() {
                fs::rename(previous, older)?;
            }
            if current.exists() {
                fs::rename(&current, self.dir.join("operations.log.1"))?;
            }
        }
        let mut file = OpenOptions::new().create(true).append(true).open(current)?;
        file.write_all(line.as_bytes())?;
        file.sync_data()?; // operation phase is durable even if the app crashes
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn appends_across_restarts_with_bounded_rotation() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("logs");
        let mut log = OperationLog::new(dir.clone());
        log.limit = 256;
        for i in 0..40 {
            assert!(log.record(&format!("phase {i} {}", "x".repeat(50))));
        }
        drop(log);
        let mut restarted = OperationLog::new(dir.clone());
        restarted.limit = 256;
        assert!(restarted.record("restart"));
        let entries: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 3);
        assert!(entries
            .into_iter()
            .all(|f| f.unwrap().metadata().unwrap().len() <= 256));
        assert!(fs::read_to_string(dir.join("operations.log"))
            .unwrap()
            .contains("restart"));
    }
    #[test]
    fn writes_serialized_lines_from_concurrent_workers() {
        let temp = tempfile::tempdir().unwrap();
        let log = OperationLog::new(temp.path().to_path_buf());
        std::thread::scope(|scope| {
            for worker in 0..3 {
                let log = log.clone();
                scope.spawn(move || {
                    for n in 0..20 {
                        assert!(log.record(&format!("worker {worker} step {n}\nsecond line")));
                    }
                });
            }
        });
        let contents = fs::read_to_string(temp.path().join("operations.log")).unwrap();
        assert_eq!(contents.lines().count(), 60);
        assert!(contents.lines().all(|line| line.contains("second line")));
    }
    #[test]
    fn errors_are_visible_without_panicking() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("not-a-directory");
        fs::write(&file, b"fixture").unwrap();
        let log = OperationLog::new(file);
        assert!(!log.record("start"));
        assert!(log.error().is_some());
    }
}
