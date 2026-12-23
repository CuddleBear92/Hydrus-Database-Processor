//! Read-only SQLite VFS shim for measured unique full-page read coverage.
//! All real I/O and error handling are delegated to the native VFS. This
//! shim is only selected for immutable, sidecar-free inspection connections.
use crate::Result;
use rusqlite::ffi::*;
use std::{
    ffi::{c_char, c_int, c_void, CString},
    fs::File,
    io::Read,
    path::Path,
    ptr,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

pub(crate) struct Coverage {
    page_size: u64,
    total: u64,
    bits: Vec<AtomicU64>,
    unique: AtomicU64,
}

impl Coverage {
    fn new(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let total = file.metadata()?.len();
        let mut header = [0u8; 100];
        file.read_exact(&mut header)?;
        let raw = u16::from_be_bytes([header[16], header[17]]);
        let page_size = if raw == 1 { 65536 } else { u64::from(raw) };
        if &header[..16] != b"SQLite format 3\0"
            || !page_size.is_power_of_two()
            || !(512..=65536).contains(&page_size)
        {
            return Err("Unrecognized SQLite page size; read coverage unavailable.".into());
        }
        let words = usize::try_from((total / page_size).div_ceil(64))?;
        if words > 8 * 1024 * 1024 {
            return Err("Read coverage bitmap would exceed 64 MiB.".into());
        }
        let mut bits = Vec::new();
        bits.try_reserve_exact(words)?;
        bits.resize_with(words, || AtomicU64::new(0));
        Ok(Self {
            page_size,
            total,
            bits,
            unique: AtomicU64::new(0),
        })
    }

    // Count only complete pages actually returned successfully by native xRead.
    // A small header read does not mark a whole page. Repeated reads are free.
    fn record(&self, offset: i64, amount: c_int) {
        if offset < 0 || amount <= 0 {
            return;
        }
        let start = offset as u64;
        let end = start.saturating_add(amount as u64).min(self.total);
        for page in start.div_ceil(self.page_size)..end / self.page_size {
            if let Some(word) = self.bits.get((page / 64) as usize) {
                let mask = 1u64 << (page % 64);
                if word.fetch_or(mask, Ordering::Relaxed) & mask == 0 {
                    self.unique.fetch_add(self.page_size, Ordering::Relaxed);
                }
            }
        }
    }
    pub(crate) fn snapshot(&self) -> (u64, u64) {
        (self.unique.load(Ordering::Relaxed), self.total)
    }
}

struct Context {
    native: *mut sqlite3_vfs,
    coverage: Arc<Coverage>,
}

#[repr(C)]
struct TrackedFile {
    file: sqlite3_file,
    native: *mut sqlite3_file,
    coverage: *const Coverage,
}

unsafe fn context(vfs: *mut sqlite3_vfs) -> *const Context {
    (*vfs).pAppData.cast()
}
unsafe fn inner(file: *mut sqlite3_file) -> *mut sqlite3_file {
    (*file.cast::<TrackedFile>()).native
}

unsafe extern "C" fn open(
    vfs: *mut sqlite3_vfs,
    name: sqlite3_filename,
    file: *mut sqlite3_file,
    flags: c_int,
    out: *mut c_int,
) -> c_int {
    // Never create or open journals, WALs, or writable files in this VFS.
    (*file).pMethods = ptr::null();
    if flags & SQLITE_OPEN_MAIN_DB == 0
        || flags & SQLITE_OPEN_READONLY == 0
        || flags & (SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE) != 0
    {
        return SQLITE_CANTOPEN;
    }
    let ctx = &*context(vfs);
    let native = ctx.native;
    let size = (*native).szOsFile;
    if size <= 0 {
        return SQLITE_CANTOPEN;
    }
    let inner = sqlite3_malloc64(size as u64).cast::<sqlite3_file>();
    if inner.is_null() {
        return SQLITE_NOMEM;
    }
    ptr::write_bytes(inner.cast::<u8>(), 0, size as usize);
    let rc = (*native).xOpen.unwrap()(native, name, inner, flags, out);
    if rc != SQLITE_OK || (*inner).pMethods.is_null() {
        if !(*inner).pMethods.is_null() {
            ((*(*inner).pMethods).xClose.unwrap())(inner);
        }
        sqlite3_free(inner.cast());
        return if rc == SQLITE_OK { SQLITE_CANTOPEN } else { rc };
    }
    file.cast::<TrackedFile>().write(TrackedFile {
        file: sqlite3_file { pMethods: &METHODS },
        native: inner,
        coverage: Arc::as_ptr(&ctx.coverage),
    });
    SQLITE_OK
}

unsafe extern "C" fn close(file: *mut sqlite3_file) -> c_int {
    let native = inner(file);
    let rc = ((*(*native).pMethods).xClose.unwrap())(native);
    sqlite3_free(native.cast());
    (*file).pMethods = ptr::null();
    rc
}

unsafe extern "C" fn read(
    file: *mut sqlite3_file,
    out: *mut c_void,
    amount: c_int,
    offset: sqlite3_int64,
) -> c_int {
    let native = inner(file);
    let rc = ((*(*native).pMethods).xRead.unwrap())(native, out, amount, offset);
    if rc == SQLITE_OK {
        (&*(*file.cast::<TrackedFile>()).coverage).record(offset, amount);
    }
    rc
}
unsafe extern "C" fn denied_write(
    _: *mut sqlite3_file,
    _: *const c_void,
    _: c_int,
    _: sqlite3_int64,
) -> c_int {
    SQLITE_READONLY
}
unsafe extern "C" fn denied_truncate(_: *mut sqlite3_file, _: sqlite3_int64) -> c_int {
    SQLITE_READONLY
}
unsafe extern "C" fn denied_sync(_: *mut sqlite3_file, _: c_int) -> c_int {
    SQLITE_READONLY
}
unsafe extern "C" fn denied_delete(_: *mut sqlite3_vfs, _: *const c_char, _: c_int) -> c_int {
    SQLITE_READONLY
}

macro_rules! io_forward {
    ($name:ident, $method:ident $(, $arg:ident : $ty:ty)*) => {
        unsafe extern "C" fn $name(file: *mut sqlite3_file, $($arg: $ty),*) -> c_int {
            let native = inner(file);
            ((*(*native).pMethods).$method.unwrap())(native, $($arg),*)
        }
    };
}
io_forward!(file_size, xFileSize, out: *mut sqlite3_int64);
io_forward!(lock, xLock, level: c_int);
io_forward!(unlock, xUnlock, level: c_int);
io_forward!(check_reserved, xCheckReservedLock, out: *mut c_int);
io_forward!(file_control, xFileControl, op: c_int, args: *mut c_void);
io_forward!(sector_size, xSectorSize);
io_forward!(device, xDeviceCharacteristics);

// Version 1 deliberately disables mmap and WAL shared-memory access so every
// full-page read goes through xRead. Only immutable source inspection uses it.
static METHODS: sqlite3_io_methods = sqlite3_io_methods {
    iVersion: 1,
    xClose: Some(close),
    xRead: Some(read),
    xWrite: Some(denied_write),
    xTruncate: Some(denied_truncate),
    xSync: Some(denied_sync),
    xFileSize: Some(file_size),
    xLock: Some(lock),
    xUnlock: Some(unlock),
    xCheckReservedLock: Some(check_reserved),
    xFileControl: Some(file_control),
    xSectorSize: Some(sector_size),
    xDeviceCharacteristics: Some(device),
    xShmMap: None,
    xShmLock: None,
    xShmBarrier: None,
    xShmUnmap: None,
    xFetch: None,
    xUnfetch: None,
};

macro_rules! vfs_forward {
    ($name:ident, $method:ident $(, $arg:ident : $ty:ty)*) => {
        unsafe extern "C" fn $name(vfs: *mut sqlite3_vfs, $($arg: $ty),*) -> c_int {
            let native = (*context(vfs)).native;
            ((*native).$method.unwrap())(native, $($arg),*)
        }
    };
}
vfs_forward!(access, xAccess, name: *const c_char, flags: c_int, out: *mut c_int);
vfs_forward!(full_path, xFullPathname, name: *const c_char, len: c_int, out: *mut c_char);
vfs_forward!(randomness, xRandomness, len: c_int, out: *mut c_char);
vfs_forward!(sleep, xSleep, micros: c_int);
unsafe extern "C" fn current_time(vfs: *mut sqlite3_vfs, out: *mut f64) -> c_int {
    let native = (*context(vfs)).native;
    if let Some(f) = (*native).xCurrentTime {
        return f(native, out);
    }
    if (*native).iVersion >= 2 {
        if let Some(f) = (*native).xCurrentTimeInt64 {
            let mut millis = 0;
            let rc = f(native, &mut millis);
            if rc == SQLITE_OK {
                *out = millis as f64 / 86_400_000.0;
            }
            return rc;
        }
    }
    SQLITE_ERROR
}
unsafe extern "C" fn last_error(vfs: *mut sqlite3_vfs, len: c_int, out: *mut c_char) -> c_int {
    let native = (*context(vfs)).native;
    (*native).xGetLastError.map_or(0, |f| f(native, len, out))
}

static NEXT: AtomicU64 = AtomicU64::new(0);

// Own registration, stable boxed context, and unique name. This object must
// outlive every connection opened with its name, including scoped workers.
pub(crate) struct TrackingVfs {
    vfs: Box<sqlite3_vfs>,
    _context: Box<Context>,
    name: CString,
}
impl TrackingVfs {
    pub(crate) fn new(path: &Path) -> Result<Self> {
        let coverage = Arc::new(Coverage::new(path)?);
        let name = CString::new(format!(
            "hydrus-inspect-{}",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))?;
        unsafe {
            let native = sqlite3_vfs_find(ptr::null());
            if native.is_null() {
                return Err("SQLite native VFS unavailable.".into());
            }
            if (*native).xOpen.is_none()
                || (*native).xAccess.is_none()
                || (*native).xFullPathname.is_none()
                || (*native).xRandomness.is_none()
                || (*native).xSleep.is_none()
            {
                return Err("SQLite native VFS does not expose required read methods.".into());
            }
            let mut context = Box::new(Context { native, coverage });
            let vfs = Box::new(sqlite3_vfs {
                iVersion: 1,
                szOsFile: std::mem::size_of::<TrackedFile>() as c_int,
                mxPathname: (*native).mxPathname,
                pNext: ptr::null_mut(),
                zName: name.as_ptr(),
                pAppData: (&mut *context as *mut Context).cast(),
                xOpen: Some(open),
                xDelete: Some(denied_delete),
                xAccess: Some(access),
                xFullPathname: Some(full_path),
                xDlOpen: None,
                xDlError: None,
                xDlSym: None,
                xDlClose: None,
                xRandomness: Some(randomness),
                xSleep: Some(sleep),
                xCurrentTime: Some(current_time),
                xGetLastError: Some(last_error),
                xCurrentTimeInt64: None,
                xSetSystemCall: None,
                xGetSystemCall: None,
                xNextSystemCall: None,
            });
            let mut tracker = Self {
                vfs,
                _context: context,
                name,
            };
            let rc = sqlite3_vfs_register(&mut *tracker.vfs, 0);
            if rc != SQLITE_OK {
                return Err(format!("Read coverage VFS registration failed ({rc}).").into());
            }
            Ok(tracker)
        }
    }
    pub(crate) fn name(&self) -> &str {
        self.name.to_str().expect("ASCII generated VFS name")
    }
    pub(crate) fn coverage(&self) -> Arc<Coverage> {
        self._context.coverage.clone()
    }
}
impl Drop for TrackingVfs {
    fn drop(&mut self) {
        unsafe {
            sqlite3_vfs_unregister(&mut *self.vfs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{Connection, OpenFlags};
    #[test]
    fn native_reads_measure_unique_pages_once_and_preserve_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tracked.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(randomblob(100000));")
            .unwrap();
        drop(db);
        let before = std::fs::read(&path).unwrap();
        let tracked = TrackingVfs::new(&path).unwrap();
        let c = tracked.coverage();
        let uri = crate::uri(&path, true).unwrap();
        let flags = OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_READ_ONLY;
        // Reopen the same source with the same tracker: dedup across connections.
        for _ in 0..2 {
            let db = Connection::open_with_flags_and_vfs(&uri, flags, tracked.name()).unwrap();
            let result: String = db
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .unwrap();
            assert_eq!(result, "ok");
            assert!(db.execute("DELETE FROM t", []).is_err());
            assert_eq!(c.snapshot(), (before.len() as u64, before.len() as u64));
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    #[test]
    fn tracking_wrapper_preserves_native_corruption_diagnostics() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE t(id INTEGER PRIMARY KEY,a INTEGER,b INTEGER);
            INSERT INTO t VALUES(1,11,111),(2,22,222); CREATE INDEX idx ON t(a);
            PRAGMA writable_schema=ON; UPDATE sqlite_schema SET sql='CREATE INDEX idx ON t(b)' WHERE name='idx'; PRAGMA writable_schema=OFF;").unwrap();
        drop(db);
        let before = std::fs::read(&path).unwrap();
        let tracked = TrackingVfs::new(&path).unwrap();
        let flags = OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_READ_ONLY;
        let uri = crate::uri(&path, true).unwrap();
        let native = Connection::open_with_flags(&uri, flags).unwrap();
        let counted = Connection::open_with_flags_and_vfs(&uri, flags, tracked.name()).unwrap();
        let checks = |db: &Connection| crate::integrity(db, true).unwrap();
        assert_eq!(checks(&native), checks(&counted));
        assert!(!crate::ok(&checks(&counted)));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    #[test]
    fn partial_and_duplicate_reads_do_not_inflate_coverage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(1)")
            .unwrap();
        drop(db);
        let c = Coverage::new(&path).unwrap();
        c.record(0, 100);
        assert_eq!(c.snapshot().0, 0);
        c.record(0, c.page_size as c_int);
        c.record(0, c.page_size as c_int);
        assert_eq!(c.snapshot().0, c.page_size);
    }
}
