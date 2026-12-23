use hydrus_portable::log::OperationLog;
use std::{fs, process::Command};
#[test]
fn abrupt_exit_fixture() {
    let Some(dir) = std::env::var_os("HYDRUS_LOG_CRASH_FIXTURE") else {
        return;
    };
    let log = OperationLog::new(dir.into());
    assert!(log.record("START large recovery"));
    assert!(log.record("Copying client.master.db | bytes 100/1000"));
    // No orderly shutdown or Drop hooks.
    std::process::exit(73);
}
#[test]
fn operation_history_survives_abrupt_exit() {
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "abrupt_exit_fixture"])
        .env("HYDRUS_LOG_CRASH_FIXTURE", dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let text = fs::read_to_string(dir.path().join("operations.log")).unwrap();
    assert!(text.contains("START large recovery"));
    assert!(text.contains("Copying client.master.db | bytes 100/1000"));
    assert!(!text.contains("END"));
}
