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
        if p.status.as_deref() == Some("checking") && p.message.contains("Quick integrity check") {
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
        },
        &job,
    )
    .unwrap();
    assert!(
        peak.load(Ordering::SeqCst),
        "three independent checks must start"
    );
    assert_eq!(serial, parallel);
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
            workers: 3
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
