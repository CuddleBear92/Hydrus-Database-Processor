//! Offline table resolution and narrowly scoped integrity checks.
use super::*;
use std::io::{Seek, SeekFrom};

const MAX_TEXT: usize = 2 * 1024 * 1024;
const PARTIAL_WARNING: &str = "Partial SQLite integrity checks cover only the selected tables and their indexes. Passing does not establish whole-database integrity or Hydrus usability.";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct Target {
    pub database: String,
    pub table: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetRequest {
    pub source: PathBuf,
    pub offline_confirmed: bool,
    pub targets: Vec<Target>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveRequest {
    pub source: PathBuf,
    pub offline_confirmed: bool,
    pub text: Option<String>,
    pub log_path: Option<PathBuf>,
}
#[derive(Debug, Deserialize)]
struct Mapping {
    version: u32,
    module: String,
    function: String,
    line: u32,
    database: String,
    table: String,
    source: String,
    schema: String,
    reason: String,
}

/// Only evidence links shipped in the local mapping registry may open externally.
pub fn diagnostic_source_link(url: &str) -> bool {
    url.starts_with("https://github.com/hydrusnetwork/hydrus/blob/")
        && serde_json::from_str::<Vec<Mapping>>(include_str!("diagnostic_mappings.json"))
            .is_ok_and(|mappings| mappings.iter().any(|m| m.source == url || m.schema == url))
}

fn command(table: &str) -> String {
    format!("PRAGMA integrity_check('{}')", table.replace('\'', "''"))
}
fn valid_table(table: &str) -> bool {
    !table.is_empty() && table.len() <= 1024 && !table.chars().any(char::is_control)
}
/// Accept precisely PRAGMA integrity_check(<identifier>) with optional ';'.
/// Only a previously allowed database prefix can qualify the command.
fn parse_command(text: &str) -> Option<(Option<String>, String)> {
    let mut text = text.trim();
    let mut database = None;
    if let Some((prefix, rest)) = text.split_once(':') {
        let name = prefix.trim();
        if DBS.contains(&name) {
            database = Some(name.to_owned());
            text = rest.trim();
        }
    }
    let (pragma, rest) = text.split_once(char::is_whitespace)?;
    if !pragma.eq_ignore_ascii_case("pragma") {
        return None;
    }
    let (name, rest) = rest.trim().split_once('(')?;
    if !name.trim().eq_ignore_ascii_case("integrity_check") {
        return None;
    }
    let rest = rest.trim().strip_suffix(';').unwrap_or(rest.trim()).trim();
    let arg = rest.strip_suffix(')')?.trim();
    let mut chars = arg.chars();
    let first = chars.next()?;
    let table = if first == '\'' || first == '"' {
        let mut table = String::new();
        let mut chars = chars.peekable();
        loop {
            let c = chars.next()?;
            if c == first {
                if chars.peek() == Some(&first) {
                    chars.next();
                    table.push(c);
                } else {
                    if chars.next().is_some() {
                        return None;
                    }
                    break;
                }
            } else {
                table.push(c);
            }
        }
        table
    } else if first.is_ascii_alphabetic() || first == '_' {
        if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        arg.to_owned()
    } else {
        return None;
    };
    valid_table(&table).then_some((database, table))
}
fn frame(line: &str) -> Option<(&str, u32, &str)> {
    let (_, rest) = line.trim().split_once("File \"")?;
    let (path, rest) = rest.split_once("\", line ")?;
    let (line, function) = rest.split_once(", in ")?;
    Some((
        path.rsplit(['/', '\\']).next()?,
        line.parse().ok()?,
        function.trim(),
    ))
}
fn version_line(line: &str) -> Option<u32> {
    let s = line.trim().strip_prefix('v')?;
    let (v, _) = s.split_once(',')?;
    v.parse().ok()
}

#[derive(Debug)]
struct Hint {
    database: Option<String>,
    table: String,
    confidence: &'static str,
    reason: String,
    source: Option<String>,
    schema: Option<String>,
}
fn named_database(line: &str) -> Option<String> {
    let (label, name) = line.trim().split_once(':')?;
    (["database", "database file"]
        .iter()
        .any(|s| label.eq_ignore_ascii_case(s))
        && DBS.contains(&name.trim()))
    .then(|| name.trim().to_owned())
}
fn parse_hints(text: &str) -> Result<Vec<Hint>> {
    let lines: Vec<_> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let direct = parse_command(text).or_else(|| {
        if lines.len() != 2 {
            return None;
        }
        let database = named_database(lines[0])?;
        let (qualified, table) = parse_command(
            lines[1]
                .trim()
                .strip_prefix("Suggested check: ")
                .unwrap_or(lines[1].trim()),
        )?;
        if qualified.as_ref().is_some_and(|name| name != &database) {
            return None;
        }
        Some((Some(database), table))
    });
    if let Some((database, table)) = direct {
        return Ok(vec![Hint {
            database,
            table,
            confidence: "explicit",
            reason: "Pasted read-only check command.".into(),
            source: None,
            schema: None,
        }]);
    }
    // A traceback is context, never executable SQL. Limit automatic inference
    // to an explicitly reported SQLite corruption error.
    if !text
        .to_ascii_lowercase()
        .contains("database disk image is malformed")
    {
        return Err("Paste a supported PRAGMA integrity_check('table') command or a Hydrus malformed-database traceback.".into());
    }
    let maps: Vec<Mapping> = serde_json::from_str(include_str!("diagnostic_mappings.json"))?;
    let mut hints = Vec::new();
    let mut version = None;
    let mut explicit_db = None;
    for line in text.lines() {
        if let Some(v) = version_line(line) {
            version = Some(v);
        }
        // Future readable tracebacks may name the owning standard file.
        let trimmed = line.trim();
        if let Some(database) = named_database(trimmed) {
            explicit_db = Some(database);
        }
        if let Some((database, table)) =
            parse_command(trimmed.strip_prefix("Suggested check: ").unwrap_or(trimmed))
        {
            hints.push(Hint {
                database: database.or_else(|| explicit_db.clone()),
                table,
                confidence: "explicit",
                reason: "Read-only diagnostic command supplied in the traceback.".into(),
                source: None,
                schema: None,
            });
        }
        if let Some((module, line, function)) = frame(line) {
            for map in &maps {
                if module != map.module || function != map.function {
                    continue;
                }
                let exact = version == Some(map.version) && line == map.line;
                hints.push(Hint {
                    database:Some(map.database.clone()),
                    table:map.table.clone(),
                    confidence:if exact {"exact_source"} else {"possible_source"},
                    reason:if exact {
                        format!("Hydrus v{} • {} line {} · {}",map.version,map.module,map.line,map.reason)
                    } else {
                        format!("Possible match in v{} (the reported version or line differs); verify manually. {}",map.version,map.reason)
                    },
                    source:Some(map.source.clone()),
                    schema:Some(map.schema.clone()),
                });
            }
        }
    }
    Ok(hints)
}

fn sidecars(before: &BTreeMap<String, Stamp>, name: &str) -> Vec<String> {
    SIDECARS
        .iter()
        .map(|s| format!("{name}{s}"))
        .filter(|n| before.contains_key(n))
        .collect()
}
fn check_input(req: &ResolveRequest) -> Result<String> {
    match (&req.text, &req.log_path) {
        (Some(text), None) if text.len() <= MAX_TEXT => Ok(text.clone()),
        (None, Some(path)) => {
            if !fs::metadata(path)?.is_file() {
                return Err("Choose a regular log file.".into());
            }
            let mut f = File::open(path)?;
            if !f.metadata()?.is_file() {
                return Err("Choose a regular log file.".into());
            }
            let start = f.metadata()?.len().saturating_sub(MAX_TEXT as u64);
            f.seek(SeekFrom::Start(start))?;
            let mut buffer = Vec::new();
            f.take(MAX_TEXT as u64).read_to_end(&mut buffer)?;
            Ok(String::from_utf8_lossy(&buffer).into_owned())
        }
        _ => Err("Supply one traceback, command or log (up to 2 MiB of pasted text).".into()),
    }
}
pub fn resolve_check_targets(req: ResolveRequest, job: &Job) -> Result<Value> {
    if !req.offline_confirmed {
        return Err("Confirm Hydrus is fully shut down first.".into());
    }
    let text = check_input(&req)?;
    let hints = parse_hints(&text)?;
    let root = root(&req.source)?;
    let before = inventory(&root)?;
    let mut schemas = BTreeMap::new();
    let mut unavailable = vec![];
    for name in DBS {
        job.check()?;
        if !before.contains_key(name) {
            continue;
        }
        if !sidecars(&before, name).is_empty() {
            unavailable.push(json!({"database":name,"reason":"Sidecars present; requires separate staged inspection."}));
            continue;
        }
        let checked = reader(&root.join(name), job, true).and_then(|db| tables(&db, "main"));
        match checked {
            Ok(names) => {
                schemas.insert(name, names);
            }
            Err(_) => unavailable
                .push(json!({"database":name,"reason":"Could not read SQLite table schema."})),
        }
    }
    job.check()?;
    if before != inventory(&root)? {
        return Err(
            "Source changed during schema inspection; stop Hydrus and use an offline copy.".into(),
        );
    }
    let mut resolved: BTreeMap<Target, Value> = BTreeMap::new();
    let mut unresolved = vec![];
    for hint in hints {
        let candidates: Vec<_> = schemas
            .iter()
            .filter_map(|(db, names)| {
                names
                    .iter()
                    .find(|name| name.eq_ignore_ascii_case(&hint.table) && valid_table(name))
                    .map(|name| (*db, name.clone()))
            })
            .collect();
        let preferred = hint.database.as_deref();
        if candidates.is_empty() {
            unresolved.push(json!({"database":preferred,"table":hint.table,"reason":"Table not found in readable schemas. No check queued.","evidence":hint.reason,"source":hint.source,"schema":hint.schema}));
            continue;
        }
        // A qualified, explicitly named database disambiguates ownership;
        // inferred exact source matches still require unique schema evidence.
        let mut choices = candidates.clone();
        if hint.confidence == "explicit"
            && preferred.is_some()
            && candidates.iter().any(|(name, _)| Some(*name) == preferred)
        {
            choices.retain(|(name, _)| Some(*name) == preferred);
        }
        let incomplete_scope = !unavailable.is_empty() && preferred.is_none();
        let auto = choices.len() == 1
            && !incomplete_scope
            && hint.confidence != "possible_source"
            && preferred.map_or(true, |name| choices.iter().any(|(db, _)| *db == name));
        for (database, table) in choices {
            let target = Target {
                database: database.to_owned(),
                table,
            };
            let value = json!({"database":target.database,"table":target.table,"command":command(&target.table),
                "autoQueue":auto,"confidence":hint.confidence,"reason":hint.reason,"source":hint.source,"schema":hint.schema});
            // Prefer a confirmed match when multiple traceback lines refer to the same table.
            if auto || !resolved.contains_key(&target) {
                resolved.insert(target, value);
            }
        }
    }
    Ok(
        json!({"candidates":resolved.into_values().collect::<Vec<_>>(),"unresolved":unresolved,"unavailable":unavailable,
        "notice":"Only verified table names are listed. Ambiguous or unsupported traceback matches need manual selection. Attribution is not proof of corruption. Selected log files use only the last 2 MiB.",
        "warning":PARTIAL_WARNING}),
    )
}

pub fn inspect_targets(req: TargetRequest, job: &Job) -> Result<Value> {
    if !req.offline_confirmed {
        return Err("Confirm Hydrus is fully shut down first.".into());
    }
    if req.targets.is_empty()
        || req.targets.len() > 128
        || req
            .targets
            .iter()
            .any(|t| !DBS.contains(&t.database.as_str()) || !valid_table(&t.table))
    {
        return Err(
            "Select between 1 and 128 valid table checks from standard database files.".into(),
        );
    }
    let root = root(&req.source)?;
    let before = inventory(&root)?;
    let targets: BTreeSet<_> = req.targets.into_iter().collect();
    let mut report = json!({"format":1,"mode":"targeted-inspection","check":"table_integrity_check","sqlite_version":rusqlite::version(),"members":{},"source_bytes":before.values().map(|s|s.len).sum::<u64>(),"warning":PARTIAL_WARNING});
    for t in &targets {
        job.for_database(&format!("{} · {}", t.database, t.table))
            .mark(
                "queued",
                format!("Queued partial check: {}", command(&t.table)),
            );
    }
    for t in targets {
        job.check()?;
        if before != inventory(&root)? {
            return Err(
                "Source changed before target check. Stop Hydrus and use an offline copy.".into(),
            );
        }
        let label = format!("{} · {}", t.database, t.table);
        let job = job.for_database(&label);
        let start = Instant::now();
        let sidecars = sidecars(&before, &t.database);
        let sql = command(&t.table);
        let mut row = json!({"database":t.database,"table":t.table,"command":sql,"implementation_sql":"SELECT integrity_check FROM pragma_integrity_check(?1)","bytes":before.get(&t.database).map(|s|s.len).unwrap_or(0),"sidecars":sidecars});
        if !before.contains_key(&t.database) {
            row["status"] = json!("missing");
        } else if !sidecars.is_empty() {
            row["status"] = json!("needs_staged_check");
        } else {
            job.say(format!("Partial check · {sql}"));
            let result = (|| -> Result<Option<Vec<String>>> {
                let db = reader(&root.join(&t.database), &job, true)?;
                if !tables(&db, "main")?.contains(&t.table) {
                    return Ok(None);
                }
                // Bind a text table identifier instead of running pasted SQL.
                // An unquoted numeric PRAGMA argument would mean a global
                // check's error limit; the parser never accepts that syntax.
                let mut stmt =
                    db.prepare("SELECT integrity_check FROM pragma_integrity_check(?1)")?;
                let rows = stmt
                    .query_map([&t.table], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(Some(rows))
            })();
            job.check()?;
            match result {
                Ok(Some(rows)) => {
                    row["status"] = json!(if ok(&rows) {
                        "partial_ok"
                    } else {
                        "integrity_errors"
                    });
                    row["integrity"] = json!(rows);
                }
                Ok(None) => {
                    row["status"] = json!("missing_target");
                    row["error"] = json!("Table no longer exists; no integrity check ran.");
                }
                Err(e) => {
                    row["status"] = json!("unreadable");
                    row["error"] = json!(e.to_string());
                }
            }
        }
        row["elapsed_ms"] = json!(start.elapsed().as_millis() as u64);
        job.mark(
            row["status"].as_str().unwrap_or("unknown"),
            format!(
                "Partial table check: {}",
                row["status"]
                    .as_str()
                    .unwrap_or("unknown")
                    .replace('_', " ")
            ),
        );
        report["members"][label] = row;
    }
    job.say("Verifying source database files are unchanged");
    if before != inventory(&root)? {
        return Err(
            "Source changed during target inspection. Stop Hydrus and use an offline copy.".into(),
        );
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commands_are_strict_and_identifiers_escaped() {
        assert!(diagnostic_source_link("https://github.com/hydrusnetwork/hydrus/blob/v652/hydrus/client/db/ClientDBFilesMaintenance.py#L260"));
        assert!(!diagnostic_source_link(
            "https://github.com/hydrusnetwork/hydrus/blob/main/README.md"
        ));
        assert!(!diagnostic_source_link("https://example.com/"));
        assert_eq!(
            parse_command(" client.caches.db: PRAGMA integrity_check('maintenance''jobs'); "),
            Some((Some("client.caches.db".into()), "maintenance'jobs".into()))
        );
        assert_eq!(
            parse_command("Pragma integrity_check(\"x y\")"),
            Some((None, "x y".into()))
        );
        for invalid in [
            "PRAGMA integrity_check(50)",
            "PRAGMA integrity_check('x'); DELETE FROM x",
            "PRAGMA quick_check('x')",
            "ATTACH DATABASE 'x'",
            "PRAGMA integrity_check('x',2)",
            "PRAGMA integrity_check('x') -- hi",
            "PRAGMA integrity_check('')",
        ] {
            assert!(parse_command(invalid).is_none(), "{invalid}");
        }
    }
    #[test]
    fn known_traceback_is_version_aware() {
        let text="v652, 2026-12-16 03:46:27:\nDatabaseError: database disk image is malformed\n File \"hydrus\\client\\db\\ClientDBFilesMaintenance.py\", line 260, in ClearJobs";
        let hints = parse_hints(text).unwrap();
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].confidence, "exact_source");
        assert_eq!(hints[0].table, "file_maintenance_jobs");
        assert_eq!(
            parse_hints(&text.replace("v652", "v653")).unwrap()[0].confidence,
            "possible_source"
        );
        assert!(
            parse_hints(&text.replace("database disk image is malformed", "other error")).is_err()
        );
    }
}

#[cfg(test)]
mod fixture_tests {
    use super::*;
    fn fixture() -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        for db in DBS {
            let c = Connection::open(folder.path().join(db)).unwrap();
            c.execute_batch("CREATE TABLE shared(id INTEGER);").unwrap();
            if db == DBS[3] {
                c.execute_batch("CREATE TABLE file_maintenance_jobs(id INTEGER);
                    CREATE TABLE \"50\"(id INTEGER);
                    CREATE TABLE \"maintenance'jobs\"(id INTEGER);
                    CREATE TABLE bad(id INTEGER PRIMARY KEY,a INTEGER,b INTEGER);
                    INSERT INTO bad VALUES(1,11,111),(2,22,222);
                    CREATE INDEX idx_bad ON bad(a);
                    PRAGMA writable_schema=ON;
                    UPDATE sqlite_schema SET sql='CREATE INDEX idx_bad ON bad(b)' WHERE name='idx_bad';
                    PRAGMA writable_schema=OFF;").unwrap();
            }
        }
        folder
    }
    fn all_bytes(path: &Path) -> BTreeMap<String, Vec<u8>> {
        fs::read_dir(path)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    fs::read(e.path()).unwrap(),
                )
            })
            .collect()
    }
    fn resolve(folder: &Path, text: &str) -> Value {
        resolve_check_targets(
            ResolveRequest {
                source: folder.into(),
                offline_confirmed: true,
                text: Some(text.into()),
                log_path: None,
            },
            &Job::silent(),
        )
        .unwrap()
    }
    #[test]
    fn exact_traceback_resolves_cache_only_and_partial_check_ignores_unrelated_index_error() {
        let folder = fixture();
        let path = folder.path();
        let before = all_bytes(path);
        let trace="v652, 2026-12-16 03:46:27:\nDatabaseError: database disk image is malformed\n File \"hydrus\\client\\db\\ClientDBFilesMaintenance.py\", line 260, in ClearJobs";
        let resolved = resolve(path, trace);
        let candidate = &resolved["candidates"][0];
        assert_eq!(resolved["candidates"].as_array().unwrap().len(), 1);
        assert_eq!(candidate["database"], "client.caches.db");
        assert_eq!(candidate["autoQueue"], true);
        let shifted = resolve(path, &trace.replace("line 260", "line 261"));
        assert_eq!(shifted["candidates"][0]["autoQueue"], false);
        let target = Target {
            database: DBS[3].into(),
            table: "file_maintenance_jobs".into(),
        };
        let mut targets = vec![target.clone(), target];
        // Quoted numeric identifiers are safe when bound as text (not the
        // integer error-limit argument) and do not scan the corrupt sibling.
        for name in ["50", "maintenance'jobs"] {
            targets.push(Target {
                database: DBS[3].into(),
                table: name.into(),
            });
        }
        let report = inspect_targets(
            TargetRequest {
                source: path.into(),
                offline_confirmed: true,
                targets,
            },
            &Job::silent(),
        )
        .unwrap();
        let members = report["members"].as_object().unwrap();
        assert_eq!(members.len(), 3);
        assert!(members.values().all(|row| row["status"] == "partial_ok"));
        let full = inspect_selected(
            InspectRequest {
                source: path.into(),
                full: true,
                offline_confirmed: true,
                workers: 2,
                parallel_tables: false,
                cache_mib: 512,
            },
            vec![DBS[3].into()],
            &Job::silent(),
        )
        .unwrap();
        assert_eq!(full["members"][DBS[3]]["status"], "integrity_errors");
        for name in CORE {
            assert_eq!(full["members"][name]["status"], "not_selected");
        }
        assert_eq!(before, all_bytes(path));
    }
    #[test]
    fn resolution_refuses_ambiguous_missing_and_sidecar_targets() {
        let folder = fixture();
        let path = folder.path();
        let ambiguous = resolve(path, "PRAGMA integrity_check('shared')");
        assert_eq!(ambiguous["candidates"].as_array().unwrap().len(), 4);
        assert!(ambiguous["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["autoQueue"] == false));
        let explicit = resolve(path, "client.caches.db: PRAGMA integrity_check('shared')");
        assert_eq!(explicit["candidates"].as_array().unwrap().len(), 1);
        assert_eq!(explicit["candidates"][0]["autoQueue"], true);
        let missing = resolve(path, "PRAGMA integrity_check('unknown')");
        assert_eq!(missing["candidates"].as_array().unwrap().len(), 0);
        assert_eq!(missing["unresolved"].as_array().unwrap().len(), 1);
        fs::write(path.join("client.caches.db-wal"), b"fixture wal").unwrap();
        let before = all_bytes(path);
        let blocked = resolve(path, "PRAGMA integrity_check('file_maintenance_jobs')");
        assert!(blocked["candidates"].as_array().unwrap().is_empty());
        assert_eq!(blocked["unavailable"].as_array().unwrap().len(), 1);
        let report = inspect_targets(
            TargetRequest {
                source: path.into(),
                offline_confirmed: true,
                targets: vec![Target {
                    database: DBS[3].into(),
                    table: "file_maintenance_jobs".into(),
                }],
            },
            &Job::silent(),
        )
        .unwrap();
        assert_eq!(
            report["members"]["client.caches.db · file_maintenance_jobs"]["status"],
            "needs_staged_check"
        );
        assert_eq!(before, all_bytes(path));
    }
    #[test]
    fn cancellation_and_missing_cache_preserve_source() {
        let folder = fixture();
        let path = folder.path();
        let before = all_bytes(path);
        let flag = Arc::new(AtomicBool::new(false));
        let cancel = flag.clone();
        let job = Job::new(flag, move |p| {
            if p.message.starts_with("Partial check ·") {
                cancel.store(true, Ordering::SeqCst);
            }
        });
        let target = Target {
            database: DBS[3].into(),
            table: "file_maintenance_jobs".into(),
        };
        assert!(inspect_targets(
            TargetRequest {
                source: path.into(),
                offline_confirmed: true,
                targets: vec![target]
            },
            &job
        )
        .is_err());
        assert_eq!(before, all_bytes(path));
        fs::remove_file(path.join(DBS[3])).unwrap();
        let report = inspect_selected(
            InspectRequest {
                source: path.into(),
                full: false,
                offline_confirmed: true,
                workers: 1,
                parallel_tables: false,
                cache_mib: 512,
            },
            vec![DBS[3].into()],
            &Job::silent(),
        )
        .unwrap();
        assert_eq!(report["members"][DBS[3]]["status"], "missing");
        assert_eq!(report["missing_required"], json!([DBS[3]]));
    }
}
