"""Fetch pinned official SQLite tools only for build/test, never at runtime."""
import hashlib
import io
import os
from pathlib import Path
import urllib.request
import zipfile

version = "3510100"
target, executable, sha = (
    ("win", "sqlite3.exe", "508858aa62c7a5b750bae4457bf85b422f9eaecf9f37107c2f97cd4fa4d36fcc")
    if os.name == "nt" else
    ("linux", "sqlite3", "ac120eff91ab8f533496c508872006e7bb6b00bdf8d3ad75995c45208064c66a")
)
url = f"https://sqlite.org/2025/sqlite-tools-{target}-x64-{version}.zip"
with urllib.request.urlopen(url, timeout=60) as response:
    data = response.read(16 * 1024 * 1024)
if hashlib.sha256(data).hexdigest() != sha:
    raise RuntimeError("SQLite tool archive checksum mismatch")
with zipfile.ZipFile(io.BytesIO(data)) as archive:
    path=Path(executable)
    path.write_bytes(archive.read(executable))
    path.chmod(0o755)
print(f"Verified official SQLite {version} archive, extracted {executable}")
