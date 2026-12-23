"""Local, copy-first Hydrus recovery engine. No dependency on a desktop UI."""
from __future__ import annotations

import contextlib
import base64
import csv
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import stat
import subprocess
import sys
import time
import urllib.parse

DBS = ("client.db", "client.master.db", "client.mappings.db", "client.caches.db")
CORE = DBS[:3]
SIDECARS = ("-wal", "-shm", "-journal")
MAX_API = 8 * 1024 * 1024
IGNORE = lambda *_: None

def cancelled(stop):
    if stop():
        raise InterruptedError("Cancelled; partial output has not been validated.")

def inventory(root):
    result = {}
    for name in DBS:
        for fname in (name, *(name + suffix for suffix in SIDECARS)):
            path = root / fname
            try:
                s = path.lstat()
            except FileNotFoundError:
                continue
            if not stat.S_ISREG(s.st_mode) or path.is_symlink() or getattr(s, "st_file_attributes", 0) & 0x400:
                raise ValueError(f"Refusing non-regular database member: {fname}")
            result[fname] = (s.st_size, s.st_mtime_ns, s.st_ino, s.st_dev)
    return result

def source_dir(path):
    root = Path(path).expanduser().resolve(strict=True)
    if not root.is_dir():
        raise ValueError("Choose an extracted Hydrus database directory, not an archive.")
    return root

def uri(path, immutable=True):
    return path.resolve().as_uri() + "?mode=ro" + ("&immutable=1" if immutable else "")

@contextlib.contextmanager
def reader(path, stop, immutable=True):
    db = sqlite3.connect(uri(path, immutable), uri=True, timeout=2)
    try:
        db.execute("PRAGMA query_only=ON")
        db.execute("PRAGMA trusted_schema=OFF")
        db.set_progress_handler(lambda: 1 if stop() else 0, 10000)
        yield db
    finally:
        db.close()

def tables(db, schema="main"):
    # schema is one of three fixed aliases defined by this module.
    return {r[0] for r in db.execute(f"SELECT name FROM {schema}.sqlite_schema WHERE type='table'")}

def integrity(db, full):
    return [r[0] for r in db.execute("PRAGMA integrity_check(50)" if full else "PRAGMA quick_check(50)")]

def safe_table(name):
    return '"' + name.replace('"', '""') + '"'

def storage_roots(db, root):
    locations = []
    names = tables(db)
    if "current_client_files_locations" in names:
        locations = [r[0] for r in db.execute("SELECT DISTINCT location FROM current_client_files_locations")]
    elif "client_files_locations" in names:
        locations = [r[0] for r in db.execute("SELECT DISTINCT location FROM client_files_locations")]
    elif "client_files_subfolders" in names:
        cols = {r[1] for r in db.execute("PRAGMA table_info(client_files_subfolders)")}
        if "location" in cols:
            locations = [r[0] for r in db.execute("SELECT DISTINCT location FROM client_files_subfolders")]
    result = []
    for raw in locations:
        if not isinstance(raw, str) or not raw:
            continue
        # Do not follow configured network paths or probe arbitrary media.
        if raw.startswith(("//", "\\\\")) or (os.name != "nt" and re.match(r"^[A-Za-z]:", raw)):
            result.append({"location": raw, "status": "not checked (network or foreign OS)"})
            continue
        path = Path(raw)
        resolved = path if path.is_absolute() else root / path
        result.append({"location": raw, "status": "directory present" if resolved.is_dir() else "not found"})
    return result

