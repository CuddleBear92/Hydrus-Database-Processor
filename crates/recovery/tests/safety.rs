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
            offline_confirmed: true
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
            export_metadata: false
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
