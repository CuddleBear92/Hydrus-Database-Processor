# Hydrus Database Processor

Experimental standalone utility for diagnosing and recovering a Hydrus Network library, including libraries which cannot start. It is developed alongside [Argonaut #79](https://github.com/The-Nautilus-Society/Argonaut/issues/79), with a shared Rust recovery crate and a standalone Tauri/React desktop UI using Argonaut’s dark design language. Follow the development roadmap in [issue #1](https://github.com/CuddleBear92/Hydrus-Database-Processor/issues/1).

**This is a preview, not a disaster-recovery guarantee.** Do not use a failing drive as a recovery destination, modify your only database copy, or replace your existing library with a generated candidate. A successful SQLite check does not guarantee that data was not lost.

## Downloads

The [releases page](https://github.com/CuddleBear92/Hydrus-Database-Processor/releases) provides prerelease portable-only Windows ZIP and Linux AppImage packages from [GitHub Actions](https://github.com/CuddleBear92/Hydrus-Database-Processor/actions). Extract the entire Windows ZIP to a writable folder and run the executable; keep the entire extracted folder, including its version directory and launcher, together. Windows requires the system WebView2 runtime, normally already present. Run the Linux AppImage from a writable folder. Neither package requires installing the application. Previously selected source and recovery directories are kept in portable local preferences; reselect or clear missing paths. Every session requires a fresh shutdown confirmation; remembered paths never start a check. The WebView profile/cache is kept in `HydrusDatabaseProcessor-data` next to the executable or AppImage, not in the application’s default per-user data directory. Close the app, then delete its portable folder (or AppImage and adjacent data folder) to remove it. Explicitly saved reports and recovery output remain wherever you chose to write them. Earlier preview installers remain historical downloads; new previews ship no installer. Linux requires Ubuntu 24.04 or a compatible recent x64 distribution (glibc 2.39 or newer). Offline recovery runs locally and does not require a running Hydrus instance. The first Python/Tk preview is retained at [preview-2](https://github.com/CuddleBear92/Hydrus-Database-Processor/releases/tag/preview-2) for comparisons. No Python runtime is needed in the new native desktop packages.

## Portable updates

Starting with the updater preview, the sidebar version button opens the changelog and an update check. The app shows a scrollable newest-first list of published previews with dates and installed-version highlighting. It caches the last successfully downloaded changelog for offline reading. The app checks the official GitHub repository on startup and offers a newer preview; installation only starts when requested, never while inspection/recovery is active. The download is checked against the SHA-256 digest provided by GitHub over HTTPS (this is not an independent publisher signature). An incomplete or mismatched package cannot be activated. No elevated privileges or installer are used.

On Windows, run the root portable launcher: it starts the selected version and restarts into the newly staged version when the app exits. The previous version remains available if startup fails. Linux AppImage updates keep a previous image beside the new one. Delete the full portable folder after use when you no longer need the utility. Earlier previews without the launcher/updater need one manual ZIP/AppImage download.

## Operation logs

The desktop writes local diagnostic logs under `HydrusDatabaseProcessor-data/logs/`. Use **Open log folder** in the sidebar. The current log and two rotated files are limited to 5 MiB each (15 MiB total). Task phases, terminal statuses, errors, cancellations and periodic activity are written and synced as they occur; copy and backup progress are sampled at five-second intervals. A crash can leave the last task without an END record. Full reports and raw metadata are not logged; API keys are never included. Logs can include error text and technical table/file names, so review them before sharing. The recovery report is still separate. Saved desktop JSON reports suggest a Windows-safe name containing the operation, Processor Preview number, known Hydrus version, and UTC completion timestamp (including milliseconds). Reports include the operation start/completion time in Unix milliseconds, elapsed time, named phase events and results. Existing files are never overwritten by the Save report action.

## Choose the appropriate route

1. **If Hydrus runs:** use the Live Client API tab. Enable Hydrus's local Client API and create an access key with the needed permissions. The preview queries `GET /api_version`, `GET /verify_access_key`, `GET /get_services`, `GET /manage_database/mr_bones`, `GET /manage_pages/get_pages`, `GET /get_files/search_files` and `GET /get_files/file_metadata` (at most ten sampled files). Only GET requests to localhost; the key is never logged or saved. Permission errors are shown as unavailable, not as zero. Saved session history and favorite search definitions are not exposed by these API endpoints.
2. **If Hydrus does not run:** fully close Hydrus, keep your original archive/backup untouched and select its extracted database directory. Inspect reads the SQLite databases without creating journals. Sidecars are listed; files with sidecars need a staged check to include uncheckpointed data. Choose the database files to check (three core files by default; optionally cache only or all four). Cache checks never change the recovery exclusion. Choose Quick check (`PRAGMA quick_check(50)`) or Full integrity check (`PRAGMA integrity_check(50)`) and one to three concurrent database checks. Quick check omits some expensive index consistency checks. Two is a reasonable SSD starting point; one avoids competing reads on an HDD. Independent files use separate read-only connections, but a single large integrity check remains bound by SQLite and storage. Experimental parallel table mode (full-check selection) performs a whole-file `PRAGMA quick_check(50)` followed by individual table/index integrity checks (`SELECT integrity_check FROM pragma_integrity_check(?1)` with a bound table name) on 2, 4 or 8 read-only workers, one database file at a time, with a configurable approximate SQLite page-cache budget. OS file cache is additional. This is reported separately from native full integrity; it is not a recovery guarantee. The live log reports measured activity, completed table counts and elapsed time. For sidecar-free read-only inspections, the native VFS shim counts unique complete database pages actually read, de-duplicating repeat reads across workers. The resulting byte-coverage bar is not a percentage of integrity-check work: index comparisons may continue after all used pages have been read, and free pages need not be read. Overall progress counts completed database tasks; no ETA is guessed. Recovery and metadata reads continue using SQLite’s standard VFS.
3. **Recover:** choose a **new** output folder outside the source, preferably a healthy different drive. The program snapshots the three core database members and their SQLite journal/WAL/SHM sidecars into `staged/` before opening them for recovery. The original four files are not modified. It estimates free space before copying; the staged set and separate candidate occupy approximately twice the core size plus SQLite scratch, logs and optional exports. The conservative 3× estimate can be overridden using **Force anyway** (CLI: `--force-low-space`), which never disables source protection or real I/O checks; a full destination may leave incomplete output. Actual recovery/export size can be higher or lower. It stops if the source changes during the copy.
4. **Repair cache copy:** with Hydrus fully stopped, use the same source selector and a new destination outside the source. Only `client.caches.db` is copied; all recognized database sidecars must be absent. The engine requires an estimated three times the cache size plus 64 MiB free for copy, rollback journal and SQLite sort scratch (no override). It hashes the copied bytes, verifies both copy and source SHA-256 and source identity, then runs `REINDEX` in a transaction on the copy only. A native full integrity check follows. This repairs some index corruption, not damaged table data or every malformed database. Optional advanced repair handles only recognized internal-content FTS3/4 inverted-index errors (with a standard schema, content row-count validation and FTS integrity-check), and exclusively unused-page residuals with VACUUM INTO a separate compact copy. The initial estimate grows to four times the cache size plus 64 MiB; the engine rechecks actual storage before additional stages. Compact success retains the verified intermediate separately; neither original nor intermediate is automatically replaced. Unsupported corruption is not salvaged; failed checks leave a clearly invalid `.partial` file and a separate report. A clean SQLite candidate still needs separate Hydrus validation. Never automatically replace the original.
5. **Review:** `candidate/` contains readable core files copied using the SQLite backup API and damaged-member salvage attempts using `sqlite3 .recover --ignore-freelist`. `report.json` records which operations passed, failed, or remain unknown. The candidate is always marked as requiring Hydrus validation. Errors and partial candidate files stay separate.

### What matters most?

| Source | Priority | First preview |
| --- | --- | --- |
| `client.db` | Library membership, service identity, settings, notes, inbox/archive state and saved searches/sessions | Preserve and salvage intact contents; identify known tables/version and count selected data. |
| `client.master.db` | SHA-256 and tag definitions (without these, numeric IDs are ambiguous) | Preserve and salvage, export valid SHA-256 values. |
| `client.mappings.db` | Local tag associations and deletions | Salvage the core file and validate local tag references. Export current **and deleted** local mappings resolved to SHA-256 and tag strings; never automatically import or resurrect them. |
| `client.caches.db` | Usually derived; useful only as a last surviving source of mappings | Check when explicitly selected, otherwise report its presence and leave it untouched. Recovery skips copying and regeneration. |

No PTR mapping export, cache rebuild, thumbnail rebuild, media relocation, live database writes, schema upgrade or backup merging. Recovering a core file may necessarily retain repository or other data already in that file; we do not separately process or resync it.

### Targeted integrity checks

Paste a Hydrus malformed-database traceback or a supported read-only command such as `PRAGMA integrity_check('file_maintenance_jobs')`. A small local version-aware registry attributes known source locations; for v652 `ClearJobs` the registry points to `client.caches.db`. After confirming Hydrus is closed, the tool resolves the real table in the readable SQLite schemas and queues uniquely verified targets for review. An uncertain or ambiguous match requires manual selection. Starting the queue requires a separate click. The check binds a table name rather than executing pasted SQL; arbitrary SQL and sidecar-backed sources are not accepted. A successful partial check does not certify the entire database. The selected source remains read-only and local logs are never uploaded.

### Salvage exports (optional)

- `sha256.csv`: readable valid hash values from the source set.
- `local-tags.csv`: local tag service, SHA-256, tag string and current/deleted state. Unresolved mappings are counted rather than guessed. IDs are source-local.
- `saved-searches-and-sessions.jsonl`: raw serialized favorite search manager and session/container/page data (type/version, source-local identity, Base64 payload). This preserves bytes, does **not** recreate sessions in a different database. Some records hold local file/service identifiers; a future importer must remap them. Opaque serialized data may contain private library details, so keep it private.
- Failed or interrupted exports retain partial data and report that they are incomplete. All recovered data is suspect until validated. Exported text may contain arbitrary tags; treat as data, not spreadsheet formulas.

Read the report, verify references, and attempt Hydrus boot only on a **disposable copy** with appropriate media paths and compatible Hydrus version. Do not let Hydrus upgrade your only recovery copy. If the main definitions or mappings cannot be recovered, later work will investigate extracting from surviving caches and backup mapping comparisons.

## Architecture and local development

The versioned `crates/recovery` package (`hydrus-recovery`) implements inspection, recovery, read-only Client API inventory, streaming exports and typed requests/progress/cancellation independently of the UI. `src-tauri` exposes these operations as local IPC; `src` is the dark React/TypeScript frontend. Argonaut can depend on the same pinned Rust crate (integration follows validation on a separate branch) without duplicating recovery or shipping Python.

Build/test prerequisites: stable Rust, Node.js 22+, platform Tauri dependencies and Python 3.12 for the fixture tests and pinned official SQLite tool download. Runtime has no Python requirement.

```sh
python fetch_sqlite.py
# Copy sqlite3 (Windows: sqlite3.exe) into src-tauri/resources/
cargo test --locked -p hydrus-recovery
npm ci
npm run tauri -- dev
```

The optional standalone `hydrus-recovery` CLI returns JSON on stdout and progress on stderr. Build with `cargo build --release -p hydrus-recovery`. Set `HYDRUS_SQLITE_TOOL` to the extracted official SQLite recovery executable for the recover command.

```sh
hydrus-recovery inspect "/path/to/db" --offline-confirmed --full --workers 2
hydrus-recovery inspect "/path/to/db" --offline-confirmed --full --parallel-tables --workers 4 --cache-mib 512
hydrus-recovery recover "/path/to/db" "/path/to/new-output" --offline-confirmed
hydrus-recovery api --key-stdin --port 45869
```

Pass `--no-export` to recover if you only want the candidate; provide the API key only on stdin. The desktop UI exposes a cancellation button, with progress and human-readable per-file reports; raw JSON remains available for troubleshooting. No automatic import into Argonaut yet: the integration will use the shared crate after standalone validation.

## Research baseline

- [Hydrus recovery guidance](https://hydrusnetwork.github.io/hydrus/help_my_db_is_broke.html) and [database merging](https://hydrusnetwork.github.io/hydrus/database_merging.html).
- [SQLite integrity checks](https://www.sqlite.org/pragma.html#pragma_integrity_check) and [SQLite recovery documentation](https://www.sqlite.org/recovery.html): salvage uses the upstream recovery shell, excludes freelist pages by default, and writes output only to the separate candidate directory.
- [Hydrus API documentation](https://hydrusnetwork.github.io/hydrus/developer_api.html).
- [Upstream schema revision](https://github.com/hydrusnetwork/hydrus/tree/a37beccd588b808823b09de0c621ae6ddad3829d): ClientDB, ClientDBMaster, ClientDBMappingsStorage, ClientDBServices, ClientDBFilesPhysicalStorage and ClientDBSerialisable; serialisable type identifiers are in HydrusSerialisable. Type/shape checks are intentionally limited; unknown schemas and versions need further validation. No raw options, cookie or API credential export.

The native crate and CLI parity tests use synthetic databases, including an intentionally corrupted SQLite index, missing companion, WAL snapshot, source modification, orphan references, and a local mock API. They prove specific behavior, not universal recovery of real Hydrus versions or disks.