def describe(db, name, root, stop, progress):
    report = {"tables": len(tables(db)), "counts": {}}
    names = tables(db)
    if name == DBS[0]:
        if "version" in names:
            versions = db.execute("SELECT version FROM version LIMIT 2").fetchall()
            report["hydrus_version"] = versions[0][0] if len(versions) == 1 and isinstance(versions[0][0], int) else None
        if "services" in names:
            report["services"] = [dict(id=i, type=t, name=n) for i,t,n in db.execute("SELECT service_id,service_type,name FROM services ORDER BY service_id")]
        report["storage_roots"] = storage_roots(db, root)
        report["saved_search_session_records"] = {}
        for table, types in (("json_dumps", (81,13,104,105,106,107)), ("json_dumps_named", (13,104,105,106,107)), ("json_dumps_hashed", (105,106,107))):
            if table in names:
                marks = ",".join("?" for _ in types)
                try:
                    report["saved_search_session_records"][table] = dict(db.execute(f"SELECT dump_type,count(*) FROM {table} WHERE dump_type IN ({marks}) GROUP BY dump_type", types))
                except sqlite3.Error:
                    cancelled(stop)
                    report["saved_search_session_records"][table] = None
        selected = sorted(t for t in names if re.fullmatch(r"current_files_\d+", t) or t in {"file_inbox", "files_info", "file_notes", "local_ratings", "urls"})
    elif name == DBS[1]:
        selected = [n for n in ("hashes", "tags", "namespaces", "subtags", "local_hashes", "urls", "notes") if n in names]
    else:
        # Enumerate raw mapping table names, but avoid a second massive PTR count.
        report["mapping_tables"] = sorted(t for t in names if re.fullmatch(r"(current|deleted)_mappings_\d+", t))
        selected = []
    for table in selected:
        cancelled(stop)
        progress(f"Counting {name}: {table}")
        try:
            report["counts"][table] = db.execute(f"SELECT count(*) FROM {safe_table(table)}").fetchone()[0]
        except sqlite3.Error:
            cancelled(stop)
            report["counts"][table] = None
    if "hashes" in names:
        try:
            report["invalid_sha256"] = db.execute("SELECT count(*) FROM hashes WHERE typeof(hash) != 'blob' OR length(hash) != 32").fetchone()[0]
        except sqlite3.Error:
            cancelled(stop)
            report["invalid_sha256"] = None
    return report

def inspect(root, *, full=False, offline_confirmed=False, progress=IGNORE, stop=lambda:False, staged=False):
    if not offline_confirmed:
        raise ValueError("Confirm Hydrus is shut down for this database set.")
    root = source_dir(root)
    before = inventory(root)
    result = {"format": 1, "mode": "offline-inspection", "check": "integrity_check" if full else "quick_check",
              "sqlite_version": sqlite3.sqlite_version, "members": {}, "source_bytes": sum(v[0] for v in before.values()),
              "missing_required": [n for n in CORE if n not in before],
              "warning": "SQLite checks cannot establish Hydrus usability or absence of data loss."}
    for name in DBS:
        cancelled(stop)
        sidecars = [name + s for s in SIDECARS if name + s in before]
        row = {"bytes": before.get(name, (0,))[0], "sidecars": sidecars}
        result["members"][name] = row
        if name == DBS[3]:
            row["status"] = "deferred_rebuildable" if name in before else "missing_rebuildable"
            continue
        if name not in before:
            row["status"] = "missing"
            continue
        if sidecars and not staged:
            row["status"] = "needs_staged_check"
            continue
        progress(f"Checking {name}")
        try:
            with reader(root / name, stop, immutable=not staged) as db:
                try:
                    checks = integrity(db, full)
                    row.update(status="ok" if checks == ["ok"] else "integrity_errors", integrity=checks)
                except sqlite3.Error as e:
                    cancelled(stop)
                    row.update(status="unreadable", integrity=[str(e)])
                try:
                    row.update(describe(db, name, root, stop, progress))
                except sqlite3.Error as e:
                    cancelled(stop)
                    row["metadata_error"] = str(e)
        except sqlite3.Error as e:
            cancelled(stop)
            row.update(status="unreadable", integrity=[str(e)])
    # Counts by named local tag service, not the potentially huge PTR tables.
    main_row, map_row = result["members"][DBS[0]], result["members"][DBS[2]]
    if "services" in main_row and map_row.get("status") in ("ok","integrity_errors","unreadable"):
        try:
            with reader(root / DBS[2], stop, immutable=not staged) as db:
                names=tables(db)
                for service in main_row["services"]:
                    if service["type"]!=5 or not isinstance(service["id"],int): continue
                    for state in ("current","deleted"):
                        table=f"{state}_mappings_{service['id']}"
                        if table in names:
                            progress(f"Counting local mappings: {table}")
                            try:
                                map_row.setdefault("counts",{})[table]=db.execute(f"SELECT count(*) FROM {safe_table(table)}").fetchone()[0]
                            except sqlite3.Error:
                                cancelled(stop)
                                map_row.setdefault("counts",{})[table]=None
        except sqlite3.Error:
            cancelled(stop)
            map_row["local_counts_error"]="Could not inspect local mapping tables"
    if not staged and before != inventory(root):
        raise ValueError("Source changed while inspecting. Stop Hydrus and use an offline copy.")
    return result

