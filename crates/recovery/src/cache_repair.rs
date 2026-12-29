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
    #[serde(default)]
    pub advanced_repair: bool,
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
    let mut db = writable_copy(path, job)?;
    job.check()?;
    // The transaction rolls back on error/cancellation or on connection drop.
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch("REINDEX;")?;
    job.check()?;
    tx.commit()?;
    db.close().map_err(|(_, error)| error.into())
}

/// Accept only SQLite's known, narrowly repairable residual diagnostics.
fn residual_plan(checks: &[String]) -> Option<(BTreeSet<String>, bool)> {
    // integrity_check(50) can truncate its diagnostics. Do not try advanced
    // repair if there may be hidden corruption beyond the report.
    if checks.iter().map(|c| c.lines().count()).sum::<usize>() >= 50 {
        return None;
    }
    let mut fts = BTreeSet::new();
    let mut orphan = false;
    for line in checks.iter().flat_map(|message| message.lines()) {
        if line == "*** in database main ***" {
            continue;
        }
        if let Some(page) = line.strip_prefix("Page ").and_then(|v| v.strip_suffix(": never used")) {
            if !page.is_empty() && page.bytes().all(|b| b.is_ascii_digit()) {
                orphan = true;
                continue;
            }
        }
        if let Some(name) = line
            .strip_prefix("malformed inverted index for FTS4 table main.")
            .or_else(|| line.strip_prefix("malformed inverted index for FTS3 table main."))
        {
            if simple_identifier(name) {
                fts.insert(name.to_owned());
                continue;
            }
        }
        return None;
    }
    if fts.is_empty() && !orphan { None } else { Some((fts, orphan)) }
}

