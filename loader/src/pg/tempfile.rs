//! fd.c's settings and statistics for temporary files, for the files the
//! loader keeps outside fd.c (its run directories), and the exit hook that
//! removes what a FATAL leaves.

use std::ffi::CStr;
use std::path::{Path, PathBuf};

use pgrx::pg_sys;

/// `log_temp_files`, in kB (-1: off).
pub fn log_temp_files() -> i32 {
    // SAFETY: a GUC global.
    unsafe { pg_sys::log_temp_files }
}

/// `temp_file_limit`, in kB (-1: none).
pub fn temp_file_limit() -> i32 {
    // SAFETY: a GUC global.
    unsafe { pg_sys::temp_file_limit }
}

/// When this backend started (`MyStartTimestamp`).
pub fn backend_start() -> i64 {
    // SAFETY: a global set once at the backend's start.
    unsafe { pg_sys::MyStartTimestamp }
}

/// Whether the process is exiting (`proc_exit_inprogress`).
pub fn exiting() -> bool {
    // SAFETY: a global.
    unsafe { pg_sys::proc_exit_inprogress }
}

/// `pgstat_report_tempfile(size)`: a temporary file of `size` bytes is gone.
pub fn report_stats(size: u64) {
    // SAFETY: plain counters of the backend's pending statistics.
    unsafe { pg_sys::pgstat_report_tempfile(size as usize) }
}

/// The directory a new temporary file goes to, as `OpenTemporaryFile`
/// chooses it: the next of `temp_tablespaces`, else the database's
/// tablespace (relative to the data directory).
pub fn temp_dir() -> PathBuf {
    let mut path = [0 as std::ffi::c_char; pg_sys::MAXPGPATH as usize];
    // SAFETY: in a transaction (`temp_tablespaces` is looked up in it);
    // TempTablespacePath writes at most MAXPGPATH bytes, NUL included.
    unsafe {
        pg_sys::PrepareTempTablespaces();
        let mut tablespace = pg_sys::GetNextTempTableSpace();
        if tablespace == pg_sys::InvalidOid {
            tablespace = if pg_sys::MyDatabaseTableSpace != pg_sys::InvalidOid {
                pg_sys::MyDatabaseTableSpace
            } else {
                pg_sys::DEFAULTTABLESPACE_OID
            };
        }
        pg_sys::TempTablespacePath(path.as_mut_ptr(), tablespace);
    }
    // SAFETY: NUL-terminated by TempTablespacePath.
    let path = unsafe { CStr::from_ptr(path.as_ptr()) };
    PathBuf::from(
        path.to_str()
            .expect("a temporary directory's path is UTF-8"),
    )
}

/// fd.c's `log_temp_files` message for a removed file.
pub fn log_removed(path: &Path, size: u64) {
    pgrx::log!("temporary file: path \"{}\", size {size}", path.display());
}

/// Run `f` when the process exits, before its statistics are shut down
/// (`before_shmem_exit`), a FATAL's exit included.
pub fn at_exit(f: fn()) {
    // SAFETY: the trampoline turns the Datum back into the fn pointer.
    unsafe {
        pg_sys::before_shmem_exit(Some(at_exit_trampoline), pg_sys::Datum::from(f as usize));
    }
}

unsafe extern "C-unwind" fn at_exit_trampoline(_code: i32, arg: pg_sys::Datum) {
    // SAFETY: `at_exit` passed a `fn()` as this Datum.
    let f: fn() = unsafe { std::mem::transmute::<usize, fn()>(arg.value()) };
    f();
}