def validate_references(root, *, progress=IGNORE, stop=lambda:False):
    """Inspect only known upstream table shapes; absent/unsupported stays unknown."""
    result = {"status": "unknown", "checks": {}, "scope": "Known core and local-tag references only; repository mappings not validated. Never proof of library usability."}
    try:
        with reader(root / DBS[0], stop) as db:
            db.execute("ATTACH DATABASE ? AS master", (uri(root / DBS[1]),))
            db.execute("ATTACH DATABASE ? AS mappings", (uri(root / DBS[2]),))
            names = tables(db)
            master = tables(db, "master")
            mappings = tables(db, "mappings")
            if not {"version","services"} <= names or not {"hashes","tags","namespaces","subtags"} <= master:
                raise ValueError("Core schema not recognized")
            version = db.execute("SELECT version FROM version LIMIT 2").fetchall()
            if len(version) != 1 or not isinstance(version[0][0], int) or version[0][0] <= 0:
                raise ValueError("Missing or invalid Hydrus version")
            checks = result["checks"]
            checks["invalid_sha256"] = db.execute("SELECT count(*) FROM master.hashes WHERE typeof(hash)!='blob' OR length(hash)!=32").fetchone()[0]
            checks["tags_without_definition"] = db.execute("SELECT count(*) FROM master.tags t LEFT JOIN master.namespaces n USING(namespace_id) LEFT JOIN master.subtags s USING(subtag_id) WHERE n.namespace_id IS NULL OR s.subtag_id IS NULL").fetchone()[0]
            services = {r[0]:r[1] for r in db.execute("SELECT service_id,service_type FROM services")}
            for service_id, service_type in services.items():
                if service_type == 5:
                    for state in ("current","deleted"):
                        if f"{state}_mappings_{service_id}" not in mappings:
                            checks[f"{state}_mappings_{service_id}:missing_table"]=1
            for table in sorted(names):
                if re.fullmatch(r"current_files_\d+",table):
                    progress(f"Validating file membership: {table}")
                    checks[table+":missing_hash"] = db.execute(f"SELECT count(*) FROM {safe_table(table)} f LEFT JOIN master.hashes h USING(hash_id) WHERE h.hash_id IS NULL").fetchone()[0]
            for table in sorted(mappings):
                if not re.fullmatch(r"(current|deleted|pending|petitioned)_mappings_\d+", table):
                    continue
                progress(f"Validating references: {table}")
                cancelled(stop)
                service_id = int(table.rsplit("_",1)[1])
                if service_id not in services:
                    checks[table + ":unknown_service"] = 1
                    continue
                if services[service_id] != 5:
                    continue
                checks[table + ":missing_hash_or_tag"] = db.execute(f"SELECT count(*) FROM mappings.{safe_table(table)} m LEFT JOIN master.hashes h USING(hash_id) LEFT JOIN master.tags t USING(tag_id) WHERE h.hash_id IS NULL OR t.tag_id IS NULL").fetchone()[0]
            result["status"] = "issues" if any(checks.values()) else "known_checks_passed"
    except (sqlite3.Error, ValueError) as e:
        cancelled(stop)
        result["error"] = str(e)
    return result

def write_report(path, report):
    tmp = path.with_suffix(".tmp")
    with tmp.open("w", encoding="utf-8") as f:
        json.dump(report, f, indent=2, ensure_ascii=False)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)

def copy_member(src, dst, progress, stop):
    total = src.stat().st_size
    done = 0
    last = 0
    with src.open("rb") as r, dst.open("xb") as w:
        while chunk := r.read(4 * 1024 * 1024):
            cancelled(stop)
            w.write(chunk)
            done += len(chunk)
            if time.monotonic() - last > 0.5 or done == total:
                progress(f"Copying {src.name}: {done:,}/{total:,} bytes")
                last = time.monotonic()
        w.flush()
        os.fsync(w.fileno())

def sqlite_tool():
    name = "sqlite3.exe" if os.name == "nt" else "sqlite3"
    base = Path(getattr(sys, "_MEIPASS", Path(__file__).parent))
    for path in (base / "tools" / name, base / name, Path(sys.executable).parent / name):
        if path.is_file():
            return path.resolve()
    raise FileNotFoundError("Bundled SQLite recovery tool missing. Run the build workflow or place the official SQLite tool beside processor.py.")

