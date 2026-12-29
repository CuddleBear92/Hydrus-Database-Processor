import csv
import hashlib
import http.server
import contextlib
import json
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
import os
class Native:
    DBS=("client.db","client.master.db","client.mappings.db","client.caches.db")
    @staticmethod
    def call(*args, key=None):
        cmd=[os.environ["HYDRUS_RECOVERY_EXE"],*map(str,args)]
        completed=subprocess.run(cmd,input=key,encoding="utf-8",capture_output=True)
        data=json.loads(completed.stdout)
        if completed.returncode: raise ValueError(data)
        return data
    @classmethod
    def inspect(cls,source,offline_confirmed=False,**kw):
        return cls.call("inspect",source,"--workers",kw.get("workers",1),*(["--offline-confirmed"] if offline_confirmed else []))
    @classmethod
    def recover(cls,source,output,offline_confirmed=False,**kw):
        return cls.call("recover",source,output,*(["--offline-confirmed"] if offline_confirmed else []))
    @staticmethod
    def sqlite_tool(): return os.environ["HYDRUS_SQLITE_TOOL"]
    @classmethod
    def validate_references(cls,source):
        with tempfile.TemporaryDirectory() as folder:
            return cls.recover(source,Path(folder)/"out",offline_confirmed=True)["reference_validation"]
    @classmethod
    def api_inventory(cls,port,key):
        return cls.call("api","--port",port,"--key-stdin",key=key+"\n")
p=Native

def create_db(path, sql):
    with contextlib.closing(sqlite3.connect(path)) as db, db: db.executescript(sql)

def fixture(root):
    root.mkdir()
    create_db(root/p.DBS[0], """CREATE TABLE version(version integer); INSERT INTO version VALUES(660);
    CREATE TABLE services(service_id integer primary key,service_type integer,name text);
    INSERT INTO services VALUES(10,5,'My tags'),(11,0,'Repository');
    CREATE TABLE current_client_files_locations(location_id integer primary key, location text);
    INSERT INTO current_client_files_locations VALUES(1,'client_files');
    CREATE TABLE json_dumps(dump_type integer primary key,version integer,dump blob);
    INSERT INTO json_dumps VALUES(81,1,X'616263'),(999,1,X'736563726574');
    CREATE TABLE json_dumps_named(dump_type integer,dump_name text,version integer,timestamp_ms integer,dump blob);
    INSERT INTO json_dumps_named VALUES(104,'Session',1,123,X'646566');
    CREATE TABLE json_dumps_hashed(hash blob,dump_type integer,version integer,dump blob);
    INSERT INTO json_dumps_hashed VALUES(zeroblob(32),105,2,X'676869');
    """)
    create_db(root/p.DBS[1], """CREATE TABLE hashes(hash_id integer primary key,hash blob unique);
    INSERT INTO hashes VALUES(1,zeroblob(32));
    CREATE TABLE namespaces(namespace_id integer primary key,namespace text);
    INSERT INTO namespaces VALUES(1,'creator');
    CREATE TABLE subtags(subtag_id integer primary key,subtag text);
    INSERT INTO subtags VALUES(1,'example');
    CREATE TABLE tags(tag_id integer primary key,namespace_id integer,subtag_id integer);
    INSERT INTO tags VALUES(1,1,1);""")
    create_db(root/p.DBS[2], """CREATE TABLE current_mappings_10(tag_id integer,hash_id integer,primary key(tag_id,hash_id)) without rowid;
    INSERT INTO current_mappings_10 VALUES(1,1);
    CREATE TABLE deleted_mappings_10(tag_id integer,hash_id integer,primary key(tag_id,hash_id)) without rowid;
    CREATE TABLE current_mappings_11(tag_id integer,hash_id integer,primary key(tag_id,hash_id)) without rowid;
    INSERT INTO current_mappings_11 VALUES(1,1);""")
    create_db(root/p.DBS[3], "CREATE TABLE cache_data(value integer);")
    (root/"client_files").mkdir()

