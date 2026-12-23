#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use hydrus_recovery::{InspectRequest, Job, RecoverRequest, Result as RecoveryResult};
use serde_json::Value;
use std::{
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tauri::{path::BaseDirectory, Emitter, Manager, State};

#[derive(Default)]
struct Running(Mutex<Option<Arc<AtomicBool>>>);
async fn task(
    app: tauri::AppHandle,
    run: impl FnOnce(Job) -> RecoveryResult<Value> + Send + 'static,
) -> Result<Value, String> {
    let flag = Arc::new(AtomicBool::new(false));
    {
        let state = app.state::<Running>();
        let mut active = state.0.lock().map_err(|_| "Task lock unavailable")?;
        if active.is_some() {
            return Err("Another operation is already running.".into());
        }
        *active = Some(flag.clone());
    }
    let progress_app = app.clone();
    let job = Job::new(flag, move |p| {
        let _ = progress_app.emit("recovery-progress", p);
    });
    let result = tauri::async_runtime::spawn_blocking(move || run(job)).await;
    if let Ok(mut active) = app.state::<Running>().0.lock() {
        *active = None
    }
    result
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn inspect(app: tauri::AppHandle, request: InspectRequest) -> Result<Value, String> {
    task(app, move |job| hydrus_recovery::inspect(request, &job)).await
}
#[tauri::command]
async fn recover(app: tauri::AppHandle, request: RecoverRequest) -> Result<Value, String> {
    let tool = app
        .path()
        .resolve(
            if cfg!(windows) {
                "resources/sqlite3.exe"
            } else {
                "resources/sqlite3"
            },
            BaseDirectory::Resource,
        )
        .map_err(|e| e.to_string())?;
    let tool = if tool.is_file() {
        tool
    } else if cfg!(debug_assertions) {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join(if cfg!(windows) {
                "sqlite3.exe"
            } else {
                "sqlite3"
            })
    } else {
        return Err(
            "Bundled SQLite recovery shell missing. Extract the entire portable preview again."
                .into(),
        );
    };
    task(app, move |job| {
        hydrus_recovery::recover(request, &tool, &job)
    })
    .await
}
#[tauri::command]
async fn api_inspect(app: tauri::AppHandle, port: u16, key: String) -> Result<Value, String> {
    task(app, move |job| {
        hydrus_recovery::api_inventory(port, &key, &job)
    })
    .await
}
#[tauri::command]
fn cancel(state: State<'_, Running>) -> Result<(), String> {
    if let Some(flag) = state
        .0
        .lock()
        .map_err(|_| "Task lock unavailable")?
        .as_ref()
    {
        flag.store(true, Ordering::Relaxed)
    }
    Ok(())
}
#[tauri::command]
fn save_report(path: PathBuf, report: Value) -> Result<(), String> {
    if path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("json"))
        != Some(true)
    {
        return Err("Choose a new .json report file.".into());
    }
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&mut f, &report).map_err(|e| e.to_string())?;
    f.flush().map_err(|e| e.to_string())
}
fn preview_number() -> u64 {
    option_env!("HYDRUS_PREVIEW_NUMBER")
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}
fn update_asset() -> &'static str {
    if cfg!(windows) {
        hydrus_portable::WINDOWS_ZIP
    } else {
        hydrus_portable::LINUX_IMAGE
    }
}
#[tauri::command]
fn preview_version() -> u64 {
    preview_number()
}
#[tauri::command]
async fn check_update() -> Result<hydrus_portable::UpdateStatus, String> {
    tauri::async_runtime::spawn_blocking(|| {
        hydrus_portable::check(preview_number(), update_asset()).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn install_update(app: tauri::AppHandle, number: u64) -> Result<(), String> {
    // Mutual exclusion also protects against concurrent IPC launches, not just the UI.
    {
        let state = app.state::<Running>();
        let mut active = state.0.lock().map_err(|_| "Task lock unavailable")?;
        if active.is_some() {
            return Err("Wait for the database operation to finish.".into());
        }
        *active = Some(Arc::new(AtomicBool::new(false)));
    }
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let update = hydrus_portable::check(preview_number(), update_asset())
            .map_err(|e| e.to_string())?
            .available
            .filter(|u| u.number == number)
            .ok_or("The published preview changed; check again.")?;
        #[cfg(windows)]
        {
            if std::env::var_os("HYDRUS_PORTABLE_LAUNCHER").is_none() {
                return Err(
                    "Start the portable launcher from the extracted folder to update.".into(),
                );
            }
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let root =
                hydrus_portable::windows_root(&exe).ok_or("Portable installation not found.")?;
            hydrus_portable::install_windows(&root, preview_number(), &update)
                .map_err(|e| e.to_string())
        }
        #[cfg(target_os = "linux")]
        {
            let image = std::env::var_os("APPIMAGE")
                .map(PathBuf::from)
                .ok_or("Updates require the portable AppImage.")?;
            hydrus_portable::install_linux(&image, preview_number(), &update)
                .map_err(|e| e.to_string())
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Err("Portable auto-update is not supported on this platform.".into())
        }
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    if result.is_ok() {
        #[cfg(windows)]
        app.exit(0); // launcher notices the changed marker and starts the verified version
        #[cfg(target_os = "linux")]
        app.request_restart();
    } else if let Ok(mut active) = app.state::<Running>().0.lock() {
        *active = None;
    }
    result
}
#[tauri::command]
fn gui_ready(app: tauri::AppHandle) {
    if std::env::args().any(|arg| arg == "--gui-smoke") {
        app.exit(0);
    }
}
fn main() {
    // The WebView's own cache/profile otherwise defaults to AppData or XDG data.
    // An AppImage executes from a temporary mount; use the original image path.
    let exe = std::env::current_exe().expect("Cannot locate portable executable");
    #[cfg(target_os = "linux")]
    let exe = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file())
        .unwrap_or(exe);
    let root = if cfg!(windows) {
        hydrus_portable::windows_root(&exe)
    } else {
        None
    }
    .unwrap_or_else(|| {
        exe.parent()
            .expect("Portable executable has no parent folder")
            .to_path_buf()
    });
    let data = root.join("HydrusDatabaseProcessor-data");
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows[0].create = false;
    tauri::Builder::default()
        .setup(move |app| {
            // Config dataDirectory only accepts paths relative to OS app data.
            // The explicit builder accepts the absolute portable directory.
            tauri::WebviewWindowBuilder::from_config(app.handle(), &app.config().app.windows[0])?
                .data_directory(data.clone())
                .build()?;
            Ok(())
        })
        .plugin(tauri_plugin_dialog::init())
        .manage(Running::default())
        .invoke_handler(tauri::generate_handler![
            inspect,
            recover,
            api_inspect,
            cancel,
            save_report,
            gui_ready,
            preview_version,
            check_update,
            install_update
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if let Ok(active) = window.state::<Running>().0.lock() {
                    if let Some(flag) = active.as_ref() {
                        api.prevent_close();
                        flag.store(true, Ordering::Relaxed);
                        let _ = window.emit("recovery-close-pending", ());
                    }
                }
            }
        })
        .run(context)
        .expect("error running Hydrus Database Processor")
}