def salvage(src, dst, log, stop, tool):
    # Stream recovered SQL without ever writing a huge plaintext SQL dump.
    # Safe mode rejects external SQL/CLI operations, no startup scripts.
    flags = [str(tool), "-safe", "-batch", "-init", os.devnull]
    with log.open("xb") as errors:
        producer = subprocess.Popen(flags + [str(src), ".recover --ignore-freelist"], stdout=subprocess.PIPE, stderr=errors)
        try:
            consumer = subprocess.Popen(flags + ["-bail", str(dst)], stdin=producer.stdout, stdout=errors, stderr=errors)
            producer.stdout.close()
            try:
                while producer.poll() is None or consumer.poll() is None:
                    cancelled(stop)
                    time.sleep(.2)
            finally:
                if consumer.poll() is None:
                    consumer.kill()
                consumer.wait()
        finally:
            if producer.poll() is None:
                producer.kill()
            producer.wait()
        if producer.returncode or consumer.returncode:
            raise RuntimeError(f"SQLite salvage exited {producer.returncode}/{consumer.returncode}; preserve partial output and local log.")

def export_priority(addresses, export, *, progress=IGNORE, stop=lambda:False):
    """Stream only known irreplaceable data; outputs are evidence, not import scripts."""
    statuses = {}
    def run(name, fn):
        progress(f"Exporting {name}")
        item = {"rows": 0, "status": "incomplete"}
        statuses[name] = item
        try:
            fn(item)
            item["status"] = "readable_rows_exported"
        except (sqlite3.Error, OSError, ValueError) as exc:
            cancelled(stop)
            item["error"] = str(exc)
    def hashes(item):
        with reader(addresses[DBS[1]], stop, immutable=False) as db, (export / "sha256.csv").open("x", newline="", encoding="utf-8") as f:
            writer = csv.writer(f)
            writer.writerow(["sha256"])
            for (value,) in db.execute("SELECT hash FROM hashes WHERE typeof(hash)='blob' AND length(hash)=32"):
                cancelled(stop)
                writer.writerow([value.hex()])
                item["rows"] += 1
    def mappings(item):
        with reader(addresses[DBS[2]], stop, immutable=False) as db, (export / "local-tags.csv").open("x", newline="", encoding="utf-8") as f:
            db.execute("ATTACH DATABASE ? AS master", (uri(addresses[DBS[1]], False),))
            db.execute("ATTACH DATABASE ? AS client", (uri(addresses[DBS[0]], False),))
            writer = csv.writer(f)
            writer.writerow(["service_id", "service_name", "sha256", "tag", "state"])
            # Hydrus local tag service type 5. No repository internals or caches.
            for sid, name in db.execute("SELECT service_id,name FROM client.services WHERE service_type=5"):
                if not isinstance(sid,int) or sid < 0: continue
                for state in ("current", "deleted"):
                    table = f"{state}_mappings_{sid}"
                    if table not in tables(db): continue
                    sql = f"""SELECT h.hash,n.namespace,s.subtag
                        FROM {safe_table(table)} m
                        LEFT JOIN master.hashes h USING(hash_id)
                        LEFT JOIN master.tags t USING(tag_id)
                        LEFT JOIN master.namespaces n USING(namespace_id)
                        LEFT JOIN master.subtags s USING(subtag_id)"""
                    for value, ns, sub in db.execute(sql):
                        cancelled(stop)
                        if not isinstance(value,bytes) or len(value)!=32 or not isinstance(ns,str) or not isinstance(sub,str):
                            item["unresolved"] = item.get("unresolved",0)+1
                            continue
                        writer.writerow([sid,name,value.hex(),f"{ns}:{sub}" if ns else sub,state])
                        item["rows"]+=1
    def sessions(item):
        with reader(addresses[DBS[0]], stop, immutable=False) as db, (export / "saved-searches-and-sessions.jsonl").open("x",encoding="utf-8") as f:
            for table, cols, types in (
             ("json_dumps", "dump_type,version", (81,13,104,105,106,107)),
             ("json_dumps_named","dump_type,version,dump_name,timestamp_ms",(13,104,105,106,107)),
             ("json_dumps_hashed","dump_type,version,hex(hash)",(105,106,107))):
                if table not in tables(db): continue
                marks=",".join("?" for _ in types)
                # Preserve the raw byte representation and version; never unserialise
                # or try importing ID-bearing Hydrus session objects into another DB.
                # Avoid a damaged length field causing unreasonable allocations.
                for row in db.execute(f"SELECT {cols},length(dump),CASE WHEN length(dump)<=67108864 THEN dump END FROM {table} WHERE dump_type IN ({marks})",types):
                    cancelled(stop)
                    *identity,length,payload=row
                    if not isinstance(payload,(bytes,str)):
                        item["skipped"] = item.get("skipped",0)+1
                        continue
                    raw = payload.encode("utf-8") if isinstance(payload,str) else payload
                    f.write(json.dumps({"table":table,"identity":identity,"encoding":"base64","payload":base64.b64encode(raw).decode("ascii")},ensure_ascii=False)+"\n")
                    item["rows"]+=1
    run("sha256",hashes)
    run("local_tags",mappings)
    run("saved_queries_and_sessions", sessions)
    return statuses

