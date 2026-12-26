use hydrus_recovery::{inspect, recover, InspectRequest, Job, RecoverRequest};
use rusqlite::Connection;
use std::{
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    for n in ["client.db", "client.master.db", "client.mappings.db"] {
        let db = Connection::open(source.join(n)).unwrap();
        db.execute_batch(
            "CREATE TABLE dummy(id INTEGER PRIMARY KEY); INSERT INTO dummy VALUES(1);",
        )
        .unwrap();
    }
    (temp, source)
}
#[test]
fn changing_source_stops_before_repair() {
    let (temp, source) = fixture();
    let target = source.join("client.mappings.db");
    let once = Arc::new(AtomicBool::new(false));
    let job = Job::new(Arc::new(AtomicBool::new(false)), move |p| {
        if p.bytes_done.is_some() && !once.swap(true, Ordering::SeqCst) {
            let db = Connection::open(&target).unwrap();
            db.execute("INSERT INTO dummy VALUES(2)", []).unwrap();
        }
    });
    let output = temp.path().join("out");
    let result = recover(
        RecoverRequest {
            source,
            output: output.clone(),
            offline_confirmed: true,
            export_metadata: false,
            allow_low_space: false,
        },
        &PathBuf::from("never-run"),
        &job,
    );
    assert!(result.is_err());
    assert_eq!(fs::read_dir(output.join("candidate")).unwrap().count(), 0);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(
            &fs::read_to_string(output.join("report.json")).unwrap()
        )
        .unwrap()["status"],
        "interrupted_or_failed"
    );
}
#[test]
fn cancelled_inspection_and_recovery_leave_source_untouched() {
    let (temp, source) = fixture();
    let before = fs::read(source.join("client.db")).unwrap();
    let flag = Arc::new(AtomicBool::new(true));
    let job = Job::new(flag, |_| {});
    assert!(inspect(
        InspectRequest {
            source: source.clone(),
            full: true,
            offline_confirmed: true,
            workers: 3,
            parallel_tables: false,
            cache_mib: 512,
        },
        &job
    )
    .is_err());
    let out = temp.path().join("cancelled");
    assert!(recover(
        RecoverRequest {
            source: source.clone(),
            output: out.clone(),
            offline_confirmed: true,
            export_metadata: false,
            allow_low_space: false,
        },
        &PathBuf::from("never-run"),
        &job
    )
    .is_err());
    assert!(fs::read_dir(out.join("candidate"))
        .unwrap()
        .next()
        .is_none());
    assert_eq!(before, fs::read(source.join("client.db")).unwrap());
}

#[test]
fn parallel_inspection_uses_independent_workers_and_same_report() {
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;
    let (_temp, source) = fixture();
    let before: Vec<_> = ["client.db", "client.master.db", "client.mappings.db"]
        .iter()
        .map(|n| fs::read(source.join(n)).unwrap())
        .collect();
    let serial = inspect(
        InspectRequest {
            source: source.clone(),
            full: false,
            offline_confirmed: true,
            workers: 1,
            parallel_tables: false,
            cache_mib: 512,
        },
        &Job::silent(),
    )
    .unwrap();
    // Hold workers at their first actual check event. All three must arrive
    // independently before they proceed; the timeout prevents a hanging test.
    let gate = Arc::new((Mutex::new(0usize), Condvar::new()));
    let events = gate.clone();
    let peak = Arc::new(AtomicBool::new(false));
    let peak_seen = peak.clone();
    let job = Job::new(Arc::new(AtomicBool::new(false)), move |p| {
        if p.status.as_deref() == Some("checking") && p.message.contains("PRAGMA quick_check(50)") {
            let (lock, cv) = &*events;
            let mut count = lock.lock().unwrap();
            *count += 1;
            if *count == 3 {
                peak_seen.store(true, Ordering::SeqCst);
                cv.notify_all();
            } else {
                drop(
                    cv.wait_timeout_while(count, Duration::from_secs(4), |c| *c < 3)
                        .unwrap(),
                );
            }
        }
    });
    let parallel = inspect(
        InspectRequest {
            source: source.clone(),
            full: false,
            offline_confirmed: true,
            workers: 3,
            parallel_tables: false,
            cache_mib: 512,
        },
        &job,
    )
    .unwrap();
    assert!(
        peak.load(Ordering::SeqCst),
        "three independent checks must start"
    );
    let stable = |mut report: serde_json::Value| {
        for row in report["members"].as_object_mut().unwrap().values_mut() {
            row.as_object_mut().unwrap().remove("integrity_elapsed_ms");
            row.as_object_mut().unwrap().remove("metadata_elapsed_ms");
        }
        report
    };
    assert_eq!(stable(serial), stable(parallel));
    for (i, n) in ["client.db", "client.master.db", "client.mappings.db"]
        .iter()
        .enumerate()
    {
        assert_eq!(before[i], fs::read(source.join(n)).unwrap());
    }
}

