use hydrus_portable::{activate, active_version, APP_EXE};
use std::{fs, process::Command};

// The launcher executes a copy of this test executable as a harmless dummy client.
#[test]
fn fixture_client() {
    if std::env::var_os("HYDRUS_FIXTURE_MODE").is_none() {
        return;
    }
    let root = std::env::current_dir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let version = exe.parent().unwrap().file_name().unwrap().to_str().unwrap();
    if version == "6" {
        if root.join("first").exists() {
            fs::write(root.join("rolled-back"), b"ok").unwrap();
        } else {
            fs::write(root.join("first"), b"ok").unwrap();
            activate(&root, 7).unwrap();
        }
    } else {
        fs::write(root.join("launched-new"), b"ok").unwrap();
        assert_ne!(std::env::var("HYDRUS_FIXTURE_MODE").unwrap(), "fail");
    }
}

#[test]
fn launcher_restarts_and_rolls_back_failed_new_version() {
    for fail in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let launcher = root.join("launcher.exe");
        fs::copy(env!("CARGO_BIN_EXE_hydrus-portable-launcher"), &launcher).unwrap();
        for n in [6, 7] {
            let dest = root.join("versions").join(n.to_string());
            fs::create_dir_all(&dest).unwrap();
            fs::copy(std::env::current_exe().unwrap(), dest.join(APP_EXE)).unwrap();
        }
        activate(root, 6).unwrap();
        assert!(Command::new(&launcher)
            .args(["--exact", "fixture_client"])
            .env("HYDRUS_FIXTURE_MODE", if fail { "fail" } else { "success" })
            .status()
            .unwrap()
            .success());
        assert!(root.join("launched-new").exists());
        assert_eq!(active_version(root).unwrap(), if fail { 6 } else { 7 });
        assert_eq!(root.join("rolled-back").exists(), fail);
    }
}