def recover(source, output, *, offline_confirmed=False, export_metadata=True, progress=IGNORE, stop=lambda:False, tool=None):
    if not offline_confirmed:
        raise ValueError("Confirm Hydrus is completely stopped.")
    root = source_dir(source)
    output = Path(output).expanduser().resolve()
    if output == root or root in output.parents or output.exists() or not output.parent.is_dir():
        raise ValueError("Choose a NEW directory outside the source, with an existing parent.")
    before = inventory(root)
    if not any(n in before for n in CORE):
        raise ValueError("No recognized Hydrus core database files found.")
    # Estimate, not a guarantee: salvage may grow beyond original byte size.
    total = sum(v[0] for v in before.values())
    staged_names = [n for n in before if any(n == c or n.startswith(c + "-") for c in CORE)]
    core_bytes = sum(before[n][0] for n in staged_names)
    free = shutil.disk_usage(output.parent).free
    if free < 3*core_bytes:
        raise ValueError(f"Need at least {3*core_bytes:,} free bytes (conservative core estimate; exports may need more); available {free:,}.")
    output.mkdir()
    stage, candidate = output / "staged", output / "candidate"
    stage.mkdir()
    candidate.mkdir()
    report = {"format":1, "mode":"recovery", "status":"copying", "files":{}, "source_bytes":total,
              "candidate_ready_for_hydrus": False, "staged_core_bytes":core_bytes,
              "source_cache_bytes":total-core_bytes,
              "warning":"Do not replace your live database. Candidate needs separate Hydrus validation; media and rebuildable caches not copied."}
    path = output / "report.json"
    write_report(path, report)
    try:
        for name in staged_names:
            copy_member(root / name, stage / name, progress, stop)
        if before != inventory(root):
            raise ValueError("Source changed during copy. Staged set is not a coherent snapshot.")
        report["status"] = "staged"
        write_report(path, report)
        diagnostic = inspect(stage, full=True, offline_confirmed=True, staged=True, progress=progress, stop=stop)
        report["staged_inspection"] = diagnostic
        for name in CORE:
            cancelled(stop)
            row = {"source_status":diagnostic["members"][name]["status"]}
            report["files"][name] = row
            src, dst = stage / name, candidate / name
            if not src.exists():
                row["status"] = "missing"
            else:
                try:
                    if row["source_status"] == "ok":
                        progress(f"Backing up intact {name}")
                        with reader(src, stop, immutable=False) as db, contextlib.closing(sqlite3.connect(dst)) as dest:
                            db.backup(dest, pages=4096, progress=lambda *_: cancelled(stop))
                        row["method"] = "backup"
                    else:
                        progress(f"Salvaging damaged {name}; may take a long time")
                        row["method"] = "sqlite_recover"
                        salvage(src, dst, output / (name + ".recovery.log"), stop, tool or sqlite_tool())
                    with reader(dst, stop) as db:
                        row["integrity"] = integrity(db, True)
                        try:
                            row["metadata"] = describe(db, name, root, stop, progress)
                        except sqlite3.Error as e:
                            cancelled(stop)
                            row["metadata_error"] = str(e)
                    row["status"] = "sqlite_ok" if row["integrity"] == ["ok"] else "integrity_errors"
                except (OSError, sqlite3.Error, RuntimeError) as e:
                    cancelled(stop)
                    row.update(status="failed", error=str(e))
            write_report(path, report)
        report["files"][DBS[3]] = {"status":"deferred_rebuildable", "original_preserved":DBS[3] in before, "staged_copy_present":False}
        if all(report["files"][n]["status"] == "sqlite_ok" for n in CORE):
            report["reference_validation"] = validate_references(candidate, progress=progress, stop=stop)
            if report["reference_validation"]["status"] == "known_checks_passed":
                report["status"] = "candidate_needs_hydrus_validation"
            else:
                report["status"] = "candidate_has_unresolved_references"
        else:
            report["status"] = "partial_salvage"
        # Even if some members failed, preserve readable data from the staged
        # or candidate copy. Prefer validated candidate members individually.
        addresses = {n: (candidate / n if report["files"][n]["status"] == "sqlite_ok" else stage / n) for n in CORE}
        for n, expected in ((DBS[0], "services"),(DBS[1], "hashes")):
            if addresses[n] == candidate / n:
                try:
                    with reader(addresses[n],stop) as db:
                        if expected not in tables(db): addresses[n] = stage / n
                except sqlite3.Error:
                    cancelled(stop)
                    addresses[n] = stage / n
        report["export_sources"] = {n: a.parent.name for n,a in addresses.items()}
        # Cross-file mappings must come from this same offline source set.
        if export_metadata:
            export = output / "salvage-export"
            export.mkdir()
            report["data_exports"] = export_priority(addresses, export, progress=progress, stop=stop)
        else:
            report["data_exports"] = {"status":"not requested"}
        return report
    except BaseException as e:
        report.update(status="interrupted_or_failed", error=str(e))
        raise
    finally:
        write_report(path, report)