#[test]
fn offline_inspection_worker_cancel_preserves_source() {
    let (_temp, source) = fixture();
    let contents = fs::read(source.join("client.master.db")).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let cancel = flag.clone();
    let job = Job::new(flag, move |p| {
        if p.status.as_deref() == Some("checking") && p.database.is_some() {
            cancel.store(true, Ordering::SeqCst)
        }
    });
    assert!(inspect(
        InspectRequest {
            source: source.clone(),
            full: true,
            offline_confirmed: true,
            workers: 3,
            parallel_tables: false,
            cache_mib: 512
        },
        &job
    )
    .is_err());
    assert_eq!(contents, fs::read(source.join("client.master.db")).unwrap());
}

#[test]
fn force_low_space_never_overrides_source_protection() {
    let (_temp, source) = fixture();
    let before = fs::read(source.join("client.db")).unwrap();
    let result = recover(
        RecoverRequest {
            source: source.clone(),
            output: source.join("forbidden"),
            offline_confirmed: true,
            export_metadata: false,
            allow_low_space: true,
        },
        &PathBuf::from("never-run"),
        &Job::silent(),
    );
    assert!(result.is_err());
    assert!(!source.join("forbidden").exists());
    assert_eq!(fs::read(source.join("client.db")).unwrap(), before);
}

#[test]
fn parallel_table_workers_check_separate_tables_and_keep_source_bytes() {
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;
    let (_temp, source) = fixture();
    let db_path = source.join("client.mappings.db");
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE mappings_a(tag_id,hash_id,PRIMARY KEY(tag_id,hash_id)) WITHOUT ROWID;
        CREATE INDEX mappings_a_hash ON mappings_a(hash_id);
        INSERT INTO mappings_a VALUES(1,2),(1,3),(2,1);
        CREATE TABLE mappings_b(id PRIMARY KEY,val); INSERT INTO mappings_b VALUES(1,2);
        CREATE TABLE [quote table](val UNIQUE); INSERT INTO [quote table] VALUES(1);",
    )
    .unwrap();
    drop(db);
    let before = fs::read(&db_path).unwrap();
    let gate = Arc::new((Mutex::new(0usize), Condvar::new()));
    let events = gate.clone();
    let concurrent = Arc::new(AtomicBool::new(false));
    let seen = concurrent.clone();
    let job = Job::new(Arc::new(AtomicBool::new(false)), move |p| {
        if p.database.as_deref() == Some("client.mappings.db")
            && p.message.contains("Checking table and indexes:")
        {
            let (lock, cv) = &*events;
            let mut n = lock.lock().unwrap();
            *n += 1;
            if *n >= 2 {
                seen.store(true, Ordering::SeqCst);
                cv.notify_all();
            } else {
                drop(
                    cv.wait_timeout_while(n, Duration::from_secs(4), |n| *n < 2)
                        .unwrap(),
                );
            }
        }
    });
    let report = inspect(
        InspectRequest {
            source: source.clone(),
            full: true,
            offline_confirmed: true,
            workers: 2,
            parallel_tables: true,
            cache_mib: 128,
        },
        &job,
    )
    .unwrap();
    assert!(concurrent.load(Ordering::SeqCst));
    assert_eq!(report["check"], "parallel_integrity_check");
    let coverage = &report["members"]["client.mappings.db"];
    let bytes = coverage["coverage_bytes_done"]
        .as_u64()
        .expect("inspection reports real page coverage");
    assert!(bytes > 0 && bytes <= before.len() as u64);
    assert_eq!(
        coverage["coverage_bytes_total"].as_u64(),
        Some(before.len() as u64)
    );
    assert_eq!(report["members"]["client.mappings.db"]["status"], "ok");
    assert_eq!(
        report["members"]["client.mappings.db"]["integrity"],
        serde_json::json!(["ok"])
    );
    assert_eq!(fs::read(db_path).unwrap(), before);
}

