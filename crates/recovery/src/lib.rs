//! Hydrus copy-first recovery engine, independent of Tauri or any UI.
mod cache_repair;
mod read_coverage;
mod targeted;
use base64::{engine::general_purpose::STANDARD, Engine};
use read_coverage::{Coverage, TrackingVfs};
use rusqlite::{params, types::ValueRef, Connection, OpenFlags, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
pub use cache_repair::{repair_cache, CacheRepairRequest};
pub use targeted::{
    diagnostic_source_link, inspect_targets, resolve_check_targets, ResolveRequest, TargetRequest,
};

pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
const DBS: [&str; 4] = [
    "client.db",
    "client.master.db",
    "client.mappings.db",
    "client.caches.db",
];
const CORE: [&str; 3] = [DBS[0], DBS[1], DBS[2]];
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];
const WARNING: &str = "SQLite checks cannot establish Hydrus usability or absence of data loss.";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub message: String,
    pub bytes_done: Option<u64>,
    pub bytes_total: Option<u64>,
    pub pages_done: Option<u64>,
    pub pages_total: Option<u64>,
    pub coverage_bytes_done: Option<u64>,
    pub coverage_bytes_total: Option<u64>,
    pub tables_done: Option<u64>,
    pub tables_total: Option<u64>,
    pub coverage_only: bool,
    pub database: Option<String>,
    pub status: Option<String>,
    /// True only when SQLite actually called its progress handler.
    pub heartbeat: bool,
}
#[derive(Clone)]
pub struct Job {
    pub cancelled: Arc<AtomicBool>,
    progress: Arc<dyn Fn(Progress) + Send + Sync>,
    database: Option<String>,
    worker: Option<usize>,
    coverage: Option<Arc<Coverage>>,
    vfs: Option<String>,
}
impl Job {
    pub fn new(
        cancelled: Arc<AtomicBool>,
        progress: impl Fn(Progress) + Send + Sync + 'static,
    ) -> Self {
        Self {
            cancelled,
            progress: Arc::new(progress),
            database: None,
            worker: None,
            coverage: None,
            vfs: None,
        }
    }
    pub fn silent() -> Self {
        Self::new(Arc::new(AtomicBool::new(false)), |_| {})
    }
    fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Cancelled; partial output has not been validated.",
            )
            .into());
        }
        Ok(())
    }
    fn for_database(&self, name: &str) -> Self {
        Self {
            database: Some(name.to_owned()),
            ..self.clone()
        }
    }
    fn say(&self, message: impl Into<String>) {
        self.event(message, self.database.as_ref().map(|_| "checking"), false);
    }
    fn mark(&self, status: &str, message: impl Into<String>) {
        self.event(message, Some(status), false);
    }
    fn event(&self, message: impl Into<String>, status: Option<&str>, heartbeat: bool) {
        let message = message.into();
        let message = self
            .worker
            .map_or_else(|| message.clone(), |n| format!("Worker {n} · {message}"));
        let coverage = self.coverage.as_ref().map(|c| c.snapshot());
        (self.progress)(Progress {
            message,
            bytes_done: None,
            bytes_total: None,
            pages_done: None,
            pages_total: None,
            coverage_bytes_done: coverage.map(|p| p.0),
            coverage_bytes_total: coverage.map(|p| p.1),
            tables_done: None,
            tables_total: None,
            coverage_only: false,
            database: self.database.clone(),
            status: status.map(str::to_owned),
            heartbeat,
        });
    }
    fn coverage_sample(&self, done: u64, total: u64) {
        (self.progress)(Progress {
            message: "Unique SQLite pages read".into(),
            bytes_done: None,
            bytes_total: None,
            pages_done: None,
            pages_total: None,
            coverage_bytes_done: Some(done),
            coverage_bytes_total: Some(total),
            tables_done: None,
            tables_total: None,
            coverage_only: true,
            database: self.database.clone(),
            status: None,
            heartbeat: false,
        });
    }
    fn table_progress(&self, message: String, done: usize, total: usize) {
        let coverage = self.coverage.as_ref().map(|c| c.snapshot());
        (self.progress)(Progress {
            message: self
                .worker
                .map_or_else(|| message.clone(), |n| format!("Worker {n} · {message}")),
            bytes_done: None,
            bytes_total: None,
            pages_done: None,
            pages_total: None,
            coverage_bytes_done: coverage.map(|p| p.0),
            coverage_bytes_total: coverage.map(|p| p.1),
            tables_done: Some(done as u64),
            tables_total: Some(total as u64),
            coverage_only: false,
            database: self.database.clone(),
            status: Some("checking".into()),
            heartbeat: false,
        });
    }
    fn copy_progress(&self, message: String, done: u64, total: u64) {
        (self.progress)(Progress {
            message,
            bytes_done: Some(done),
            bytes_total: Some(total),
            pages_done: None,
            pages_total: None,
            coverage_bytes_done: None,
            coverage_bytes_total: None,
            tables_done: None,
            tables_total: None,
            coverage_only: false,
            database: self.database.clone(),
            status: None,
            heartbeat: false,
        });
    }
    fn page_progress(&self, message: String, done: u64, total: u64) {
        (self.progress)(Progress {
            message,
            bytes_done: None,
            bytes_total: None,
            pages_done: Some(done),
            pages_total: Some(total),
            coverage_bytes_done: None,
            coverage_bytes_total: None,
            tables_done: None,
            tables_total: None,
            coverage_only: false,
            database: self.database.clone(),
            status: None,
            heartbeat: false,
        });
    }
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectRequest {
    pub source: PathBuf,
    pub full: bool,
    pub offline_confirmed: bool,
    #[serde(default = "one_worker")]
    pub workers: usize,
    #[serde(default)]
    pub parallel_tables: bool,
    #[serde(default = "default_cache_mib")]
    pub cache_mib: usize,
}
fn default_cache_mib() -> usize {
    512
}
#[derive(Clone, Copy)]
struct ParallelCheck {
    workers: usize,
    cache_mib: usize,
}
fn one_worker() -> usize {
    1
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoverRequest {
    pub source: PathBuf,
    pub output: PathBuf,
    pub offline_confirmed: bool,
    pub export_metadata: bool,
    #[serde(default)]
    pub allow_low_space: bool,
}
#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    identity: (u64, u64),
}
fn stamp(m: &fs::Metadata) -> Result<Stamp> {
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        (m.dev(), m.ino())
    };
    #[cfg(not(unix))]
    let identity = (0, 0);
    Ok(Stamp {
        len: m.len(),
        modified: m.modified()?,
        created: m.created().ok(),
        identity,
    })
}
fn inventory(root: &Path) -> Result<BTreeMap<String, Stamp>> {
    let mut out = BTreeMap::new();
    for db in DBS {
        for name in std::iter::once(db.to_owned()).chain(SIDECARS.map(|s| format!("{db}{s}"))) {
            let meta = match fs::symlink_metadata(root.join(&name)) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            #[cfg(windows)]
            let reparse = {
                use std::os::windows::fs::MetadataExt;
                meta.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let reparse = false;
            if !meta.is_file() || meta.file_type().is_symlink() || reparse {
                return Err(format!("Refusing non-regular database member: {name}").into());
            }
            out.insert(name, stamp(&meta)?);
        }
    }
    Ok(out)
}
fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let units = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let mut size = bytes as f64 / 1024.0;
    let mut i = 0;
    while size >= 1024.0 && i + 1 < units.len() {
        size /= 1024.0;
        i += 1;
    }
    format!("{size:.1} {}", units[i])
}
fn core_member(name: &str) -> bool {
    CORE.iter()
        .any(|c| name == *c || SIDECARS.iter().any(|s| name == format!("{c}{s}")))
}
fn root(path: &Path) -> Result<PathBuf> {
    let path = dunce::canonicalize(path)?;
    if !path.is_dir() {
        return Err("Choose an extracted Hydrus database directory, not an archive.".into());
    }
    Ok(path)
}
fn uri(path: &Path, immutable: bool) -> Result<String> {
    let path = dunce::canonicalize(path)?;
    let mut url = url::Url::from_file_path(path).map_err(|_| "Invalid SQLite file path")?;
    url.query_pairs_mut().append_pair("mode", "ro");
    if immutable {
        url.query_pairs_mut().append_pair("immutable", "1");
    }
    Ok(url.to_string())
}
fn reader(path: &Path, job: &Job, immutable: bool) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let location = uri(path, immutable)?;
    let mut c = match job.vfs.as_deref().filter(|_| immutable) {
        Some(vfs) => Connection::open_with_flags_and_vfs(location, flags, vfs)?,
        None => Connection::open_with_flags(location, flags)?,
    };
    if job.vfs.is_some() {
        c.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA mmap_size=0;")?;
    }
    c.busy_timeout(Duration::from_secs(2))?;
    c.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
    let heartbeat = if job.database.is_some() {
        job.clone()
    } else {
        job.for_database(&path.file_name().unwrap_or_default().to_string_lossy())
    };
    let mut last = Instant::now();
    let mut instructions = 0u64;
    c.progress_handler(10000, Some(move || {
        instructions = instructions.saturating_add(10000);
        if last.elapsed() >= Duration::from_secs(5) {
            heartbeat.event(format!("SQLite is active · approx. {} VM instructions since opening this connection", instructions), None, true);
            last = Instant::now();
        }
        heartbeat.cancelled.load(Ordering::Relaxed)
    }))?;
    Ok(c)
}
fn query<T>(
    db: &Connection,
    sql: &str,
    f: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut s = db.prepare(sql)?;
    let rows = s.query_map([], f)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
fn scalar(db: &Connection, sql: &str) -> Result<i64> {
    Ok(db.query_row(sql, [], |r| r.get(0))?)
}
fn tables(db: &Connection, schema: &str) -> Result<BTreeSet<String>> {
    Ok(query(
        db,
        &format!("SELECT name FROM {schema}.sqlite_schema WHERE type='table'"),
        |r| r.get(0),
    )?
    .into_iter()
    .collect())
}
fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
fn numbered(name: &str, prefix: &str) -> Option<i64> {
    let tail = name.strip_prefix(prefix)?;
    if tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    tail.parse().ok()
}
fn integrity(db: &Connection, full: bool) -> Result<Vec<String>> {
    query(
        db,
        if full {
            "PRAGMA integrity_check(50)"
        } else {
            "PRAGMA quick_check(50)"
        },
        |r| r.get(0),
    )
}
/// A whole-file quick check covers page allocation and freelist structure.
/// Individual table checks add index/constraint checks on independent read-only
/// connections. Keep this report distinct from SQLite's native full check.
fn parallel_integrity(
    path: &Path,
    db: &Connection,
    options: ParallelCheck,
    job: &Job,
) -> Result<Vec<String>> {
    let cache_kib = (options.cache_mib * 1024 / (options.workers + 1)) as i64;
    db.pragma_update(None, "cache_size", -cache_kib)?;
    job.say("Parallel integrity · PRAGMA quick_check(50)");
    let quick = integrity(db, false)?;
    job.check()?;
    if !ok(&quick) {
        return Ok(quick
            .into_iter()
            .map(|s| format!("Whole-file quick check: {s}"))
            .collect());
    }
    let names: Vec<_> = tables(db, "main")?.into_iter().collect();
    let total = names.len();
    let workers = options.workers.min(total);
    job.table_progress(format!("Whole-file quick check passed; {total} tables, {workers} parallel workers, {} MiB SQLite page-cache budget.", options.cache_mib),0,total);
    let next = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    let errors = thread::scope(|scope| -> Result<Vec<String>> {
        let mut handles = Vec::new();
        for worker in 1..=workers {
            let names = &names;
            let next = &next;
            let completed = &completed;
            handles.push(scope.spawn(move || -> Result<Vec<String>> {
                let worker_job = Job {
                    worker: Some(worker),
                    ..job.clone()
                };
                let conn = reader(path, &worker_job, true)?;
                conn.pragma_update(None, "cache_size", -cache_kib)?;
                let mut errors = Vec::new();
                loop {
                    job.check()?;
                    let Some(name) = names.get(next.fetch_add(1, Ordering::Relaxed)) else {
                        break;
                    };
                    worker_job.say(format!("Checking table and indexes: SELECT integrity_check FROM pragma_integrity_check(?1), table {name}"));
                    // Bound table names as values, never interpolate an untrusted schema.
                    let result = (|| -> Result<Vec<String>> {
                        let mut stmt =
                            conn.prepare("SELECT integrity_check FROM pragma_integrity_check(?1)")?;
                        let rows = stmt
                            .query_map([name], |r| r.get::<_, String>(0))?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        Ok(rows)
                    })();
                    job.check()?;
                    match result {
                        Ok(rows) if ok(&rows) => {}
                        Ok(rows) => {
                            if rows.iter().all(|r| r == "ok") && errors.len() < 50 {
                                errors.push(format!("{name}: invalid integrity result"));
                            }
                            for error in rows
                                .into_iter()
                                .filter(|s| s != "ok")
                                .take(50usize.saturating_sub(errors.len()))
                            {
                                errors.push(format!("{name}: {error}"));
                            }
                        }
                        Err(e) => {
                            if errors.len() < 50 {
                                errors.push(format!("{name}: {e}"));
                            }
                        }
                    }
                    let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
                    worker_job.table_progress(
                        format!("Table checks finished {done}/{total}: {name}"),
                        done,
                        total,
                    );
                }
                Ok(errors)
            }));
        }
        let mut errors = Vec::new();
        for handle in handles {
            let rows = handle
                .join()
                .map_err(|_| "Table inspection worker stopped unexpectedly")??;
            errors.extend(rows.into_iter().take(50usize.saturating_sub(errors.len())));
        }
        Ok(errors)
    })?;
    job.check()?;
    if completed.load(Ordering::Relaxed) != total {
        return Err("Not all table integrity checks completed.".into());
    }
    Ok(if errors.is_empty() {
        vec!["ok".into()]
    } else {
        errors
    })
}
// Even one long SQLite opcode can read many pages without invoking the VM
// progress handler. Sample actual native-read coverage on its own timer.
// Dropping the sender (including during unwinding) stops the scoped thread.
fn with_coverage_samples<T>(job: &Job, check: impl FnOnce() -> T) -> T {
    let Some(coverage) = job.coverage.as_ref() else {
        return check();
    };
    thread::scope(|scope| {
        let (stop, wait) = std::sync::mpsc::channel::<()>();
        scope.spawn(move || {
            let mut previous = coverage.snapshot();
            while matches!(
                wait.recv_timeout(Duration::from_secs(5)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                let current = coverage.snapshot();
                if current != previous {
                    job.coverage_sample(current.0, current.1);
                    previous = current;
                }
            }
        });
        let result = check();
        drop(stop);
        result
    })
}
fn ok(checks: &[String]) -> bool {
    checks.len() == 1 && checks[0] == "ok"
}
fn services(db: &Connection) -> Result<Vec<(i64, i64, String)>> {
    query(
        db,
        "SELECT service_id,service_type,name FROM services ORDER BY service_id",
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
}
fn storage_roots(db: &Connection, root: &Path, names: &BTreeSet<String>) -> Result<Value> {
    let table = if names.contains("current_client_files_locations") {
        Some("current_client_files_locations")
    } else if names.contains("client_files_locations") {
        Some("client_files_locations")
    } else if names.contains("client_files_subfolders")
        && query(db, "PRAGMA table_info(client_files_subfolders)", |r| {
            r.get::<_, String>(1)
        })?
        .iter()
        .any(|n| n == "location")
    {
        Some("client_files_subfolders")
    } else {
        None
    };
    let locations = match table {
        Some(t) => query(db, &format!("SELECT DISTINCT location FROM {t}"), |r| {
            r.get::<_, Option<String>>(0)
        })?,
        None => vec![],
    };
    let mut result = vec![];
    for raw in locations.into_iter().flatten().filter(|s| !s.is_empty()) {
        let path = Path::new(&raw);
        let status = if raw.starts_with("//")
            || raw.starts_with("\\\\")
            || (!cfg!(windows) && raw.as_bytes().get(1) == Some(&b':'))
        {
            "not checked (network or foreign OS)"
        } else if root.join(path).is_dir() {
            "directory present"
        } else {
            "not found"
        };
        result.push(json!({"location":raw,"status":status}));
    }
    Ok(json!(result))
}
fn describe(db: &Connection, name: &str, root: &Path, job: &Job) -> Result<Value> {
    let names = tables(db, "main")?;
    let mut report = json!({"tables":names.len(),"counts":{}});
    let selected: Vec<String> = if name == DBS[0] {
        if names.contains("version") {
            let v = query(db, "SELECT version FROM version LIMIT 2", |r| {
                r.get::<_, i64>(0)
            })?;
            report["hydrus_version"] = if v.len() == 1 {
                json!(v[0])
            } else {
                Value::Null
            };
        }
        if names.contains("services") {
            report["services"] = json!(services(db)?
                .into_iter()
                .map(|(id, kind, name)| json!({"id":id,"type":kind,"name":name}))
                .collect::<Vec<_>>());
        }
        report["storage_roots"] = storage_roots(db, root, &names)?;
        report["saved_search_session_records"] = json!({});
        for (t, types) in [
            ("json_dumps", "81,13,104,105,106,107"),
            ("json_dumps_named", "13,104,105,106,107"),
            ("json_dumps_hashed", "105,106,107"),
        ] {
            if names.contains(t) {
                job.say(format!(
                    "Counting saved session records (SELECT count(*)): {t}"
                ));
                let counts=query(db,&format!("SELECT dump_type,count(*) FROM {t} WHERE dump_type IN ({types}) GROUP BY dump_type"),|r|Ok((r.get::<_,i64>(0)?.to_string(),r.get::<_,i64>(1)?)));
                job.check()?;
                report["saved_search_session_records"][t] = counts
                    .map(|c| json!(c.into_iter().collect::<BTreeMap<_, _>>()))
                    .unwrap_or(Value::Null);
            }
        }
        names
            .iter()
            .filter(|n| {
                numbered(n, "current_files_").is_some()
                    || [
                        "file_inbox",
                        "files_info",
                        "file_notes",
                        "local_ratings",
                        "urls",
                    ]
                    .contains(&n.as_str())
            })
            .cloned()
            .collect()
    } else if name == DBS[1] {
        [
            "hashes",
            "tags",
            "namespaces",
            "subtags",
            "local_hashes",
            "urls",
            "notes",
        ]
        .into_iter()
        .filter(|n| names.contains(*n))
        .map(str::to_owned)
        .collect()
    } else {
        report["mapping_tables"] = json!(names
            .iter()
            .filter(|n| numbered(n, "current_mappings_").is_some()
                || numbered(n, "deleted_mappings_").is_some())
            .collect::<Vec<_>>());
        vec![]
    };
    for t in selected {
        job.check()?;
        job.say(format!("Counting {name} (SELECT count(*)): {t}"));
        let n = scalar(db, &format!("SELECT count(*) FROM {}", ident(&t)));
        job.check()?;
        report["counts"][t] = n.map(|n| json!(n)).unwrap_or(Value::Null);
    }
    if names.contains("hashes") {
        job.say("Checking SHA-256 hash lengths");
        let n = scalar(
            db,
            "SELECT count(*) FROM hashes WHERE typeof(hash)!='blob' OR length(hash)!=32",
        );
        job.check()?;
        report["invalid_sha256"] = n.map(|n| json!(n)).unwrap_or(Value::Null);
    }
    Ok(report)
}
fn merge(target: &mut Value, source: Value) {
    if let (Some(t), Value::Object(s)) = (target.as_object_mut(), source) {
        t.extend(s)
    }
}
pub fn inspect(req: InspectRequest, job: &Job) -> Result<Value> {
    inspect_selected(req, CORE.iter().map(|name| name.to_string()).collect(), job)
}
pub fn inspect_selected(req: InspectRequest, databases: Vec<String>, job: &Job) -> Result<Value> {
    let selected: BTreeSet<_> = databases.iter().map(String::as_str).collect();
    if selected.is_empty() || selected.iter().any(|name| !DBS.contains(name)) {
        return Err("Select at least one standard Hydrus database file.".into());
    }
    if !req.offline_confirmed {
        return Err("Confirm Hydrus is shut down for this database set.".into());
    }
    if req.parallel_tables && !req.full {
        return Err("Parallel integrity mode requires a full-check selection.".into());
    }
    let parallel = req.parallel_tables.then_some(ParallelCheck {
        workers: req.workers.clamp(2, 8),
        cache_mib: req.cache_mib.clamp(128, 4096),
    });
    inspect_set(
        &root(&req.source)?,
        req.full,
        false,
        if parallel.is_some() {
            1
        } else {
            req.workers.clamp(1, 3)
        },
        parallel,
        &selected,
        job,
    )
}
fn inspect_set(
    root: &Path,
    full: bool,
    staged: bool,
    workers: usize,
    parallel: Option<ParallelCheck>,
    selected: &BTreeSet<&str>,
    job: &Job,
) -> Result<Value> {
    job.say("Reading source file inventory");
    let before = inventory(root)?;
    let staged_core_bytes: u64 = before
        .iter()
        .filter(|(n, _)| core_member(n))
        .map(|(_, s)| s.len)
        .sum();
    let mut result = json!({"staged_core_bytes":staged_core_bytes,"format":1,"mode":"offline-inspection","check":if parallel.is_some(){"parallel_integrity_check"}else if full{"integrity_check"}else{"quick_check"},"sqlite_version":rusqlite::version(),"members":{},"source_bytes":before.values().map(|s|s.len).sum::<u64>(),"missing_required":CORE.iter().filter(|n|!before.contains_key(**n)).collect::<Vec<_>>(),"warning":WARNING});
    if selected != &CORE.into_iter().collect() {
        result["selected_databases"] = json!(selected);
        result["missing_required"] = json!(selected
            .iter()
            .filter(|n| !before.contains_key(**n))
            .collect::<Vec<_>>());
        result["warning"] = json!("Only selected database files were checked. SQLite checks cannot establish Hydrus usability or absence of data loss.");
    }
    result["command"] = json!(if parallel.is_some() {
        "PRAGMA quick_check(50); SELECT integrity_check FROM pragma_integrity_check(?1) (bound table name)"
    } else if full {
        "PRAGMA integrity_check(50)"
    } else {
        "PRAGMA quick_check(50)"
    });
    if let Some(p) = parallel {
        result["parallel_workers"] = json!(p.workers);
        result["sqlite_cache_mib"] = json!(p.cache_mib);
    }
    job.say(format!(
        "Found {} selected database files; using {workers} concurrent file checks.",
        selected.iter().filter(|n| before.contains_key(**n)).count()
    ));
    let mut queued = Vec::new();
    for name in DBS {
        if !selected.contains(name)
            || !before.contains_key(name)
            || (!staged
                && SIDECARS
                    .iter()
                    .any(|suffix| before.contains_key(&format!("{name}{suffix}"))))
        {
            result["members"][name] = inspect_member(
                root,
                &before,
                full,
                staged,
                name,
                parallel,
                selected.contains(name),
                job,
            )?;
        } else {
            let size = human_size(before[name].len);
            job.for_database(name)
                .mark("queued", format!("{name}: queued ({size})"));
            queued.push(name);
        }
    }
    // Each worker owns a separate connection to a distinct database. Cross-file
    // metadata and source-snapshot verification remain after all workers join.
    let next = AtomicUsize::new(0);
    let rows = thread::scope(|scope| -> Result<Vec<(&str, Value)>> {
        let mut handles = Vec::new();
        for _ in 0..workers.clamp(1, 3) {
            let before = &before;
            let next = &next;
            let queued = &queued;
            handles.push(scope.spawn(move || -> Result<Vec<(&str, Value)>> {
                let mut rows = Vec::new();
                loop {
                    job.check()?;
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(name) = queued.get(i).copied() else {
                        break;
                    };
                    rows.push((
                        name,
                        inspect_member(root, before, full, staged, name, parallel, true, job)?,
                    ));
                }
                Ok(rows)
            }));
        }
        let mut rows = Vec::new();
        for handle in handles {
            rows.extend(
                handle
                    .join()
                    .map_err(|_| "Database inspection worker stopped unexpectedly")??,
            );
        }
        Ok(rows)
    })?;
    for (name, row) in rows {
        result["members"][name] = row;
    }
    let srv = result["members"][DBS[0]]["services"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let maprow = &mut result["members"][DBS[2]];
    if !srv.is_empty()
        && ["ok", "integrity_errors", "unreadable"]
            .contains(&maprow["status"].as_str().unwrap_or(""))
    {
        let local_job = job.for_database(DBS[2]);
        local_job.say("Counting local tag mappings (library services resolved)");
        let count_local = || -> Result<Map<String, Value>> {
            let db = reader(&root.join(DBS[2]), &local_job, !staged)?;
            let names = tables(&db, "main")?;
            let mut counts = Map::new();
            for s in srv {
                if s["type"] != 5 {
                    continue;
                }
                let Some(id) = s["id"].as_i64() else { continue };
                for state in ["current", "deleted"] {
                    let t = format!("{state}_mappings_{id}");
                    if names.contains(&t) {
                        local_job.say(format!("Counting local mappings (SELECT count(*)): {t}"));
                        let n = scalar(&db, &format!("SELECT count(*) FROM {}", ident(&t)));
                        job.check()?;
                        counts.insert(t, n.map(|n| json!(n)).unwrap_or(Value::Null));
                    }
                }
            }
            Ok(counts)
        };
        match count_local() {
            Ok(c) => maprow["counts"] = Value::Object(c),
            Err(e) => {
                job.check()?;
                maprow["local_counts_error"] = json!(e.to_string());
            }
        }
        local_job.mark(
            maprow["status"].as_str().unwrap_or("unknown"),
            "Local tag count pass finished",
        );
    }
    job.say("Verifying source database files are unchanged");
    if !staged && before != inventory(root)? {
        return Err("Source changed while inspecting. Stop Hydrus and use an offline copy.".into());
    }
    Ok(result)
}
fn inspect_member(
    root: &Path,
    before: &BTreeMap<String, Stamp>,
    full: bool,
    staged: bool,
    name: &str,
    parallel: Option<ParallelCheck>,
    selected: bool,
    job: &Job,
) -> Result<Value> {
    let job = job.for_database(name);
    job.check()?;
    let sidecars: Vec<_> = SIDECARS
        .iter()
        .map(|s| format!("{name}{s}"))
        .filter(|n| before.contains_key(n))
        .collect();
    let mut row = json!({"bytes":before.get(name).map(|s|s.len).unwrap_or(0),"sidecars":sidecars});
    row["status"] = json!(if !selected && name == DBS[3] {
        if before.contains_key(name) {
            "deferred_rebuildable"
        } else {
            "missing_rebuildable"
        }
    } else if !selected {
        "not_selected"
    } else if !before.contains_key(name) {
        "missing"
    } else if !sidecars.is_empty() && !staged {
        "needs_staged_check"
    } else {
        "checking"
    });
    if row["status"] == "checking" {
        job.say(format!(
            "{} · {}",
            name,
            if parallel.is_some() {
                "Parallel integrity (PRAGMA quick_check(50), then per-table checks)"
            } else if full {
                "Full integrity (PRAGMA integrity_check(50))"
            } else {
                "Quick check (PRAGMA quick_check(50))"
            }
        ));
        let path = root.join(name);
        let tracker = if staged {
            None
        } else {
            match TrackingVfs::new(&path) {
                Ok(tracker) => Some(tracker),
                Err(e) => {
                    job.say(format!("Read coverage unavailable: {e}"));
                    None
                }
            }
        };
        let mut check_job = job.clone();
        if let Some(tracker) = &tracker {
            check_job.coverage = Some(tracker.coverage());
            check_job.vfs = Some(tracker.name().to_owned());
        }
        let mut opened = reader(&path, &check_job, !staged);
        if opened.is_err() && check_job.vfs.is_some() {
            check_job.coverage = None;
            check_job.vfs = None;
            job.say("Read coverage unavailable; using the standard read-only connection.");
            opened = reader(&path, &job, !staged);
        }
        match opened {
            Ok(db) => {
                if check_job.coverage.is_some() {
                    check_job.say(
                        "Reading unique SQLite pages (read coverage, not integrity completion).",
                    );
                }
                let integrity_started = Instant::now();
                let checks = with_coverage_samples(&check_job, || {
                    if let Some(options) = parallel {
                        parallel_integrity(&path, &db, options, &check_job)
                    } else {
                        integrity(&db, full)
                    }
                });
                row["integrity_elapsed_ms"] = json!(integrity_started.elapsed().as_millis() as u64);
                match checks {
                    Ok(checks) => {
                        row["status"] = json!(if ok(&checks) {
                            "ok"
                        } else {
                            "integrity_errors"
                        });
                        row["integrity"] = json!(checks);
                    }
                    Err(e) => {
                        job.check()?;
                        row["status"] = json!("unreadable");
                        row["integrity"] = json!([e.to_string()]);
                    }
                }
                if let Some(coverage) = &check_job.coverage {
                    let (done, total) = coverage.snapshot();
                    row["coverage_bytes_done"] = json!(done);
                    row["coverage_bytes_total"] = json!(total);
                    check_job.say("Integrity check finished; read coverage is recorded separately from the check result.");
                }
                // Metadata reads use the ordinary native VFS; do not count
                // them as integrity coverage or impose experimental constraints.
                let metadata_started = Instant::now();
                let metadata = if check_job.vfs.is_some() {
                    drop(db);
                    reader(&path, &job, !staged)
                } else {
                    Ok(db)
                };
                job.say(format!("Reading metadata and table counts: {name}"));
                match metadata.and_then(|db| describe(&db, name, root, &job)) {
                    Ok(d) => merge(&mut row, d),
                    Err(e) => {
                        job.check()?;
                        row["metadata_error"] = json!(e.to_string());
                    }
                }
                row["metadata_elapsed_ms"] = json!(metadata_started.elapsed().as_millis() as u64);
            }
            Err(e) => {
                job.check()?;
                row["status"] = json!("unreadable");
                row["integrity"] = json!([e.to_string()]);
            }
        }
    }
    job.mark(
        row["status"].as_str().unwrap_or("unknown"),
        format!(
            "{name}: {}",
            row["status"]
                .as_str()
                .unwrap_or("unknown")
                .replace('_', " ")
        ),
    );
    Ok(row)
}
fn attach(db: &Connection, path: &Path, alias: &str, immutable: bool) -> Result<()> {
    db.execute(
        &format!("ATTACH DATABASE ?1 AS {alias}"),
        params![uri(path, immutable)?],
    )?;
    Ok(())
}
pub fn validate_references(root: &Path, job: &Job) -> Result<Value> {
    let mut result = json!({"status":"unknown","checks":{},"scope":"Known core and local-tag references only; repository mappings not validated. Never proof of library usability."});
    let run = || -> Result<Value> {
        let db = reader(&root.join(DBS[0]), job, true)?;
        attach(&db, &root.join(DBS[1]), "master", true)?;
        attach(&db, &root.join(DBS[2]), "mappings", true)?;
        let names = tables(&db, "main")?;
        let master = tables(&db, "master")?;
        let mappings = tables(&db, "mappings")?;
        if !["version", "services"].iter().all(|t| names.contains(*t))
            || !["hashes", "tags", "namespaces", "subtags"]
                .iter()
                .all(|t| master.contains(*t))
        {
            return Err("Core schema not recognized".into());
        }
        let v = query(&db, "SELECT version FROM version LIMIT 2", |r| {
            r.get::<_, i64>(0)
        })?;
        if v.len() != 1 || v[0] <= 0 {
            return Err("Missing or invalid Hydrus version".into());
        }
        let mut checks = Map::new();
        for (key,sql) in [("invalid_sha256","SELECT count(*) FROM master.hashes WHERE typeof(hash)!='blob' OR length(hash)!=32"),("tags_without_definition","SELECT count(*) FROM master.tags t LEFT JOIN master.namespaces n USING(namespace_id) LEFT JOIN master.subtags s USING(subtag_id) WHERE n.namespace_id IS NULL OR s.subtag_id IS NULL")]{
            checks.insert(key.into(),json!(scalar(&db,sql)?));
        }
        let srv: BTreeMap<_, _> = services(&db)?
            .into_iter()
            .map(|(id, k, _)| (id, k))
            .collect();
        for (id, kind) in &srv {
            if *kind == 5 {
                for state in ["current", "deleted"] {
                    let t = format!("{state}_mappings_{id}");
                    if !mappings.contains(&t) {
                        checks.insert(format!("{t}:missing_table"), json!(1));
                    }
                }
            }
        }
        for t in names
            .iter()
            .filter(|t| numbered(t, "current_files_").is_some())
        {
            job.check()?;
            job.say(format!("Validating file membership: {t}"));
            checks.insert(format!("{t}:missing_hash"),json!(scalar(&db,&format!("SELECT count(*) FROM {} f LEFT JOIN master.hashes h USING(hash_id) WHERE h.hash_id IS NULL",ident(t)))?));
        }
        for t in &mappings {
            let Some(id) = [
                "current_mappings_",
                "deleted_mappings_",
                "pending_mappings_",
                "petitioned_mappings_",
            ]
            .iter()
            .find_map(|p| numbered(t, p)) else {
                continue;
            };
            job.check()?;
            match srv.get(&id) {
                None => {
                    checks.insert(format!("{t}:unknown_service"), json!(1));
                    continue;
                }
                Some(5) => {}
                _ => continue,
            }
            job.say(format!("Validating references: {t}"));
            checks.insert(format!("{t}:missing_hash_or_tag"),json!(scalar(&db,&format!("SELECT count(*) FROM mappings.{} m LEFT JOIN master.hashes h USING(hash_id) LEFT JOIN master.tags t USING(tag_id) WHERE h.hash_id IS NULL OR t.tag_id IS NULL",ident(t)))?));
        }
        Ok(Value::Object(checks))
    };
    match run() {
        Ok(c) => {
            result["status"] = json!(if c
                .as_object()
                .unwrap()
                .values()
                .any(|v| v.as_i64() != Some(0))
            {
                "issues"
            } else {
                "known_checks_passed"
            });
            result["checks"] = c;
        }
        Err(e) => {
            job.check()?;
            result["error"] = json!(e.to_string());
        }
    }
    Ok(result)
}
fn write_report(path: &Path, report: &Value) -> Result<()> {
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().ok_or("Missing report directory")?)?;
    serde_json::to_writer_pretty(tmp.as_file_mut(), report)?;
    tmp.as_file_mut().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
fn copy_member(src: &Path, dst: &Path, job: &Job) -> Result<()> {
    let total = fs::metadata(src)?.len();
    let mut input = File::open(src)?;
    let mut out = OpenOptions::new().create_new(true).write(true).open(dst)?;
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    let mut done = 0;
    let mut last = Instant::now() - Duration::from_secs(1);
    let name = src.file_name().unwrap_or_default().to_string_lossy();
    loop {
        job.check()?;
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        done += n as u64;
        if last.elapsed() >= Duration::from_millis(500) || done == total {
            job.copy_progress(format!("Copying {name}"), done, total);
            last = Instant::now();
        }
    }
    out.sync_all()?;
    Ok(())
}
fn terminate(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}
fn salvage(src: &Path, dst: &Path, log: &Path, tool: &Path, job: &Job) -> Result<()> {
    let errors = OpenOptions::new().write(true).create_new(true).open(log)?;
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    // SQLite safe mode disallows external SQL/CLI operations; never interpret the dumped SQL ourselves.
    let flags = ["-safe", "-batch", "-init", null];
    let mut a = Command::new(tool)
        .args(flags)
        .arg(src)
        .arg(".recover --ignore-freelist")
        .stdout(Stdio::piped())
        .stderr(errors.try_clone()?)
        .spawn()?;
    let pipe = a.stdout.take().ok_or("Missing recovery stream")?;
    let b = Command::new(tool)
        .args(flags)
        .arg("-bail")
        .arg(dst)
        .stdin(pipe)
        .stdout(errors.try_clone()?)
        .stderr(errors)
        .spawn();
    let mut b = match b {
        Ok(b) => b,
        Err(e) => {
            terminate(&mut a);
            return Err(e.into());
        }
    };
    let result = (|| -> Result<()> {
        loop {
            job.check()?;
            if let (Some(a), Some(b)) = (a.try_wait()?, b.try_wait()?) {
                if !a.success() || !b.success() {
                    return Err(
                        format!("SQLite salvage exited {a}/{b}; partial output retained.").into(),
                    );
                }
                return Ok(());
            }
            thread::sleep(Duration::from_millis(200));
        }
    })();
    terminate(&mut a);
    terminate(&mut b);
    result
}

fn export_priority(addresses: &BTreeMap<&str, PathBuf>, export: &Path, job: &Job) -> Result<Value> {
    let mut statuses = json!({});
    for name in ["sha256", "local_tags", "saved_queries_and_sessions"] {
        let mut item = json!({"rows":0,"status":"incomplete"});
        job.say(format!("Exporting {name} (read-only SELECT)"));
        let result = (|| -> Result<()> {
            fn inc(item: &mut Value, k: &str) {
                item[k] = json!(item[k].as_u64().unwrap_or(0) + 1)
            }
            if name == "sha256" {
                let db = reader(&addresses[DBS[1]], job, false)?;
                let mut w = csv::Writer::from_writer(
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(export.join("sha256.csv"))?,
                );
                w.write_record(["sha256"])?;
                let mut st = db.prepare(
                    "SELECT hash FROM hashes WHERE typeof(hash)='blob' AND length(hash)=32",
                )?;
                let mut rows = st.query([])?;
                while let Some(r) = rows.next()? {
                    job.check()?;
                    w.write_record([hex::encode(r.get::<_, Vec<u8>>(0)?)])?;
                    inc(&mut item, "rows");
                }
                w.flush()?;
            } else if name == "local_tags" {
                let db = reader(&addresses[DBS[2]], job, false)?;
                attach(&db, &addresses[DBS[1]], "master", false)?;
                attach(&db, &addresses[DBS[0]], "client", false)?;
                let mut w = csv::Writer::from_writer(
                    OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(export.join("local-tags.csv"))?,
                );
                w.write_record(["service_id", "service_name", "sha256", "tag", "state"])?;
                let services = query(
                    &db,
                    "SELECT service_id,name FROM client.services WHERE service_type=5",
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
                )?;
                let names = tables(&db, "main")?;
                for (id, service) in services {
                    if id < 0 {
                        continue;
                    }
                    for state in ["current", "deleted"] {
                        let t = format!("{state}_mappings_{id}");
                        if !names.contains(&t) {
                            continue;
                        }
                        let mut st=db.prepare(&format!("SELECT h.hash,n.namespace,s.subtag FROM {} m LEFT JOIN master.hashes h USING(hash_id) LEFT JOIN master.tags t USING(tag_id) LEFT JOIN master.namespaces n USING(namespace_id) LEFT JOIN master.subtags s USING(subtag_id)",ident(&t)))?;
                        let mut rows = st.query([])?;
                        while let Some(r) = rows.next()? {
                            job.check()?;
                            let (
                                Ok(ValueRef::Blob(h)),
                                Ok(ValueRef::Text(ns)),
                                Ok(ValueRef::Text(sub)),
                            ) = (r.get_ref(0), r.get_ref(1), r.get_ref(2))
                            else {
                                inc(&mut item, "unresolved");
                                continue;
                            };
                            let (Ok(ns), Ok(sub)) =
                                (std::str::from_utf8(ns), std::str::from_utf8(sub))
                            else {
                                inc(&mut item, "unresolved");
                                continue;
                            };
                            if h.len() != 32 {
                                inc(&mut item, "unresolved");
                                continue;
                            }
                            let tag = if ns.is_empty() {
                                sub.to_owned()
                            } else {
                                format!("{ns}:{sub}")
                            };
                            w.write_record([
                                id.to_string(),
                                service.clone(),
                                hex::encode(h),
                                tag,
                                state.to_owned(),
                            ])?;
                            inc(&mut item, "rows");
                        }
                    }
                }
                w.flush()?;
            } else {
                let db = reader(&addresses[DBS[0]], job, false)?;
                let names = tables(&db, "main")?;
                let mut w = BufWriter::new(
                    OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(export.join("saved-searches-and-sessions.jsonl"))?,
                );
                for (t, cols, types, count) in [
                    (
                        "json_dumps",
                        "dump_type,version",
                        "81,13,104,105,106,107",
                        2,
                    ),
                    (
                        "json_dumps_named",
                        "dump_type,version,dump_name,timestamp_ms",
                        "13,104,105,106,107",
                        4,
                    ),
                    (
                        "json_dumps_hashed",
                        "dump_type,version,hex(hash)",
                        "105,106,107",
                        3,
                    ),
                ] {
                    if !names.contains(t) {
                        continue;
                    }
                    let mut st=db.prepare(&format!("SELECT {cols},CASE WHEN length(dump)<=67108864 THEN dump END FROM {t} WHERE dump_type IN ({types})"))?;
                    let mut rows = st.query([])?;
                    while let Some(r) = rows.next()? {
                        job.check()?;
                        let raw = match r.get_ref(count)? {
                            ValueRef::Blob(b) | ValueRef::Text(b) => b,
                            _ => {
                                inc(&mut item, "skipped");
                                continue;
                            }
                        };
                        let mut identity = vec![];
                        for i in 0..count {
                            identity.push(match r.get_ref(i)? {
                                ValueRef::Integer(n) => json!(n),
                                ValueRef::Text(s) => json!(String::from_utf8_lossy(s)),
                                _ => Value::Null,
                            });
                        }
                        serde_json::to_writer(
                            &mut w,
                            &json!({"table":t,"identity":identity,"encoding":"base64","payload":STANDARD.encode(raw)}),
                        )?;
                        w.write_all(b"\n")?;
                        inc(&mut item, "rows");
                    }
                }
                w.flush()?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => item["status"] = json!("readable_rows_exported"),
            Err(e) => {
                job.check()?;
                item["error"] = json!(e.to_string());
            }
        }
        statuses[name] = item;
    }
    Ok(statuses)
}

fn backup(src: &Path, dst: &Path, job: &Job) -> Result<()> {
    let db = reader(src, job, false)?;
    // CREATE_NEW prevents opening an unexpected existing destination even inside our workspace.
    OpenOptions::new().write(true).create_new(true).open(dst)?;
    let mut dest = Connection::open(dst)?;
    let backup = rusqlite::backup::Backup::new(&db, &mut dest)?;
    let mut last = Instant::now() - Duration::from_secs(1);
    loop {
        job.check()?;
        let done = matches!(backup.step(4096)?, rusqlite::backup::StepResult::Done);
        let p = backup.progress();
        if done || last.elapsed() >= Duration::from_millis(500) {
            job.page_progress(
                format!(
                    "Backing up {}",
                    src.file_name().unwrap_or_default().to_string_lossy()
                ),
                (p.pagecount - p.remaining).max(0) as u64,
                p.pagecount.max(0) as u64,
            );
            last = Instant::now();
        }
        if done {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn check_storage(required: u64, free: u64, allow_low_space: bool) -> Result<bool> {
    if free < required && !allow_low_space {
        return Err(format!(
            "Not enough free storage. Estimated need: {}; available: {}; short by {}. Conservative estimate; optional exports may need more. Select Force anyway to try despite the risk of incomplete output.",
            human_size(required), human_size(free), human_size(required - free)
        ).into());
    }
    Ok(free < required)
}
pub fn recover(req: RecoverRequest, sqlite_tool: &Path, job: &Job) -> Result<Value> {
    if !req.offline_confirmed {
        return Err("Confirm Hydrus is completely stopped.".into());
    }
    let source = root(&req.source)?;
    let parent = dunce::canonicalize(
        req.output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let output = parent.join(
        req.output
            .file_name()
            .ok_or("Choose a new recovery directory")?,
    );
    if output == source || output.starts_with(&source) || fs::symlink_metadata(&output).is_ok() {
        return Err("Choose a NEW directory outside the source, with an existing parent.".into());
    }
    let before = inventory(&source)?;
    if !CORE.iter().any(|n| before.contains_key(*n)) {
        return Err("No recognized Hydrus core database files found.".into());
    }
    let total = before.values().map(|s| s.len).sum::<u64>();
    let staged_names: Vec<_> = before.keys().filter(|n| core_member(n)).cloned().collect();
    let core_bytes = staged_names.iter().map(|n| before[n].len).sum::<u64>();
    let required = core_bytes.saturating_mul(3);
    let free = fs2::available_space(&parent)?;
    let forced_low_space = check_storage(required, free, req.allow_low_space)?;
    if forced_low_space {
        job.say(format!("WARNING: low storage estimate explicitly overridden. Estimated need {}, available {}. The recovery may stop incomplete if the destination fills.",human_size(required),human_size(free)));
    }
    fs::create_dir(&output)?;
    let stage = output.join("staged");
    let candidate = output.join("candidate");
    fs::create_dir(&stage)?;
    fs::create_dir(&candidate)?;
    let report_path = output.join("report.json");
    let mut report = json!({"format":1,"mode":"recovery","status":"copying","storage_preflight":{"estimated_required_bytes":required,"available_bytes":free,"override_requested":req.allow_low_space,"under_estimate_override":forced_low_space},"files":{},"source_bytes":total,"candidate_ready_for_hydrus":false,"staged_core_bytes":core_bytes,"source_cache_bytes":total-core_bytes,"warning":"Do not replace your live database. Candidate needs separate Hydrus validation; media and rebuildable caches not copied."});
    write_report(&report_path, &report)?;
    let result = (|| -> Result<()> {
        for n in &staged_names {
            let copy_job = job.for_database(n);
            copy_job.mark("copying", format!("Staging {n} (file copy)"));
            copy_member(&source.join(n), &stage.join(n), &copy_job)?;
            copy_job.mark("staged", format!("Staged {n}"));
        }
        if before != inventory(&source)? {
            return Err(
                "Source changed during copy. Staged set is not a coherent snapshot.".into(),
            );
        }
        report["status"] = json!("staged");
        write_report(&report_path, &report)?;
        let diag = inspect_set(
            &stage,
            true,
            true,
            1,
            None,
            &CORE.into_iter().collect(),
            job,
        )?;
        report["staged_inspection"] = diag;
        for name in CORE {
            job.check()?;
            let job = job.for_database(name);
            job.mark("checking", format!("Recovering {name}"));
            let mut row =
                json!({"source_status":report["staged_inspection"]["members"][name]["status"]});
            let (src, dst) = (stage.join(name), candidate.join(name));
            if !src.exists() {
                row["status"] = json!("missing")
            } else {
                let work = (|| -> Result<()> {
                    if row["source_status"] == "ok" {
                        row["method"] = json!("backup");
                        job.say(format!("Backing up intact {name} (SQLite backup API)"));
                        backup(&src, &dst, &job)?;
                    } else {
                        row["method"] = json!("sqlite_recover");
                        job.say(format!("Salvaging damaged {name} (sqlite3 .recover --ignore-freelist); may take a long time"));
                        salvage(
                            &src,
                            &dst,
                            &output.join(format!("{name}.recovery.log")),
                            sqlite_tool,
                            &job,
                        )?;
                    }
                    let db = reader(&dst, &job, true)?;
                    job.say(format!(
                        "Validating candidate: {name} (PRAGMA integrity_check(50))"
                    ));
                    let checks = integrity(&db, true)?;
                    row["status"] = json!(if ok(&checks) {
                        "sqlite_ok"
                    } else {
                        "integrity_errors"
                    });
                    row["integrity"] = json!(checks);
                    match describe(&db, name, &source, &job) {
                        Ok(v) => row["metadata"] = v,
                        Err(e) => {
                            job.check()?;
                            row["metadata_error"] = json!(e.to_string());
                        }
                    }
                    Ok(())
                })();
                if let Err(e) = work {
                    job.check()?;
                    row["status"] = json!("failed");
                    row["error"] = json!(e.to_string());
                }
            }
            job.mark(
                row["status"].as_str().unwrap_or("unknown"),
                format!("{name}: candidate step finished"),
            );
            report["files"][name] = row;
            write_report(&report_path, &report)?;
        }
        report["files"][DBS[3]] = json!({"status":"deferred_rebuildable","original_preserved":before.contains_key(DBS[3]),"staged_copy_present":false});
        if CORE
            .iter()
            .all(|n| report["files"][*n]["status"] == "sqlite_ok")
        {
            let references = validate_references(&candidate, job)?;
            report["status"] = json!(if references["status"] == "known_checks_passed" {
                "candidate_needs_hydrus_validation"
            } else {
                "candidate_has_unresolved_references"
            });
            report["reference_validation"] = references;
        } else {
            report["status"] = json!("partial_salvage")
        }
        let mut addresses: BTreeMap<&str, PathBuf> = CORE
            .iter()
            .map(|n| {
                (
                    *n,
                    if report["files"][*n]["status"] == "sqlite_ok" {
                        candidate.join(n)
                    } else {
                        stage.join(n)
                    },
                )
            })
            .collect();
        for (n, expected) in [(DBS[0], "services"), (DBS[1], "hashes")] {
            if addresses[n] == candidate.join(n) {
                let recognized = reader(&addresses[n], job, true)
                    .and_then(|db| tables(&db, "main"))
                    .map(|t| t.contains(expected))
                    .unwrap_or(false);
                job.check()?;
                if !recognized {
                    addresses.insert(n, stage.join(n));
                }
            }
        }
        report["export_sources"] = json!(addresses
            .iter()
            .map(|(n, p)| (
                *n,
                p.parent()
                    .and_then(Path::file_name)
                    .unwrap_or_default()
                    .to_string_lossy()
            ))
            .collect::<BTreeMap<_, _>>());
        if req.export_metadata {
            let export = output.join("salvage-export");
            fs::create_dir(&export)?;
            report["data_exports"] = export_priority(&addresses, &export, job)?;
        } else {
            report["data_exports"] = json!({"status":"not requested"})
        }
        Ok(())
    })();
    if let Err(e) = result {
        report["status"] = json!("interrupted_or_failed");
        report["error"] = json!(e.to_string());
        if let Err(report_error) = write_report(&report_path, &report) {
            job.say(format!(
                "WARNING: could not update report after recovery failed: {report_error}"
            ));
        }
        return Err(e);
    }
    write_report(&report_path, &report)?;
    Ok(report)
}

fn api_get(
    client: &reqwest::blocking::Client,
    port: u16,
    key: &str,
    path: &str,
    job: &Job,
) -> Result<Value> {
    job.check()?;
    job.say(format!(
        "Client API: GET {}",
        path.split('?').next().unwrap_or("")
    ));
    let response = match client
        .get(format!("http://127.0.0.1:{port}{path}"))
        .header("Hydrus-Client-API-Access-Key", key)
        .send()
    {
        Ok(r) => r,
        Err(_) => return Ok(json!({"unavailable":"Connection or JSON failure"})),
    };
    if response.status().as_u16() != 200 {
        return Ok(json!({"unavailable":format!("HTTP {}",response.status().as_u16())}));
    }
    let mut data = Vec::new();
    if response
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut data)
        .is_err()
    {
        return Ok(json!({"unavailable":"Connection or JSON failure"}));
    }
    job.check()?;
    if data.len() > 8 * 1024 * 1024 {
        return Ok(json!({"unavailable":"Response too large for preview"}));
    }
    Ok(match serde_json::from_slice::<Value>(&data) {
        Ok(v) if v.is_object() => v,
        _ => json!({"unavailable":"Unexpected response"}),
    })
}
fn page_tree(page: &Value, depth: u32) -> Value {
    if !page.is_object() || depth > 32 {
        return json!({});
    }
    json!({"name":page["name"],"type":page["page_type"],"children":page["pages"].as_array().into_iter().flatten().filter(|p|p.is_object()).map(|p|page_tree(p,depth+1)).collect::<Vec<_>>()})
}
pub fn api_inventory(port: u16, key: &str, job: &Job) -> Result<Value> {
    if port == 0 {
        return Err("Invalid local API port".into());
    }
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Enter a 64-character Hydrus Client API access key.".into());
    }
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()?;
    let get = |path: &str| api_get(&client, port, key, path, job);
    let v = get("/api_version")?;
    if v.get("unavailable").is_some() {
        return Ok(json!({"mode":"client_api","status":"unavailable","version":v}));
    }
    let version = json!({"version":v["version"],"hydrus_version":v["hydrus_version"]});
    let verify = get("/verify_access_key")?;
    if verify.get("unavailable").is_some() {
        return Ok(
            json!({"mode":"client_api","status":"access_unavailable","version":version,"permissions":verify}),
        );
    }
    let services = get("/get_services")?;
    let summary = services["services"]
        .as_object()
        .into_iter()
        .flat_map(|o| o.values())
        .filter(|v| v.is_object())
        .map(|v| json!({"name":v["name"],"type":v["type"],"type_pretty":v["type_pretty"]}))
        .collect::<Vec<_>>();
    let stats = get("/manage_database/mr_bones")?;
    let counters = stats["boned_stats"]
        .as_object()
        .into_iter()
        .flat_map(|o| o.iter())
        .filter(|(_, v)| v.is_number())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect::<Map<_, _>>();
    let pages = get("/manage_pages/get_pages")?;
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("tags", "[\"system:everything\",\"system:limit = 10\"]")
        .append_pair("return_file_ids", "false")
        .append_pair("return_hashes", "true")
        .finish();
    let search = get(&format!("/get_files/search_files?{query}"))?;
    let hashes = search["hashes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .take(10)
        .collect::<Vec<_>>();
    let sample = if hashes.is_empty() {
        json!({})
    } else {
        let q = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("hashes", &serde_json::to_string(&hashes)?)
            .finish();
        get(&format!("/get_files/file_metadata?{q}"))?
    };
    Ok(
        json!({"format":1,"mode":"client_api","status":"connected","version":version,
        "permissions":{"basic_permissions":verify["basic_permissions"]},"services":summary,"services_error":services["unavailable"],
        "stats":counters,"stats_error":stats["unavailable"],"current_pages":page_tree(&pages["pages"],0),"pages_error":pages["unavailable"],
        "sample_hashes":hashes.len(),"sample_metadata_rows":sample["metadata"].as_array().map(Vec::len).unwrap_or(0),
        "sample_error":search.get("unavailable").or(sample.get("unavailable")),"warning":"Read-only live preview; no full export and no offline recovery while Hydrus is running."}),
    )
}

#[cfg(test)]
mod display_tests {
    use super::*;
    #[test]
    fn low_space_guard_is_opt_in_only() {
        assert!(check_storage(100, 99, false).is_err());
        assert!(check_storage(100, 99, true).unwrap());
        assert!(!check_storage(100, 100, false).unwrap());
        assert!(!check_storage(100, 100, true).unwrap());
    }
    #[test]
    fn sizes_choose_readable_binary_units() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 KiB");
        assert_eq!(human_size(1536 * 1024), "1.5 MiB");
        assert_eq!(human_size(420 * 1024 * 1024 * 1024), "420.0 GiB");
        assert_eq!(human_size(2 * 1024u64.pow(4)), "2.0 TiB");
    }
}