def digests(root):
    return {x.name:hashlib.sha256(x.read_bytes()).hexdigest() for x in root.iterdir() if x.is_file()}

class RecoveryTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory()
        self.root=Path(self.temp.name)
        self.source=self.root/"database with spaces"
        fixture(self.source)

    def tearDown(self): self.temp.cleanup()

    def test_inspect_and_cli_do_not_change_source(self):
        before=digests(self.source)
        result=p.inspect(self.source,offline_confirmed=True)
        self.assertEqual(result["members"][p.DBS[0]]["hydrus_version"],660)
        self.assertEqual(result["members"][p.DBS[1]]["counts"]["hashes"],1)
        self.assertEqual(result["members"][p.DBS[3]]["status"],"deferred_rebuildable")
        self.assertEqual(result["members"][p.DBS[0]]["saved_search_session_records"]["json_dumps"]["81"],1)
        def stable(report):
            for row in report["members"].values():
                row.pop("integrity_elapsed_ms", None)
                row.pop("metadata_elapsed_ms", None)
            return report
        for workers in (2,3):
            self.assertEqual(stable(result),stable(p.inspect(self.source,offline_confirmed=True,workers=workers)))
        self.assertEqual(before,digests(self.source))
        with self.assertRaises(ValueError): p.inspect(self.source)
        with self.assertRaises(ValueError): p.recover(self.source,self.source/"child",offline_confirmed=True)

    def test_targeted_cli_and_cache_only_leave_source_unchanged(self):
        cache=self.source/p.DBS[3]
        create_db(cache,"CREATE TABLE file_maintenance_jobs(id integer); CREATE INDEX maintenance_id ON file_maintenance_jobs(id);")
        before=digests(self.source)
        trace='v652, 2026-12-16 03:46:27:\nDatabaseError: database disk image is malformed\n  File "hydrus\\client\\db\\ClientDBFilesMaintenance.py", line 260, in ClearJobs'
        resolved=p.call("resolve-check",self.source,"--offline-confirmed",key=trace)
        candidate=resolved["candidates"][0]
        self.assertEqual(candidate["database"],p.DBS[3])
        self.assertTrue(candidate["autoQueue"])
        targets=[{"database":candidate["database"],"table":candidate["table"]}]*2
        report=p.call("inspect-targets",self.source,"--offline-confirmed",key=json.dumps(targets))
        self.assertEqual(len(report["members"]),1)
        self.assertEqual(report["members"]["client.caches.db · file_maintenance_jobs"]["status"],"partial_ok")
        cache_report=p.call("inspect",self.source,"--offline-confirmed","--full","--database",p.DBS[3])
        self.assertEqual(cache_report["members"][p.DBS[3]]["status"],"ok")
        self.assertTrue(all(cache_report["members"][n]["status"]=="not_selected" for n in p.DBS[:3]))
        with self.assertRaises(ValueError):
            p.call("resolve-check",self.source,"--offline-confirmed",key="PRAGMA integrity_check('file_maintenance_jobs'); DELETE FROM file_maintenance_jobs")
        self.assertEqual(before,digests(self.source))

    def test_cache_repair_cli_repairs_corrupt_index_not_source(self):
        cache=self.source/p.DBS[3]
        create_db(cache, """CREATE TABLE file_maintenance_jobs(hash_id INTEGER PRIMARY KEY,job_type INTEGER);
        INSERT INTO file_maintenance_jobs VALUES(1,9),(2,8),(3,7);
        CREATE INDEX file_maintenance_jobs_job_type_index ON file_maintenance_jobs(hash_id);
        PRAGMA writable_schema=ON;
        UPDATE sqlite_schema SET sql='CREATE INDEX file_maintenance_jobs_job_type_index ON file_maintenance_jobs(job_type)'
          WHERE name='file_maintenance_jobs_job_type_index';
        PRAGMA writable_schema=OFF;""")
        before=digests(self.source)
        with contextlib.closing(sqlite3.connect(cache.resolve().as_uri()+"?mode=ro",uri=True)) as db:
            self.assertNotEqual(db.execute("PRAGMA integrity_check").fetchall(),[("ok",)])
        output=self.root/"isolated cache"
        result=p.call("repair-cache",self.source,output,"--offline-confirmed")
        self.assertEqual(result["status"],"candidate_needs_hydrus_validation")
        self.assertTrue(result["copy_verified"])
        self.assertTrue(result["reindex_completed"])
        self.assertEqual(result["source_copy_sha256"],before[p.DBS[3]])
        self.assertEqual(result["files"][p.DBS[3]]["integrity"],["ok"])
        self.assertFalse(result["candidate_ready_for_hydrus"])
        self.assertEqual(digests(self.source),before)
        self.assertEqual({f.name for f in output.iterdir()},{p.DBS[3],"report.json"})
        with contextlib.closing(sqlite3.connect(output/p.DBS[3])) as db:
            self.assertEqual(db.execute("PRAGMA integrity_check").fetchall(),[("ok",)])
            self.assertEqual(db.execute("SELECT hash_id,job_type FROM file_maintenance_jobs ORDER BY hash_id").fetchall(),[(1,9),(2,8),(3,7)])

    def test_recover_intact_and_exports_no_ptr_or_credentials(self):
        before=digests(self.source); output=self.root/"recovered"
        result=p.recover(self.source,output,offline_confirmed=True)
        self.assertEqual(before,digests(self.source))
        self.assertEqual(result["status"],"candidate_needs_hydrus_validation")
        self.assertFalse(result["candidate_ready_for_hydrus"])
        self.assertEqual(result["reference_validation"]["status"],"known_checks_passed")
        self.assertTrue((self.source/p.DBS[3]).exists())
        self.assertFalse((output/"staged"/p.DBS[3]).exists())
        self.assertFalse((output/"candidate"/p.DBS[3]).exists())
        self.assertEqual(result["data_exports"]["sha256"]["rows"],1)
        self.assertEqual(result["data_exports"]["local_tags"]["rows"],1)
        self.assertEqual(result["data_exports"]["saved_queries_and_sessions"]["rows"],3)
        with (output/"salvage-export"/"local-tags.csv").open() as stream:
            rows=list(csv.DictReader(stream))
        self.assertEqual(rows[0]["tag"],"creator:example")
        self.assertEqual(rows[0]["service_name"],"My tags")
        session_text=(output/"salvage-export"/"saved-searches-and-sessions.jsonl").read_text()
        self.assertNotIn("999",session_text)
        self.assertNotIn("c2VjcmV0",session_text)
        with self.assertRaises(ValueError): p.recover(self.source,output,offline_confirmed=True)

    def test_missing_member_still_exports_readable_data(self):
        (self.source/p.DBS[2]).unlink()
        before=digests(self.source)
        r=p.recover(self.source,self.root/"out",offline_confirmed=True)
        self.assertEqual(r["status"],"partial_salvage")
        self.assertEqual(r["data_exports"]["sha256"]["rows"],1)
        self.assertEqual(r["data_exports"]["local_tags"]["status"],"incomplete")
        self.assertEqual(before,digests(self.source))

    def test_wal_source_preserved_and_staged_backup_sees_commit(self):
        db=sqlite3.connect(self.source/p.DBS[1])
        try:
            db.execute("pragma journal_mode=wal")
            db.execute("pragma wal_autocheckpoint=0")
            db.execute("insert into hashes values(2,?)",(b"b"*32,));db.commit()
            # Freeze an independent offline snapshot including WAL + shm.
            frozen=self.root/"wal snapshot";shutil.copytree(self.source,frozen)
        finally: db.close()
        before=digests(frozen)
        d=p.inspect(frozen,offline_confirmed=True,workers=3)
        self.assertEqual(d["members"][p.DBS[1]]["status"],"needs_staged_check")
        r=p.recover(frozen,self.root/"wal out",offline_confirmed=True)
        self.assertEqual(r["data_exports"]["sha256"]["rows"],2)
        self.assertEqual(before,digests(frozen))

    def test_real_sqlite_salvage_corrupted_index(self):
        tool=p.sqlite_tool()
        dbpath=self.source/p.DBS[1]
        with contextlib.closing(sqlite3.connect(dbpath)) as db, db:
            db.execute("CREATE INDEX hash_extra ON hashes(hash)")
            page=db.execute("SELECT rootpage FROM sqlite_schema WHERE name='hash_extra'").fetchone()[0]
            page_size=db.execute("PRAGMA page_size").fetchone()[0]
        with dbpath.open("r+b") as f:
            f.seek((page-1)*page_size);f.write(b"\0"*page_size)
        before=digests(self.source)
        r=p.recover(self.source,self.root/"salvaged",offline_confirmed=True,tool=tool)
        self.assertEqual(r["files"][p.DBS[1]]["method"],"sqlite_recover")
        self.assertEqual(r["files"][p.DBS[1]]["status"],"sqlite_ok",r["files"][p.DBS[1]])
        self.assertEqual(r["data_exports"]["sha256"]["rows"],1)
        self.assertEqual(before,digests(self.source))
        self.assertFalse(r["candidate_ready_for_hydrus"])

    def test_reference_check_detects_orphan(self):
        with contextlib.closing(sqlite3.connect(self.source/p.DBS[2])) as db, db: db.execute("INSERT INTO current_mappings_10 VALUES(1,99)")
        result=p.validate_references(self.source)
        self.assertEqual(result["status"],"issues")
        self.assertEqual(result["checks"]["current_mappings_10:missing_hash_or_tag"],1)