fn simple_identifier(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Refuse complex, external-content, contentless and custom-tokenizer schemas.
/// A standard internal-content FTS3/4 declaration has only simple column names.
fn internal_fts_content(db: &Connection, name: &str) -> Result<String> {
    let sql: String = db.query_row(
        "SELECT sql FROM main.sqlite_schema WHERE name=?1 AND type='table'",
        [name],
        |row| row.get(0),
    )?;
    let (head, tail) = sql.split_once('(').ok_or("Unexpected FTS table schema.")?;
    let head: Vec<_> = head.split_whitespace().collect();
    if head.len() != 6
        || !head[0].eq_ignore_ascii_case("create")
        || !head[1].eq_ignore_ascii_case("virtual")
        || !head[2].eq_ignore_ascii_case("table")
        || head[3] != name
        || !head[4].eq_ignore_ascii_case("using")
        || !(head[5].eq_ignore_ascii_case("fts3") || head[5].eq_ignore_ascii_case("fts4"))
    {
        return Err("Unsupported FTS3/4 declaration (only standard internal-content tables are eligible).".into());
    }
    let columns: Vec<_> = tail.trim().trim_end_matches(';').strip_suffix(')')
        .ok_or("Unexpected FTS table schema.")?.split(',').map(str::trim).collect();
    if columns.is_empty() || columns.iter().any(|c| !simple_identifier(c)) {
        return Err("Unsupported FTS options, external/contentless table or non-simple columns.".into());
    }
    let content = format!("{name}_content");
    let regular: i64 = db.query_row(
        "SELECT count(*) FROM main.sqlite_schema WHERE name=?1 AND type='table' AND rootpage>0",
        [&content], |row| row.get(0),
    )?;
    if regular != 1 {
        return Err("FTS content backing table is not a regular table.".into());
    }
    let expected: Vec<_> = std::iter::once("docid".to_owned()).chain(
        columns.iter().enumerate().map(|(i, column)| format!("c{i}{column}"))
    ).collect();
    let actual: Vec<(String, String, i64)> = query(db,
        &format!("PRAGMA main.table_info({})", ident(&content)),
        |row| Ok((row.get(1)?, row.get(2)?, row.get(5)?)),
    )?;
    if actual.iter().map(|c| &c.0).ne(expected.iter())
        || !actual.first().is_some_and(|c| c.1.eq_ignore_ascii_case("integer") && c.2 == 1)
        || actual.iter().skip(1).any(|c| c.2 != 0)
    {
        return Err("FTS internal-content shadow schema is not verified.".into());
    }
    for suffix in ["segments", "segdir"] {
        let count: i64 = db.query_row(
            "SELECT count(*) FROM main.sqlite_schema WHERE name=?1 AND type='table' AND rootpage>0",
            [format!("{name}_{suffix}")], |row| row.get(0),
        )?;
        if count != 1 {
            return Err("FTS index shadow tables are missing.".into());
        }
    }
    Ok(content)
}

fn writable_copy(path: &Path, job: &Job) -> Result<Connection> {
    let mut db = Connection::open_with_flags(path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;")?;
    let mode: String = db.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err("Cannot establish isolated DELETE-journal mode.".into());
    }
    let heartbeat = job.clone();
    let mut last = Instant::now();
    db.progress_handler(10_000, Some(move || {
        if last.elapsed() >= Duration::from_secs(5) {
            heartbeat.event("SQLite repair active", None, true);
            last = Instant::now();
        }
        heartbeat.cancelled.load(Ordering::Relaxed)
    }))?;
    Ok(db)
}

fn rebuild_fts(path: &Path, names: &BTreeSet<String>, job: &Job) -> Result<Value> {
    let mut db = writable_copy(path, job)?;
    let targets: Vec<_> = names.iter().map(|name| 
        internal_fts_content(&db, name).map(|content| (name, content))
    ).collect::<Result<_>>()?;
    let mut rebuilt = Vec::new();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for (name, content) in targets {
        job.check()?;
        let quoted = ident(name);
        let count_sql = format!("SELECT count(*) FROM main.{}", ident(&content));
        let before = scalar(&tx, &count_sql)?;
        tx.execute(&format!("INSERT INTO main.{quoted} ({quoted}) VALUES ('rebuild')"), [])?;
        tx.execute(&format!("INSERT INTO main.{quoted} ({quoted}) VALUES ('integrity-check')"), [])?;
        let after = scalar(&tx, &count_sql)?;
        if before != after {
            return Err("FTS content row count changed; rolling back rebuild.".into());
        }
        rebuilt.push(json!({"table": name, "content_rows": after, "integrity_check": "ok"}));
    }
    job.check()?;
    tx.commit()?;
    db.close().map_err(|(_, error)| error)?;
    Ok(json!(rebuilt))
}

fn compact_copy(path: &Path, compact: &Path, job: &Job) -> Result<(u64, u64)> {
    job.check()?;
    absent(compact)?;
    let empty = OpenOptions::new().create_new(true).write(true).open(compact)?;
    let compact_id = identity(&empty)?;
    drop(empty);
    let target = compact.to_str().ok_or("Destination path must be UTF-8 for SQLite.")?;
    let db = writable_copy(path, job)?;
    job.check()?;
    db.execute("VACUUM INTO ?1", [target])?;
    job.check()?;
    db.close().map_err(|(_, error)| error)?;
    let file = OpenOptions::new().write(true).open(compact)?;
    if identity(&file)? != compact_id {
        return Err("Compact candidate path changed during VACUUM INTO.".into());
    }
    file.sync_all()?;
    Ok(compact_id)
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
    fn residual_plan_rejects_unknown_or_truncated_diagnostics() {
        assert!(residual_plan(&["Page 42: never used".into(),
            "malformed inverted index for FTS4 table main.synthetic".into()]).is_some());
        assert!(residual_plan(&["Page 42: never used".into(),
            "row 1 missing from index ordinary_index".into()]).is_none());
        assert!(residual_plan(&["malformed inverted index for FTS4 table main.bad;DROP".into()]).is_none());
        assert!(residual_plan(&vec!["Page 42: never used".into(); 50]).is_none());
    }

    #[test]
    fn only_standard_internal_fts_schemas_pass() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE external_content(id INTEGER PRIMARY KEY, subtag);
            CREATE VIRTUAL TABLE valid_fts USING fts4 ( subtag );
            CREATE VIRTUAL TABLE external_fts USING fts4 ( subtag, content=external_content );
            CREATE VIRTUAL TABLE contentless_fts USING fts4 ( subtag, content='' );
            CREATE VIRTUAL TABLE tokenizer_fts USING fts4 ( subtag, tokenize=porter );").unwrap();
        assert_eq!(internal_fts_content(&db,"valid_fts").unwrap(), "valid_fts_content");
        for name in ["external_content","external_fts","contentless_fts","tokenizer_fts"] {
            assert!(internal_fts_content(&db,name).is_err(), "{name}");
        }
    }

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
    let required = if req.advanced_repair { storage_required(before.len).saturating_add(before.len) } else { storage_required(before.len) };
    let free = fs2::available_space(&parent)?;
    check_cache_storage(required, free)?;
    same_source(&source, &input, &before, id)?;
    fs::create_dir(&output)?;
    let partial_name = "client.caches.db.partial";
    let partial = output.join(partial_name);
    let candidate = output.join(CACHE);
    let compact = output.join("client.caches.db.compact.partial");
    let report_path = output.join("report.json");
    let mut report = json!({
        "format": 1, "mode": "cache-repair", "status": "copying",
        "source_bytes": before.len,
        "selected_databases": [CACHE],
        "source_modified_by_processor": false,
        "storage_preflight": {"estimated_required_bytes": required, "available_bytes": free},
        "candidate_ready_for_hydrus": false,
        "advanced_repair_enabled": req.advanced_repair,
        "files": { (CACHE): { "status": "copying", "bytes": before.len, "method": "verified_copy_reindex" } },
        "partial_path": partial,
        "warning": "Cache-only repair. Never replace the source automatically. A clean SQLite check is not proof of Hydrus usability or absence of data loss. VACUUM can change implicit rowids; validate Hydrus before any replacement."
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
        let mut checks = integrity(&db, true)?;
        drop(db);
        job.check()?;
        same_source(&source, &input, &before, id)?;
        no_sidecars(&output, &[partial_name])?;
        report["files"][CACHE]["integrity"] = json!(checks);
        let mut final_path = &partial;
        let mut final_id = copy_id;
        if req.advanced_repair && !ok(&checks) {
            report["post_reindex_integrity"] = json!(checks);
            if let Some((names, _)) = residual_plan(&checks) {
                let actual = fs::metadata(&partial)?.len();
                let extra_required = storage_required(actual);
                let free = fs2::available_space(&output)?;
                report["advanced_storage_preflight"] =
                    json!({"estimated_required_bytes": extra_required, "available_bytes": free});
                write_report(&report_path, &report)?;
                check_cache_storage(extra_required, free)?;
                if identity(&open_regular(&partial, false)?)? != copy_id {
                    return Err("The isolated copy changed before advanced repair.".into());
                }
                if !names.is_empty() {
                    job.mark("fts_rebuilding", "Rebuilding only verified internal-content FTS3/4 indexes");
                    report["status"] = json!("fts_rebuilding");
                    write_report(&report_path, &report)?;
                    report["fts_rebuilt"] = rebuild_fts(&partial, &names, &job)?;
                    no_sidecars(&output, &[partial_name])?;
                    let db = reader(&partial, &job, true)?;
                    checks = integrity(&db, true)?;
                    drop(db);
                    report["post_fts_integrity"] = json!(checks);
                    report["files"][CACHE]["integrity"] = json!(checks);
                    write_report(&report_path, &report)?;
                }
                // VACUUM INTO is allowed only if the remaining diagnostic is
                // orphan pages, not arbitrary structure/content damage.
                if residual_plan(&checks).is_some_and(|(fts, orphan)| fts.is_empty() && orphan) {
                    job.check()?;
                    let actual = fs::metadata(&partial)?.len();
                    let required = storage_required(actual);
                    let free = fs2::available_space(&output)?;
                    report["compact_storage_preflight"] =
                        json!({"estimated_required_bytes": required, "available_bytes": free});
                    write_report(&report_path, &report)?;
                    check_cache_storage(required, free)?;
                    same_source(&source, &input, &before, id)?;
                    if identity(&open_regular(&partial, false)?)? != copy_id {
                        return Err("The isolated copy changed before compaction.".into());
                    }
                    report["status"] = json!("compacting");
                    report["compact_partial_path"] = json!(compact);
                    write_report(&report_path, &report)?;
                    job.mark("compacting", "Copying live cache pages into a separate compact file (VACUUM INTO)");
                    final_id = compact_copy(&partial, &compact, &job)?;
                    no_sidecars(&output, &["client.caches.db.compact.partial", partial_name])?;
                    job.mark("checking", "Checking compact cache candidate (PRAGMA integrity_check(50))");
                    let db = reader(&compact, &job, true)?;
                    checks = integrity(&db, true)?;
                    drop(db);
                    final_path = &compact;
                    report["compaction_completed"] = json!(true);
                }
                report["files"][CACHE]["integrity"] = json!(checks);
            } else {
                report["advanced_skipped_reason"] = json!("Residual diagnostics include unsupported corruption.");
            }
        }
        job.check()?;
        same_source(&source, &input, &before, id)?;
        if ok(&checks) {
            absent(&candidate)?;
            if identity(&open_regular(final_path, false)?)? != final_id {
                return Err("The isolated copy changed before candidate validation.".into());
            }
            // A verified but not-yet-Hydrus-validated candidate gets the normal
            // filename only at the end. A failed/cancelled copy remains .partial.
            let mut isolated = tempfile::TempPath::try_from_path(final_path)?;
            isolated.disable_cleanup(true);
            isolated.persist_noclobber(&candidate)?;
            report["status"] = json!("candidate_needs_hydrus_validation");
            report["candidate_path"] = json!(candidate);
            if final_path == &partial {
                report["partial_path"] = Value::Null;
            } else {
                report["compact_partial_path"] = Value::Null;
                report["retained_intermediate_path"] = json!(partial);
            }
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
                "Repair completed, but full integrity errors remain. Do not use this copy.",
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
