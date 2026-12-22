//! fd.c and relpath.c over a data directory of the test's own: the process
//! works in it, as a backend works in PGDATA.

use std::ffi::{c_char, c_int, CStr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use pgrx::pg_sys::{self, Oid};

use super::rel::{DATABASE, TABLE};

/// A data directory under the system's temporary directory, the process's
/// working directory until it is dropped and removed.
pub struct DataDir {
    path: PathBuf,
    previous: PathBuf,
}

impl DataDir {
    pub fn new() -> DataDir {
        let path = std::env::temp_dir().join(format!("ppbl-loader-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join(format!("base/{DATABASE}"))).unwrap();
        std::fs::create_dir_all(path.join("pg_bulkload")).unwrap();
        let previous = std::env::current_dir().unwrap();
        std::env::set_current_dir(&path).unwrap();
        super::xact::start_backend();
        DataDir { path, previous }
    }

    /// The pages of the table's main fork (`table_file`).
    pub fn heap_pages(&self) -> Vec<Vec<u8>> {
        let path = table_file();
        let bytes = std::fs::read(self.path.join(&path))
            .unwrap_or_else(|e| panic!("the table's file {path}: {e}"));
        bytes
            .chunks(pg_sys::BLCKSZ as usize)
            .map(<[u8]>::to_vec)
            .collect()
    }
}

/// The path of the table's main fork in the data directory (a temporary
/// table's: the test's backend's, the first PGPROC's).
pub fn table_file() -> String {
    let (relfilenumber, temp) = TABLE
        .lock()
        .unwrap()
        .as_ref()
        .map(|t| (t.relfilenumber, t.temp()))
        .expect("a table");
    let backend = if temp { "t0_" } else { "" };
    format!("base/{DATABASE}/{backend}{relfilenumber}")
}

impl Drop for DataDir {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.previous);
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The (relfilenumber, proc number) of each path GetRelationPath gave this
/// process.
static PATHS: Mutex<Vec<(u32, c_int)>> = Mutex::new(Vec::new());

/// The paths GetRelationPath gave since the last call.
pub fn relation_paths() -> Vec<(u32, c_int)> {
    std::mem::take(&mut PATHS.lock().unwrap())
}

/// relpath.c: `base/<database>/<relfilenumber>[_<fork>]`.
#[no_mangle]
pub extern "C-unwind" fn GetRelationPath(
    db_oid: Oid,
    _spc_oid: Oid,
    rel_number: pg_sys::RelFileNumber,
    proc_number: c_int,
    fork_number: pg_sys::ForkNumber::Type,
) -> pg_sys::RelPathStr {
    PATHS
        .lock()
        .unwrap()
        .push((rel_number.to_u32(), proc_number));
    let fork = match fork_number {
        pg_sys::ForkNumber::MAIN_FORKNUM => "",
        pg_sys::ForkNumber::FSM_FORKNUM => "_fsm",
        pg_sys::ForkNumber::VISIBILITYMAP_FORKNUM => "_vm",
        _ => "_init",
    };
    let backend = if proc_number == pg_sys::INVALID_PROC_NUMBER {
        String::new()
    } else {
        format!("t{proc_number}_")
    };
    let path = format!(
        "base/{}/{backend}{}{fork}",
        db_oid.to_u32(),
        rel_number.to_u32()
    );
    // SAFETY: all-zero is an empty path.
    let mut out: pg_sys::RelPathStr = unsafe { std::mem::zeroed() };
    for (d, b) in out.str_.iter_mut().zip(path.bytes()) {
        *d = b as c_char;
    }
    out
}

#[no_mangle]
pub unsafe extern "C-unwind" fn BasicOpenFilePerm(
    file_name: *const c_char,
    file_flags: c_int,
    file_mode: libc::mode_t,
) -> c_int {
    // SAFETY: a NUL-terminated path.
    unsafe {
        libc::open(
            file_name,
            file_flags | libc::O_CLOEXEC,
            file_mode as libc::c_uint,
        )
    }
}

/// fd.c's transient descriptor, backed by a real file for parser tests.
#[no_mangle]
pub unsafe extern "C-unwind" fn OpenTransientFile(name: *const c_char, flags: c_int) -> c_int {
    // SAFETY: PostgreSQL supplies a NUL-terminated path.
    unsafe { libc::open(name, flags | libc::O_CLOEXEC, 0o600) }
}

#[no_mangle]
pub extern "C-unwind" fn CloseTransientFile(fd: c_int) -> c_int {
    // SAFETY: a descriptor returned by OpenTransientFile.
    unsafe { libc::close(fd) }
}

#[no_mangle]
pub extern "C-unwind" fn pg_fsync(fd: c_int) -> c_int {
    // SAFETY: plain call.
    unsafe { libc::fsync(fd) }
}

/// fd.c's count of the process's descriptors opened outside it.
static EXTERNAL_FDS: AtomicUsize = AtomicUsize::new(0);

/// The most `AcquireExternalFD` counts: no test opens a third of fd.c's
/// max_safe_fds (990) unless it sets fewer.
static EXTERNAL_FD_LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

/// The descriptors the process counts in fd.c's budget (`ExternalFd`).
pub fn external_fds() -> usize {
    EXTERNAL_FDS.load(Ordering::Relaxed)
}

/// The most descriptors `AcquireExternalFD` counts from now on.
pub fn set_external_fd_limit(limit: usize) {
    EXTERNAL_FD_LIMIT.store(limit, Ordering::Relaxed);
}

#[no_mangle]
pub extern "C-unwind" fn AcquireExternalFD() -> bool {
    if external_fds() >= EXTERNAL_FD_LIMIT.load(Ordering::Relaxed) {
        return false;
    }
    EXTERNAL_FDS.fetch_add(1, Ordering::Relaxed);
    true
}

#[no_mangle]
pub extern "C-unwind" fn ReserveExternalFD() {
    EXTERNAL_FDS.fetch_add(1, Ordering::Relaxed);
}

#[no_mangle]
pub extern "C-unwind" fn ReleaseExternalFD() {
    EXTERNAL_FDS.fetch_sub(1, Ordering::Relaxed);
}

/// The names of the files whose write-back `sync_file_range` started.
static WRITTEN_BACK: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The files whose write-back started since the last call, by name.
pub fn written_back() -> Vec<String> {
    std::mem::take(&mut WRITTEN_BACK.lock().unwrap())
}

/// The C library's, which the loader calls itself (pg/fd.rs, `flush_range`):
/// the file's name kept, then the system call.
#[no_mangle]
pub extern "C" fn sync_file_range(
    fd: c_int,
    offset: libc::off64_t,
    nbytes: libc::off64_t,
    flags: libc::c_uint,
) -> c_int {
    let path = std::fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    WRITTEN_BACK.lock().unwrap().push(name);
    // SAFETY: the arguments as they came.
    unsafe { libc::syscall(libc::SYS_sync_file_range, fd, offset, nbytes, flags) as c_int }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn AllocateFile(
    name: *const c_char,
    mode: *const c_char,
) -> *mut libc::FILE {
    // SAFETY: a NUL-terminated path and mode.
    unsafe { libc::fopen(name, mode) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn FreeFile(file: *mut libc::FILE) -> c_int {
    // SAFETY: a stream of AllocateFile.
    unsafe { libc::fclose(file) }
}

#[no_mangle]
pub extern "C-unwind" fn PrepareTempTablespaces() {}

/// No temp_tablespaces: the database's default tablespace.
#[no_mangle]
pub extern "C-unwind" fn GetNextTempTableSpace() -> Oid {
    Oid::INVALID
}

/// The default tablespace's temporary directory.
#[no_mangle]
pub unsafe extern "C-unwind" fn TempTablespacePath(path: *mut c_char, _tablespace: Oid) {
    // SAFETY: a MAXPGPATH buffer.
    unsafe { std::ptr::copy_nonoverlapping(c"base/pgsql_tmp".as_ptr(), path, 15) }
}

/// The path `p` as a String.
pub fn path_of(p: *const c_char) -> String {
    // SAFETY: a NUL-terminated string.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}