#[test]
fn parallel_checks_detect_index_content_errors_missed_by_quick_check() {
    let (_temp, source) = fixture();
    let db_path = source.join("client.mappings.db");
    let db = Connection::open(&db_path).unwrap();
    // The index retains its original bytes, but its definition points at a
    // different column. Pages and ordering are valid; index contents are not.
    db.execute_batch("CREATE TABLE t(id INTEGER PRIMARY KEY,a INTEGER,b INTEGER);
        INSERT INTO t VALUES(1,11,111),(2,22,222); CREATE INDEX idx ON t(a);
        PRAGMA writable_schema=ON; UPDATE sqlite_schema SET sql='CREATE INDEX idx ON t(b)' WHERE name='idx'; PRAGMA writable_schema=OFF;").unwrap();
    drop(db);
    let before = fs::read(&db_path).unwrap();
    let run = |full, parallel_tables| {
        inspect(
            InspectRequest {
                source: source.clone(),
                full,
                offline_confirmed: true,
                workers: 4,
                parallel_tables,
                cache_mib: 128,
            },
            &Job::silent(),
        )
        .unwrap()
    };
    assert_eq!(
        run(false, false)["members"]["client.mappings.db"]["status"],
        "ok"
    );
    assert_eq!(
        run(true, false)["members"]["client.mappings.db"]["status"],
        "integrity_errors"
    );
    let report = run(true, true);
    assert_eq!(
        report["members"]["client.mappings.db"]["status"],
        "integrity_errors"
    );
    assert!(report["members"]["client.mappings.db"]["integrity"]
        .to_string()
        .contains("missing from index"));
    assert_eq!(fs::read(db_path).unwrap(), before);
}

#[test]
fn parallel_checks_stop_safely_on_cancelled_table_work() {
    let (_temp, source) = fixture();
    let db_path = source.join("client.db");
    let before = fs::read(&db_path).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let cancel = flag.clone();
    let job = Job::new(flag, move |p| {
        if p.message.contains("Checking table and indexes:") {
            cancel.store(true, Ordering::SeqCst)
        }
    });
    assert!(inspect(
        InspectRequest {
            source,
            full: true,
            offline_confirmed: true,
            workers: 4,
            parallel_tables: true,
            cache_mib: 128
        },
        &job
    )
    .is_err());
    assert_eq!(fs::read(db_path).unwrap(), before);
}

#[test]
fn global_quick_check_rejects_cross_table_page_reuse() {
    let (_temp, source) = fixture();
    let path = source.join("client.mappings.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE x(a); CREATE TABLE y(a);
        INSERT INTO x VALUES(1); INSERT INTO y VALUES(2);
        PRAGMA writable_schema=ON;
        UPDATE sqlite_schema SET rootpage=(SELECT rootpage FROM sqlite_schema WHERE name='y') WHERE name='x';
        PRAGMA writable_schema=OFF;").unwrap();
    drop(db);
    let before = fs::read(&path).unwrap();
    let db =
        Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    for table in ["x", "y"] {
        assert_eq!(
            db.query_row(
                "SELECT integrity_check FROM pragma_integrity_check(?1)",
                [table],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "ok"
        );
    }
    drop(db);
    let report = inspect(
        InspectRequest {
            source,
            full: true,
            offline_confirmed: true,
            workers: 4,
            parallel_tables: true,
            cache_mib: 128,
        },
        &Job::silent(),
    )
    .unwrap();
    let row = &report["members"]["client.mappings.db"];
    assert_eq!(row["status"], "integrity_errors");
    assert!(row["integrity"]
        .to_string()
        .contains("Whole-file quick check"));
    assert_eq!(fs::read(path).unwrap(), before);
}
