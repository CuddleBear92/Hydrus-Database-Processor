#![cfg_attr(windows, windows_subsystem = "windows")]
use fs2::FileExt;
use hydrus_portable::{activate, active_version, Result, APP_EXE};
use std::{
    fs::{self, OpenOptions},
    process::Command,
};

fn run() -> Result<()> {
    let exe = std::env::current_exe()?;
    let root = exe.parent().ok_or("Portable launcher parent missing")?;
    let profile = root.join("HydrusDatabaseProcessor-data");
    fs::create_dir_all(&profile)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(profile.join("launcher.lock"))?;
    FileExt::try_lock_exclusive(&lock)?;
    let mut version = active_version(root)?;
    let mut previous = None;
    loop {
        let status = Command::new(
            root.join("versions")
                .join(version.to_string())
                .join(APP_EXE),
        )
        .args(std::env::args_os().skip(1))
        .env("HYDRUS_PORTABLE_LAUNCHER", "1")
        .current_dir(root)
        .status();
        if !matches!(status, Ok(s) if s.success()) {
            if let Some(old) = previous {
                activate(root, old)?;
                version = old;
                previous = None;
                continue;
            }
            return Err("Portable app did not exit successfully".into());
        }
        let next = active_version(root)?;
        if next == version {
            return Ok(());
        }
        previous = Some(version);
        version = next;
    }
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