def api_inventory(port, key, *, progress=IGNORE, stop=lambda:False):
    """Explicit local-only GETs. No redirects, no raw bodies or credentials in reports."""
    if not re.fullmatch(r"[0-9a-fA-F]{64}", key):
        raise ValueError("Enter a 64-character Hydrus Client API access key.")
    if not 1 <= int(port) <= 65535:
        raise ValueError("Invalid local API port.")
    def get(path):
        cancelled(stop)
        progress("Client API: " + path.split("?")[0])
        conn = http.client.HTTPConnection("127.0.0.1", int(port), timeout=20)
        try:
            conn.request("GET", path, headers={"Hydrus-Client-API-Access-Key":key})
            res = conn.getresponse()
            if res.status != 200:
                return {"unavailable":f"HTTP {res.status}"}
            raw = res.read(MAX_API + 1)
            if len(raw) > MAX_API:
                return {"unavailable":"Response too large for preview"}
            data = json.loads(raw)
            return data if isinstance(data, dict) else {"unavailable":"Unexpected response"}
        except (OSError, ValueError, http.client.HTTPException):
            return {"unavailable":"Connection or JSON failure"}
        finally:
            conn.close()
    version = get("/api_version")
    if "unavailable" in version:
        return {"mode":"client_api","status":"unavailable","version":version}
    verified = get("/verify_access_key")
    if "unavailable" in verified:
        return {"mode":"client_api","status":"access_unavailable","version":version,"permissions":verified}
    services = get("/get_services")
    service_rows = services.get("services", {})
    summary = [{"name":v.get("name"),"type":v.get("type"),"type_pretty":v.get("type_pretty")} for v in service_rows.values() if isinstance(v,dict)] if isinstance(service_rows,dict) else []
    stats = get("/manage_database/mr_bones")
    counters = stats.get("boned_stats",{})
    pages = get("/manage_pages/get_pages")
    def page_tree(page, depth=0):
        if not isinstance(page,dict) or depth > 32:
            return {}
        return {"name":page.get("name"), "type":page.get("page_type"),
                "children":[page_tree(child,depth+1) for child in page.get("pages",[]) if isinstance(child,dict)]}
    current_pages = page_tree(pages.get("pages"))
    # Limit proof-of-read to ten known hashes and their metadata; no export or secret keys.
    query = urllib.parse.urlencode({"tags":json.dumps(["system:everything","system:limit = 10"]), "return_file_ids":"false","return_hashes":"true"})
    search = get("/get_files/search_files?" + query)
    hashes = [h for h in search.get("hashes",[]) if isinstance(h,str) and re.fullmatch(r"[0-9a-fA-F]{64}",h)][:10]
    sample = get("/get_files/file_metadata?" + urllib.parse.urlencode({"hashes":json.dumps(hashes)})) if hashes else {}
    return {"format":1,"mode":"client_api","status":"connected",
            "version":{k:version.get(k) for k in ("version","hydrus_version")},
            "permissions":{"basic_permissions": verified.get("basic_permissions")},
            "services":summary, "services_error":services.get("unavailable"),
            "stats":{k:v for k,v in counters.items() if isinstance(v,(int,float))} if isinstance(counters,dict) else {},
            "stats_error":stats.get("unavailable"), "current_pages":current_pages, "pages_error":pages.get("unavailable"), "sample_hashes":len(hashes), "sample_metadata_rows":len(sample.get("metadata",[])),
            "sample_error":search.get("unavailable") or sample.get("unavailable"),
            "warning":"Read-only live preview; no full export and no offline recovery while Hydrus is running."}
