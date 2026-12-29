use hydrus_recovery::{repair_cache, CacheRepairRequest, Job};
use rusqlite::Connection;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
const CACHE: &str = "client.caches.db";

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    // Canonical fixture paths are important on platforms where TMP is aliased.
    let source = dunce::canonicalize(temp.path()).unwrap().join("source");
    fs::create_dir(&source).unwrap();
    for name in ["client.db", "client.master.db", "client.mappings.db"] {
        fs::write(source.join(name), b"unrelated core sentinel").unwrap();
    }
    let db = Connection::open(source.join(CACHE)).unwrap();
    db.execute_batch(
        "CREATE TABLE file_maintenance_jobs(hash_id INTEGER PRIMARY KEY, job_type INTEGER);
         INSERT INTO file_maintenance_jobs VALUES (1,9),(2,8),(3,7);
         CREATE INDEX file_maintenance_jobs_job_type_index ON file_maintenance_jobs(hash_id);
         PRAGMA writable_schema=ON;
         UPDATE sqlite_schema
           SET sql='CREATE INDEX file_maintenance_jobs_job_type_index ON file_maintenance_jobs(job_type)'
           WHERE name='file_maintenance_jobs_job_type_index';
         PRAGMA writable_schema=OFF;",
    )
    .unwrap();
    drop(db);
    (temp, source)
}

fn checks(path: &Path) -> Vec<String> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let rows = db
        .prepare("PRAGMA integrity_check(50)")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    rows
}

fn request(source: &Path, output: &Path) -> CacheRepairRequest {
    CacheRepairRequest {
        source: source.into(),
        output: output.into(),
        offline_confirmed: true,
        advanced_repair: false,
    }
}

#[test]
fn cache_repair_rebuilds_damaged_index_on_verified_copy_only() {
    let (temp, source) = fixture();
    let before = fs::read(source.join(CACHE)).unwrap();
    let source_metadata = fs::metadata(source.join(CACHE)).unwrap();
    let old = checks(&source.join(CACHE));
    assert_ne!(old, ["ok"]);
    assert!(old
        .iter()
        .any(|s| s.contains("file_maintenance_jobs_job_type_index")));
    let output = dunce::canonicalize(temp.path()).unwrap().join("repaired");
    let result = repair_cache(request(&source, &output), &Job::silent()).unwrap();
    assert_eq!(result["status"], "candidate_needs_hydrus_validation");
    assert_eq!(result["copy_verified"], true);
    assert_eq!(result["reindex_completed"], true);
    assert_eq!(
        result["files"][CACHE]["integrity"],
        serde_json::json!(["ok"])
    );
    assert_eq!(result["candidate_ready_for_hydrus"], false);
    assert_eq!(checks(&output.join(CACHE)), ["ok"]);
    assert_eq!(fs::read(source.join(CACHE)).unwrap(), before);
    assert_eq!(
        fs::metadata(source.join(CACHE))
            .unwrap()
            .modified()
            .unwrap(),
        source_metadata.modified().unwrap()
    );
    assert_eq!(checks(&source.join(CACHE)), old);
    for name in ["client.db", "client.master.db", "client.mappings.db"] {
        assert!(!output.join(name).exists());
        assert_eq!(
            fs::read(source.join(name)).unwrap(),
            b"unrelated core sentinel"
        );
    }
    assert!(!output.join("client.caches.db.partial").exists());
    let db = Connection::open_with_flags(
        output.join(CACHE),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM file_maintenance_jobs", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        3
    );
}

#[test]
fn rejects_unconfirmed_sidecars_existing_and_hardlinked_source() {
    let (temp, source) = fixture();
    let output = temp.path().join("repair");
    let mut req = request(&source, &output);
    req.offline_confirmed = false;
    assert!(repair_cache(req, &Job::silent()).is_err());
    assert!(!output.exists());
    assert!(repair_cache(request(&source, &source.join("child")), &Job::silent()).is_err());
    fs::create_dir(&output).unwrap();
    assert!(repair_cache(request(&source, &output), &Job::silent()).is_err());
    let other = temp.path().join("other");
    fs::write(source.join("client.caches.db-wal"), b"sidecar").unwrap();
    assert!(repair_cache(request(&source, &other), &Job::silent()).is_err());
    assert!(!other.exists());
    fs::remove_file(source.join("client.caches.db-wal")).unwrap();
    fs::hard_link(source.join(CACHE), temp.path().join("alias.db")).unwrap();
    assert!(repair_cache(request(&source, &other), &Job::silent()).is_err());
    assert!(!other.exists());
}

