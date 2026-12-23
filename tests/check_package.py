"""Smoke test the actual packaged entry point, including bundled recovery shell."""
import contextlib
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from test_processor import fixture

with tempfile.TemporaryDirectory() as tmp:
    source = Path(tmp)/"test database"
    fixture(source)
    with contextlib.closing(sqlite3.connect(source/"client.master.db")) as db, db:
        db.execute("CREATE INDEX test_corrupt ON hashes(hash)")
        page = db.execute("SELECT rootpage FROM sqlite_schema WHERE name='test_corrupt'").fetchone()[0]
        size = db.execute("PRAGMA page_size").fetchone()[0]
    with (source/"client.master.db").open("r+b") as f:
        f.seek((page-1)*size)
        f.write(b"\0"*size)
    before=(source/"client.master.db").read_bytes()
    binary=Path(sys.argv[1]).resolve()
    output=Path(tmp)/"candidate"
    result=json.loads(subprocess.check_output([str(binary),"recover",str(source),str(output),"--offline-confirmed"]))
    assert result["files"]["client.master.db"]["method"]=="sqlite_recover", result
    assert result["files"]["client.master.db"]["status"]=="sqlite_ok", result
    assert result["data_exports"]["local_tags"]["rows"]==1, result
    assert (source/"client.master.db").read_bytes()==before
    assert not result["candidate_ready_for_hydrus"]
    print("Packaged recovery shell, JSON CLI, and source preservation passed.")