class ApiTests(unittest.TestCase):
    def test_api_inventory_gets_only_and_does_not_export_key(self):
        paths=[]
        token="a"*64
        class Server(http.server.BaseHTTPRequestHandler):
            def log_message(self,*_): pass
            def do_GET(self):
                paths.append(self.path)
                if self.headers.get("Hydrus-Client-API-Access-Key")!=token:
                    self.send_error(403);return
                route=self.path.split("?")[0]
                data={"/api_version":{"version":99,"hydrus_version":660},
                      "/verify_access_key":{"basic_permissions":[3],"human_description":"read"},
                      "/get_services":{"services":{"b"*64:{"name":"tags","type":5}}},
                      "/manage_database/mr_bones":{"boned_stats":{"num_inbox":2}},
                      "/manage_pages/get_pages":{"pages":{"name":"root","page_key":"d"*64,"pages":[{"name":"My tab","page_type":6}]}},
                      "/get_files/search_files":{"hashes":["c"*64]},
                      "/get_files/file_metadata":{"metadata":[{"hash":"c"*64}]}}[route]
                self.send_response(200);self.end_headers();self.wfile.write(json.dumps(data).encode())
        with http.server.HTTPServer(("127.0.0.1",0),Server) as server:
            thread=threading.Thread(target=server.serve_forever);thread.start()
            try: result=p.api_inventory(server.server_port,token)
            finally: server.shutdown();thread.join()
        self.assertEqual(result["status"],"connected")
        self.assertEqual(result["sample_metadata_rows"],1)
        self.assertEqual(len(paths),7)
        self.assertEqual(result["current_pages"]["children"][0]["name"],"My tab")
        self.assertNotIn("d"*64,json.dumps(result))
        self.assertNotIn(token,json.dumps(result))
        self.assertNotIn("b"*64,json.dumps(result))
        self.assertNotIn("c"*64,json.dumps(result))