#[test]
fn cancellation_in_reindex_leaves_only_an_invalid_partial_copy() {
    let (temp, source) = fixture();
    let bytes = fs::read(source.join(CACHE)).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let cancelled = flag.clone();
    let job = Job::new(flag, move |p| {
        if p.status.as_deref() == Some("reindexing") {
            cancelled.store(true, Ordering::Relaxed);
        }
    });
    let output = temp.path().join("out");
    assert!(repair_cache(request(&source, &output), &job).is_err());
    assert!(!output.join(CACHE).exists());
    assert!(output.join("client.caches.db.partial").exists());
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(output.join("report.json")).unwrap()).unwrap();
    assert_eq!(report["status"], "interrupted_or_failed");
    assert_eq!(report["candidate_ready_for_hydrus"], false);
    assert_eq!(fs::read(source.join(CACHE)).unwrap(), bytes);
}

#[test]
fn unrepairable_file_is_never_promoted() {
    let (temp, source) = fixture();
    let broken = b"not a sqlite database, unrepairable";
    fs::write(source.join(CACHE), broken).unwrap();
    let output = temp.path().join("broken");
    assert!(repair_cache(request(&source, &output), &Job::silent()).is_err());
    assert!(!output.join(CACHE).exists());
    assert_eq!(
        fs::read(output.join("client.caches.db.partial")).unwrap(),
        broken
    );
    assert_eq!(fs::read(source.join(CACHE)).unwrap(), broken);
}

#[cfg(unix)]
#[test]
fn source_changes_during_verification_abort_before_reindex() {
    let (temp, source) = fixture();
    let output = temp.path().join("changed");
    let file = source.join(CACHE);
    let changed = Arc::new(AtomicBool::new(false));
    let job = Job::new(Arc::new(AtomicBool::new(false)), move |p| {
        if p.status.as_deref() == Some("verifying") && !changed.swap(true, Ordering::Relaxed) {
            use std::io::Write;
            fs::OpenOptions::new()
                .append(true)
                .open(&file)
                .unwrap()
                .write_all(b"changed source")
                .unwrap();
        }
    });
    assert!(repair_cache(request(&source, &output), &job).is_err());
    assert!(!output.join(CACHE).exists());
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(output.join("report.json")).unwrap()).unwrap();
    assert_ne!(report["reindex_completed"], true);
}

