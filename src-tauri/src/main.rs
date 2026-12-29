#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod report;
use hydrus_portable::log::OperationLog;
use hydrus_recovery::{
    CacheRepairRequest, InspectRequest, Job, RecoverRequest, Result as RecoveryResult,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{path::BaseDirectory, Emitter, Manager, State};

#[derive(Default)]
struct Running(Mutex<Option<Arc<AtomicBool>>>);
struct PortableData(PathBuf);
async fn task(
    app: tauri::AppHandle,
    name: &'static str,
    detail: String,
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
    let log = app.state::<OperationLog>().inner().clone();
    log_event(&app, &log, &format!("START {name}: {detail}"));
    let progress_app = app.clone();
    let progress_log = log.clone();
    let sampled = Mutex::new(HashMap::<String, Instant>::new());
    let started = Instant::now();
    let started_at = report::unix_ms();
    let phases = Arc::new(Mutex::new(report::Phases::default()));
    let progress_phases = phases.clone();
    let job = Job::new(flag.clone(), move |p| {
        if let Ok(mut phases) = progress_phases.lock() {
            phases.observe(&p, started.elapsed().as_millis() as u64);
        }
        let mut counts = String::new();
        let bytes = p.bytes_done.zip(p.bytes_total);
        let pages = p.pages_done.zip(p.pages_total);
        let periodic = bytes.or(pages);
        if let Some((done, total)) = bytes {
            counts = format!(" | bytes {done}/{total}");
        }
        if let Some((done, total)) = pages {
            counts = format!(" | pages {done}/{total}");
        }
        if let Some((done, total)) = p.coverage_bytes_done.zip(p.coverage_bytes_total) {
            counts.push_str(&format!(" | unique bytes read {done}/{total}"));
        }
        if let Some((done, total)) = p.tables_done.zip(p.tables_total) {
            counts.push_str(&format!(" | table checks {done}/{total}"));
        }
        // Copy/backup UI progress is twice per second. Log at most every five seconds,
        // plus completion, independently for each database/phase.
        let should_log = periodic
            .map(|(done, total)| {
                if done >= total {
                    return true;
                }
                let Ok(mut last) = sampled.lock() else {
                    return false;
                };
                let key = format!(
                    "{}:{}",
                    p.database.as_deref().unwrap_or("operation"),
                    p.message
                );
                let now = Instant::now();
                if last
                    .get(&key)
                    .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(5))
                {
                    return false;
                }
                last.insert(key, now);
                true
            })
            .unwrap_or(true);
        if should_log {
            log_event(
                &progress_app,
                &progress_log,
                &format!(
                    "{} | {} | {} | {}{}",
                    name,
                    p.database.as_deref().unwrap_or("-"),
                    p.status.as_deref().unwrap_or("progress"),
                    p.message,
                    counts
                ),
            );
        }
        let _ = progress_app.emit("recovery-progress", p);
    });
    let result = tauri::async_runtime::spawn_blocking(move || run(job)).await;
    let mut result = result
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
    if let Ok(result) = &mut result {
        if let Ok(phases) = phases.lock() {
            phases.add_to(result, preview_number(), started_at, started, name);
        }
    }
    match &result {
        Ok(report) => {
            let status = report
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            log_event(
                &app,
                &log,
                &format!(
                    "END {name}: {status} | elapsed {}s",
                    started.elapsed().as_secs()
                ),
            );
            for map in ["members", "files", "data_exports"] {
                if let Some(items) = report.get(map).and_then(Value::as_object) {
                    for (key, item) in items {
                        let status = item
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown");
                        let rows = item
                            .get("rows")
                            .and_then(Value::as_u64)
                            .map(|n| format!(" | rows {n}"))
                            .unwrap_or_default();
                        log_event(
                            &app,
                            &log,
                            &format!("RESULT {name} | {map}/{key}: {status}{rows}"),
                        );
                        if name != "API inspection" {
                            if let Some(error) = item
                                .get("error")
                                .or_else(|| item.get("metadata_error"))
                                .and_then(Value::as_str)
                            {
                                log_event(
                                    &app,
                                    &log,
                                    &format!("WARNING {name} | {map}/{key}: {error}"),
                                );
                            }
                            if let Some(errors) = item.get("integrity").and_then(Value::as_array) {
                                for error in errors
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .filter(|s| *s != "ok")
                                    .take(50)
                                {
                                    log_event(
                                        &app,
                                        &log,
                                        &format!("INTEGRITY {name} | {key}: {error}"),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            if let Some(status) = report
                .get("reference_validation")
                .and_then(|r| r.get("status"))
                .and_then(Value::as_str)
            {
                log_event(
                    &app,
                    &log,
                    &format!("RESULT {name} | reference validation: {status}"),
                );
            }
        }
        Err(e) => {
            let kind = if flag.load(Ordering::Relaxed) {
                "STOPPED"
            } else {
                "ERROR"
            };
            // API errors never include raw response bodies or credentials in the persistent log.
            let reason = if name == "API inspection" {
                "API operation failed"
            } else {
                e.as_str()
            };
            log_event(
                &app,
                &log,
                &format!(
                    "{kind} {name} | elapsed {}s | {reason}",
                    started.elapsed().as_secs()
                ),
            );
        }
    }
    if let Ok(mut active) = app.state::<Running>().0.lock() {
        *active = None;
    }
    result
}
fn log_event(app: &tauri::AppHandle, log: &OperationLog, message: &str) {
    let had_error = log.error().is_some();
    if !log.record(message) && !had_error {
        let _ = app.emit(
            "operation-log-error",
            log.error()
                .unwrap_or_else(|| "Operation log unavailable".into()),
        );
    }
}
#[tauri::command]
fn log_status(log: State<'_, OperationLog>) -> Value {
    serde_json::json!({"folder":log.dir(), "error":log.error()})
}
#[tauri::command]
fn open_log_folder(log: State<'_, OperationLog>) -> Result<(), String> {
    #[cfg(windows)]
    let program = "explorer.exe";
    #[cfg(target_os = "linux")]
    let program = "xdg-open";
    #[cfg(target_os = "macos")]
    let program = "open";
    std::fs::create_dir_all(log.dir()).map_err(|e| e.to_string())?;
    std::process::Command::new(program)
        .arg(log.dir())
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}
#[tauri::command]
async fn inspect(
    app: tauri::AppHandle,
    request: InspectRequest,
    databases: Option<Vec<String>>,
) -> Result<Value, String> {
    let detail = format!(
        "{} integrity check | workers {} | SQLite cache budget {} MiB",
        if request.parallel_tables {
            "parallel table"
        } else if request.full {
            "full"
        } else {
            "quick"
        },
        request.workers,
        request.cache_mib
    );
    task(
        app,
        "Offline inspection",
        detail,
        move |job| match databases {
            Some(names) => hydrus_recovery::inspect_selected(request, names, &job),
            None => hydrus_recovery::inspect(request, &job),
        },
    )
    .await
}
#[tauri::command]
async fn resolve_check_targets(
    app: tauri::AppHandle,
    request: hydrus_recovery::ResolveRequest,
) -> Result<Value, String> {
    task(
        app,
        "Schema lookup",
        "Read-only SQLite schema; pasted content is not logged".into(),
        move |job| hydrus_recovery::resolve_check_targets(request, &job),
    )
    .await
}
#[tauri::command]
async fn inspect_targets(
    app: tauri::AppHandle,
    request: hydrus_recovery::TargetRequest,
) -> Result<Value, String> {
    let detail = format!("{} selected table checks (partial)", request.targets.len());
    task(app, "Targeted inspection", detail, move |job| {
        hydrus_recovery::inspect_targets(request, &job)
    })
    .await
}
#[tauri::command]
async fn repair_cache(app: tauri::AppHandle, request: CacheRepairRequest) -> Result<Value, String> {
    task(
        app,
        "Cache copy repair",
        "Only client.caches.db; verified copy, REINDEX, full integrity check".into(),
        move |job| hydrus_recovery::repair_cache(request, &job),
    )
    .await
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
    let detail = format!(
        "export metadata: {} | allow low storage: {}",
        request.export_metadata, request.allow_low_space
    );
    task(app, "Recovery", detail, move |job| {
        hydrus_recovery::recover(request, &tool, &job)
    })
    .await
}
#[tauri::command]
async fn api_inspect(app: tauri::AppHandle, port: u16, key: String) -> Result<Value, String> {
    task(
        app,
        "API inspection",
        "localhost read-only".into(),
        move |job| hydrus_recovery::api_inventory(port, &key, &job),
    )
    .await
}
#[tauri::command]
fn cancel(
    app: tauri::AppHandle,
    state: State<'_, Running>,
    log: State<'_, OperationLog>,
) -> Result<(), String> {
    if let Some(flag) = state
        .0
        .lock()
        .map_err(|_| "Task lock unavailable")?
        .as_ref()
    {
        flag.store(true, Ordering::Relaxed);
        log_event(&app, &log, "CANCEL requested");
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
async fn check_update(
    data: State<'_, PortableData>,
) -> Result<hydrus_portable::UpdateStatus, String> {
    let data = data.0.clone();
    tauri::async_runtime::spawn_blocking(move || {
        match hydrus_portable::check(preview_number(), update_asset()) {
            Ok(status) => {
                // Changelog display works offline; cached metadata can never authorize installation.
                if !status.releases.is_empty() {
                    let _ = hydrus_portable::preferences::save_history(&data, &status.releases);
                }
                Ok(status)
            }
            Err(error) => {
                let releases =
                    hydrus_portable::preferences::load_history(&data).unwrap_or_default();
                if releases.is_empty() {
                    return Err(error.to_string());
                }
                Ok(hydrus_portable::UpdateStatus {
                    available: None,
                    releases,
                    cached: true,
                })
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
fn load_release_history(
    data: State<'_, PortableData>,
) -> Result<Vec<hydrus_portable::ReleaseEntry>, String> {
    hydrus_portable::preferences::load_history(&data.0).map_err(|e| e.to_string())
}
#[tauri::command]
fn load_paths(
    data: State<'_, PortableData>,
) -> Result<hydrus_portable::preferences::Paths, String> {
    hydrus_portable::preferences::load_paths(&data.0).map_err(|e| e.to_string())
}
#[tauri::command]
fn save_paths(
    data: State<'_, PortableData>,
    paths: hydrus_portable::preferences::Paths,
) -> Result<(), String> {
    hydrus_portable::preferences::save_paths(&data.0, &paths).map_err(|e| e.to_string())
}
#[tauri::command]
async fn validate_paths(
    paths: hydrus_portable::preferences::Paths,
) -> Result<hydrus_portable::preferences::PathStatus, String> {
    tauri::async_runtime::spawn_blocking(move || paths.status())
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
fn open_release(number: u64) -> Result<(), String> {
    if number == 0 {
        return Err("Invalid preview number".into());
    }
    let url = format!(
        "https://github.com/CuddleBear92/Hydrus-Database-Processor/releases/tag/preview-{number}"
    );
    open_public_url(&url)
}
#[tauri::command]
fn open_help_link(link: String) -> Result<(), String> {
    let url = match link.as_str() {
        "sqlite" => "https://www.sqlite.org/pragma.html#pragma_integrity_check",
        "sqlite_recovery" => "https://www.sqlite.org/recovery.html",
        "hydrus_recovery" => "https://hydrusnetwork.github.io/hydrus/help_my_db_is_broke.html",
        "hydrus_api" => "https://hydrusnetwork.github.io/hydrus/client_api.html",
        _ => return Err("Unknown help link".into()),
    };
    open_public_url(url)
}
#[tauri::command]
fn open_diagnostic_link(url: String) -> Result<(), String> {
    if !hydrus_recovery::diagnostic_source_link(&url) {
        return Err("Unknown diagnostic evidence link".into());
    }
    open_public_url(&url)
}
fn open_public_url(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    let program = "explorer.exe";
    #[cfg(target_os = "linux")]
    let program = "xdg-open";
    #[cfg(target_os = "macos")]
    let program = "open";
    std::process::Command::new(program)
        .arg(url)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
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
    let log = app.state::<OperationLog>().inner().clone();
    log_event(&app, &log, &format!("START update to Preview {number}"));
    let update_app = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let progress = |done: u64, total: u64| {
            let _ = update_app.emit(
                "update-download",
                serde_json::json!({"done":done,"total":total}),
            );
        };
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
            hydrus_portable::install_windows(&root, preview_number(), &update, progress)
                .map_err(|e| e.to_string())
        }
        #[cfg(target_os = "linux")]
        {
            let image = std::env::var_os("APPIMAGE")
                .map(PathBuf::from)
                .ok_or("Updates require the portable AppImage.")?;
            hydrus_portable::install_linux(&image, preview_number(), &update, progress)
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
        log_event(&app, &log, "END update: package verified and activated");
        #[cfg(windows)]
        app.exit(0); // launcher notices the changed marker and starts the verified version
        #[cfg(target_os = "linux")]
        app.request_restart();
    } else {
        if let Err(e) = &result {
            log_event(&app, &log, &format!("ERROR update: {e}"));
        }
        if let Ok(mut active) = app.state::<Running>().0.lock() {
            *active = None;
        }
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
    let log = OperationLog::new(data.join("logs"));
    let panic_log = log.clone();
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let where_ = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown location".into());
        panic_log.panic_record(&format!("PANIC at {where_}"));
        previous_hook(info);
    }));
    log.record(&format!(
        "START application | Preview {} | {}",
        preview_number(),
        std::env::consts::OS
    ));
    let exit_log = log.clone();
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows[0].create = false;
    tauri::Builder::default()
        .manage(PortableData(data.clone()))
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
        .manage(log)
        .invoke_handler(tauri::generate_handler![
            inspect,
            resolve_check_targets,
            inspect_targets,
            recover,
            repair_cache,
            api_inspect,
            cancel,
            save_report,
            gui_ready,
            preview_version,
            check_update,
            install_update,
            load_paths,
            load_release_history,
            save_paths,
            validate_paths,
            open_release,
            open_help_link,
            open_diagnostic_link,
            log_status,
            open_log_folder
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if let Ok(active) = window.state::<Running>().0.lock() {
                    if let Some(flag) = active.as_ref() {
                        api.prevent_close();
                        flag.store(true, Ordering::Relaxed);
                        log_event(
                            window.app_handle(),
                            &window.state::<OperationLog>(),
                            "CANCEL requested by window close",
                        );
                        let _ = window.emit("recovery-close-pending", ());
                    }
                }
            }
        })
        .build(context)
        .expect("error running Hydrus Database Processor")
        .run(move |_, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                exit_log.record("END application: clean exit");
            }
        });
}
