//! Repair only indexes in an isolated, byte-verified cache copy.
use super::*;
use sha2::{Digest, Sha256};

const CACHE: &str = "client.caches.db";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheRepairRequest {
    pub source: PathBuf,
    pub output: PathBuf,
    pub offline_confirmed: bool,
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 || meta.file_type().is_symlink()
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn checked_dir(path: &Path) -> Result<PathBuf> {
    let original = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    // Refuse aliases, including junctions in the path, before resolving them.
    for component in original.ancestors() {
        let meta = fs::symlink_metadata(component)?;
        if linked(&meta) || !meta.is_dir() {
            return Err("Use a real, unlinked source/destination directory.".into());
        }
    }
    root(&original)
}

fn absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(format!("Unexpected existing path: {}", path.display()).into()),
        Err(e) => Err(e.into()),
    }
}

fn no_sidecars(source: &Path, names: &[&str]) -> Result<()> {
    for db in names {
        for suffix in SIDECARS {
            let member = source.join(format!("{db}{suffix}"));
            absent(&member)
                .map_err(|e| format!("Sidecars must be absent for this operation: {e}"))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn identity(file: &File) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    if meta.nlink() != 1 {
        return Err("Refusing a hard-linked database file.".into());
    }
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn identity(file: &File) -> Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if info.nNumberOfLinks != 1 || info.dwFileAttributes & 0x400 != 0 {
        return Err("Refusing a hard-linked or reparse database file.".into());
    }
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

fn open_regular(path: &Path, deny_writers: bool) -> Result<File> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || linked(&meta) {
        return Err("Refusing a non-regular or linked database file.".into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    // The Windows source handle prevents writers or deletion during the repair.
    #[cfg(windows)]
    if deny_writers {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // FILE_SHARE_READ only
    }
    #[cfg(not(windows))]
    let _ = deny_writers;
    let file = options.open(path)?;
    if !file.metadata()?.is_file() || linked(&file.metadata()?) {
        return Err("Opened path is not a regular database file.".into());
    }
    identity(&file)?;
    Ok(file)
}

fn same_source(source: &Path, input: &File, before: &Stamp, id: (u64, u64)) -> Result<()> {
    no_sidecars(source, &DBS)?;
    let reopened = open_regular(&source.join(CACHE), true)?;
    if identity(input)? != id
        || identity(&reopened)? != id
        || &stamp(&input.metadata()?)? != before
        || &stamp(&reopened.metadata()?)? != before
    {
        return Err("Source changed during cache repair; candidate is not validated.".into());
    }
    Ok(())
}

fn hash_stream(
    mut input: &File,
    mut output: Option<&mut File>,
    total: u64,
    phase: &str,
    job: &Job,
) -> Result<String> {
    use std::io::{Seek, SeekFrom};
    input.seek(SeekFrom::Start(0))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 4 * 1024 * 1024];
    let mut done = 0u64;
    let mut last = Instant::now() - Duration::from_secs(1);
    loop {
        job.check()?;
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        done = done.checked_add(n as u64).ok_or("File length overflow")?;
        if done > total {
            return Err("File grew during the copy/verification phase.".into());
        }
        hasher.update(&buf[..n]);
        if let Some(dst) = &mut output {
            dst.write_all(&buf[..n])?;
        }
        if last.elapsed() >= Duration::from_millis(500) || done == total {
            job.copy_progress(phase.to_owned(), done, total);
            last = Instant::now();
        }
    }
    if done != total {
        return Err("File length changed during copy/verification.".into());
    }
    job.check()?;
    Ok(hex::encode(hasher.finalize()))
}

fn reindex(path: &Path, job: &Job) -> Result<()> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(2))?;
    let heartbeat = job.clone();
    let mut last = Instant::now();
    db.progress_handler(
        10_000,
        Some(move || {
            if last.elapsed() >= Duration::from_secs(5) {
                heartbeat.event("REINDEX · SQLite VM active", None, true);
                last = Instant::now();
            }
            heartbeat.cancelled.load(Ordering::Relaxed)
        }),
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;")?;
    let mode: String = db.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err("Cannot establish isolated DELETE-journal mode for the copy.".into());
    }
    job.check()?;
    // The transaction rolls back on error/cancellation or on connection drop.
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch("REINDEX;")?;
    job.check()?;
    tx.commit()?;
    db.close().map_err(|(_, error)| error.into())
}

fn storage_required(bytes: u64) -> u64 {
    // ponytail: conservative estimate for one copy, rollback journal and SQLite
    // temporary sorter data; SQLite/OS may still exhaust storage during REINDEX.
    bytes.saturating_mul(3).saturating_add(64 * 1024 * 1024)
}

fn check_cache_storage(required: u64, free: u64) -> Result<()> {
    if free < required {
        return Err(format!(
            "Not enough free storage for cache copy, rollback journal and scratch: estimated {}, available {}.",
            human_size(required), human_size(free)
        ).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn low_space_is_refused_without_override() {
        let required = storage_required(1024 * 1024 * 100);
        assert!(check_cache_storage(required, required - 1).is_err());
        assert!(check_cache_storage(required, required).is_ok());
        assert_eq!(storage_required(u64::MAX), u64::MAX);
    }
}

pub fn repair_cache(req: CacheRepairRequest, job: &Job) -> Result<Value> {
    if !req.offline_confirmed {
        return Err("Confirm Hydrus is completely stopped.".into());
    }
    job.check()?;
    let source = checked_dir(&req.source)?;
    let parent = checked_dir(
        req.output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let output = parent.join(
        req.output
            .file_name()
            .ok_or("Choose a new repair directory.")?,
    );
    if output == source || output.starts_with(&source) {
        return Err("Choose a NEW repair directory outside the source.".into());
    }
    absent(&output)?;
    no_sidecars(&source, &DBS)?;
    let input = open_regular(&source.join(CACHE), true)?;
    let before = stamp(&input.metadata()?)?;
    let id = identity(&input)?;
    if before.len == 0 {
        return Err("Cache file is empty; cannot rebuild indexes.".into());
    }
    let required = storage_required(before.len);
    let free = fs2::available_space(&parent)?;
    check_cache_storage(required, free)?;
    same_source(&source, &input, &before, id)?;
    fs::create_dir(&output)?;
    let partial_name = "client.caches.db.partial";
    let partial = output.join(partial_name);
    let candidate = output.join(CACHE);
    let report_path = output.join("report.json");
    let mut report = json!({
        "format": 1, "mode": "cache-repair", "status": "copying",
        "source_bytes": before.len,
        "selected_databases": [CACHE],
        "source_modified_by_processor": false,
        "storage_preflight": {"estimated_required_bytes": required, "available_bytes": free},
        "candidate_ready_for_hydrus": false,
        "files": { (CACHE): { "status": "copying", "bytes": before.len, "method": "verified_copy_reindex" } },
        "partial_path": partial,
        "warning": "Cache-only index repair. Never replace the source automatically. A clean SQLite check is not proof of Hydrus usability or absence of data loss."
    });
    write_report(&report_path, &report)?;
    let job = job.for_database(CACHE);
    let result = (|| -> Result<()> {
        job.mark(
            "copying",
            "Copying only client.caches.db, hashing source bytes",
        );
        let mut out = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&partial)?;
        let copy_id = identity(&out)?;
        let source_hash = hash_stream(
            &input,
            Some(&mut out),
            before.len,
            "Copying and hashing cache",
            &job,
        )?;
        out.sync_all()?;
        drop(out);
        same_source(&source, &input, &before, id)?;

        report["status"] = json!("verifying");
        write_report(&report_path, &report)?;
        job.mark(
            "verifying",
            "Verifying SHA-256 of isolated copy and unchanged source",
        );
        let copied = open_regular(&partial, false)?;
        if identity(&copied)? != copy_id
            || hash_stream(
                &copied,
                None,
                before.len,
                "Verifying copied cache SHA-256",
                &job,
            )? != source_hash
            || hash_stream(&input, None, before.len, "Rechecking source SHA-256", &job)?
                != source_hash
        {
            return Err("Cache copy or source SHA-256 mismatch; REINDEX was not started.".into());
        }
        same_source(&source, &input, &before, id)?;
        drop(copied);
        no_sidecars(&output, &[partial_name])?;
        report["source_copy_sha256"] = json!(source_hash);
        report["copy_verified"] = json!(true);

        report["status"] = json!("reindexing");
        write_report(&report_path, &report)?;
        job.mark(
            "reindexing",
            "Rebuilding indexes on the verified copy only (REINDEX)",
        );
        // Confirm the isolated, private output file still has the created identity.
        if identity(&open_regular(&partial, false)?)? != copy_id {
            return Err("The isolated copy changed before REINDEX.".into());
        }
        reindex(&partial, &job)?;
        report["reindex_completed"] = json!(true);
        no_sidecars(&output, &[partial_name])?;

        report["status"] = json!("checking");
        write_report(&report_path, &report)?;
        job.mark(
            "checking",
            "Checking repaired cache copy (PRAGMA integrity_check(50))",
        );
        if identity(&open_regular(&partial, false)?)? != copy_id {
            return Err("The isolated copy changed before integrity validation.".into());
        }
        let db = reader(&partial, &job, true)?;
        let checks = integrity(&db, true)?;
        drop(db);
        job.check()?;
        same_source(&source, &input, &before, id)?;
        no_sidecars(&output, &[partial_name])?;
        report["files"][CACHE]["integrity"] = json!(checks);
        if ok(&checks) {
            absent(&candidate)?;
            if identity(&open_regular(&partial, false)?)? != copy_id {
                return Err("The isolated copy changed before candidate validation.".into());
            }
            // A verified but not-yet-Hydrus-validated candidate gets the normal
            // filename only at the end. A failed/cancelled copy remains .partial.
            let mut isolated = tempfile::TempPath::try_from_path(&partial)?;
            isolated.disable_cleanup(true);
            isolated.persist_noclobber(&candidate)?;
            report["status"] = json!("candidate_needs_hydrus_validation");
            report["candidate_path"] = json!(candidate);
            report["partial_path"] = Value::Null;
            report["files"][CACHE]["status"] = json!("sqlite_ok");
            job.mark(
                "sqlite_ok",
                "Cache copy passed native full integrity check; Hydrus validation still required",
            );
        } else {
            report["status"] = json!("integrity_errors");
            report["files"][CACHE]["status"] = json!("integrity_errors");
            job.mark(
                "integrity_errors",
                "REINDEX completed, but full integrity errors remain. Do not use this copy.",
            );
        }
        Ok(())
    })();
    if let Err(error) = result {
        report["status"] = json!("interrupted_or_failed");
        report["files"][CACHE]["status"] = json!("failed");
        report["files"][CACHE]["error"] = json!(error.to_string());
        report["error"] = json!(error.to_string());
        let _ = write_report(&report_path, &report);
        return Err(format!("{error} | Isolated output: {}", output.display()).into());
    }
    write_report(&report_path, &report)?;
    Ok(report)
}