#[test]
fn residual_table_corruption_is_reported_and_not_promoted() {
    let (temp, source) = fixture();
    // Add an orphan page to a clean cache's allocation map. This is the
    // same "Page N: never used" failure class that REINDEX cannot fix.
    fs::remove_file(source.join(CACHE)).unwrap();
    let db = Connection::open(source.join(CACHE)).unwrap();
    db.execute_batch("CREATE TABLE file_maintenance_jobs(hash_id INTEGER PRIMARY KEY,job_type INTEGER);
                      INSERT INTO file_maintenance_jobs VALUES(1,9),(2,8);
                      CREATE INDEX file_maintenance_jobs_job_type_index ON file_maintenance_jobs(job_type);").unwrap();
    drop(db);
    let mut damaged = fs::read(source.join(CACHE)).unwrap();
    let page_size = u16::from_be_bytes(damaged[16..18].try_into().unwrap()) as usize;
    let page_size = if page_size == 1 { 65536 } else { page_size };
    let count = u32::try_from(damaged.len() / page_size).unwrap();
    damaged[28..32].copy_from_slice(&(count + 1).to_be_bytes());
    damaged.resize(damaged.len() + page_size, 0);
    fs::write(source.join(CACHE), &damaged).unwrap();
    assert!(checks(&source.join(CACHE))
        .iter()
        .any(|message| message.contains("never used")));
    let original = damaged;
    let output = temp.path().join("residual");
    let report = repair_cache(request(&source, &output), &Job::silent()).unwrap();
    assert_eq!(report["reindex_completed"], true);
    assert_eq!(report["status"], "integrity_errors");
    assert!(report["files"][CACHE]["integrity"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item.as_str().unwrap().contains("never used")));
    assert!(report.get("candidate_path").is_none());
    assert!(!output.join(CACHE).exists());
    assert!(output.join("client.caches.db.partial").exists());
    assert_eq!(fs::read(source.join(CACHE)).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn linked_directories_and_files_are_refused() {
    use std::os::unix::fs::symlink;
    let (temp, source) = fixture();
    let alias = temp.path().join("alias");
    symlink(&source, &alias).unwrap();
    assert!(repair_cache(request(&alias, &temp.path().join("out")), &Job::silent()).is_err());
    assert!(repair_cache(request(&source, &alias.join("child")), &Job::silent()).is_err());
    let actual = temp.path().join("actual-cache");
    fs::rename(source.join(CACHE), &actual).unwrap();
    symlink(&actual, source.join(CACHE)).unwrap();
    assert!(repair_cache(request(&source, &temp.path().join("out")), &Job::silent()).is_err());
}


fn append_orphan_page(path: &Path) {
    let mut damaged = fs::read(path).unwrap();
    let size = u16::from_be_bytes(damaged[16..18].try_into().unwrap()) as usize;
    let size = if size == 1 { 65536 } else { size };
    let count = u32::try_from(damaged.len() / size).unwrap();
    damaged[28..32].copy_from_slice(&(count + 1).to_be_bytes());
    damaged.resize(damaged.len() + size, 0);
    fs::write(path, damaged).unwrap();
}

#[test]
fn advanced_repair_rebuilds_fts_and_compacts_only_recognized_orphan_page() {
    let (temp, source) = fixture();
    let path = source.join(CACHE);
    fs::remove_file(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE VIRTUAL TABLE synthetic_cache_fts USING fts4( subtag );
         INSERT INTO synthetic_cache_fts (docid, subtag) VALUES(101,'alpha'),(102,'beta');
         DELETE FROM synthetic_cache_fts_segdir;"
    ).unwrap();
    drop(db);
    append_orphan_page(&path);
    let before = fs::read(&path).unwrap();
    let old = checks(&path);
    assert!(old.iter().any(|s| s.contains("malformed inverted index")), "{old:?}");
    assert!(old.iter().any(|s| s.contains("never used")), "{old:?}");
    let output = temp.path().join("advanced");
    let mut req = request(&source, &output);
    req.advanced_repair = true;
    let report = repair_cache(req, &Job::silent()).unwrap();
    assert_eq!(report["status"], "candidate_needs_hydrus_validation", "{report}");
    assert_eq!(report["fts_rebuilt"][0]["content_rows"], 2);
    assert_eq!(report["compaction_completed"], true);
    assert_eq!(checks(&output.join(CACHE)), ["ok"]);
    let db = Connection::open(output.join(CACHE)).unwrap();
    assert_eq!(db.query_row(
        "SELECT docid FROM synthetic_cache_fts WHERE synthetic_cache_fts MATCH 'beta'",
        [], |r| r.get::<_,i64>(0)).unwrap(), 102);
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(output.join("client.caches.db.partial").exists());
    assert!(!output.join("client.caches.db.compact.partial").exists());
}

#[test]
fn advanced_orphan_only_compaction_retains_original_and_intermediate() {
    let (temp, source) = fixture();
    let path = source.join(CACHE);
    fs::remove_file(&path).unwrap();
    let db=Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE cache_rows(id INTEGER PRIMARY KEY, value TEXT); INSERT INTO cache_rows VALUES(99,'same');").unwrap();
    drop(db);
    append_orphan_page(&path);
    let before=fs::read(&path).unwrap();
    let output=temp.path().join("advanced");
    let mut req=request(&source,&output);
    req.advanced_repair=true;
    let report=repair_cache(req,&Job::silent()).unwrap();
    assert_eq!(report["status"],"candidate_needs_hydrus_validation","{report}");
    assert_eq!(report["compaction_completed"],true);
    assert_eq!(checks(&output.join(CACHE)),["ok"]);
    assert_eq!(fs::read(&path).unwrap(),before);
    assert!(output.join("client.caches.db.partial").exists());
}


#[test]
fn advanced_compaction_cancel_never_promotes_intermediate_or_compact_file() {
    let (temp, source) = fixture();
    let path=source.join(CACHE);
    fs::remove_file(&path).unwrap();
    let db=Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE cache_rows(id INTEGER PRIMARY KEY); INSERT INTO cache_rows VALUES(42);").unwrap();
    drop(db);
    append_orphan_page(&path);
    let before=fs::read(&path).unwrap();
    let output=temp.path().join("cancel_compaction");
    let mut req=request(&source,&output);
    req.advanced_repair=true;
    let flag=Arc::new(AtomicBool::new(false));
    let cancelled=flag.clone();
    let job=Job::new(flag,move|p|{
        if p.status.as_deref()==Some("compacting") {
            cancelled.store(true,Ordering::Relaxed);
        }
    });
    assert!(repair_cache(req,&job).is_err());
    assert!(!output.join(CACHE).exists());
    assert!(output.join("client.caches.db.partial").exists());
    assert_eq!(fs::read(&path).unwrap(),before);
}
