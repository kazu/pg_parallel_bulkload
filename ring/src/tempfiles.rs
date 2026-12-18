//! A load's temporary files outside PostgreSQL's fd.c (its run directories,
//! loader/src/runs.rs), named, counted and removed by fd.c's rules for
//! temporary files: a restart's cleanup takes them, and `temp_file_limit`,
//! `log_temp_files` and the statistics see them.

use std::fs;
use std::io;
use std::path::Path;

/// fd.c's PG_TEMP_FILE_PREFIX: what a restart removes from the temporary
/// directories.
pub const PREFIX: &str = "pgsql_tmp";

/// The name of the `n`th run directory of `kind` of the backend `pid` that
/// started at `start`: no other backend's, its PID reused or not.
pub fn dir_name(pid: u32, start: i64, n: u32, kind: &str) -> String {
    format!("{PREFIX}{pid}.ppbl{start}-{n}.{kind}")
}

/// fd.c's ReportTemporaryFileUsage: whether removing a file of `size` bytes
/// is logged under `log_temp_files` (kB; -1 logs nothing).
pub fn logged(size: u64, log_temp_files: i32) -> bool {
    log_temp_files >= 0 && size / 1024 >= log_temp_files as u64
}

/// The bytes of a process's run files, which `temp_file_limit` limits as
/// fd.c's temporary_files_size does, apart from it.
#[derive(Debug, Default)]
pub struct Usage {
    bytes: u64,
}

impl Usage {
    pub const fn new() -> Usage {
        Usage { bytes: 0 }
    }

    /// Count `n` more bytes, unless they take the total past `limit_kb`
    /// (`temp_file_limit`; -1 is none), as fd.c's FileWrite refuses a write:
    /// false then, and nothing counted.
    pub fn grow(&mut self, n: u64, limit_kb: i32) -> bool {
        let total = self.bytes + n;
        if limit_kb >= 0 && total > limit_kb as u64 * 1024 {
            return false;
        }
        self.bytes = total;
        true
    }

    /// `n` bytes removed.
    pub fn shrink(&mut self, n: u64) {
        self.bytes -= n;
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// Remove the file at `path`, then hand `removed` its path and size.
pub fn remove_file(path: &Path, removed: &mut impl FnMut(&Path, u64)) -> io::Result<()> {
    let size = fs::symlink_metadata(path)?.len();
    fs::remove_file(path)?;
    removed(path, size);
    Ok(())
}

/// Remove `dir` and everything in it, each file through `remove_file`; a
/// missing `dir` is nothing to remove.
pub fn remove_tree(dir: &Path, removed: &mut impl FnMut(&Path, u64)) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_tree(&entry.path(), removed)?;
        } else {
            remove_file(&entry.path(), removed)?;
        }
    }
    fs::remove_dir(dir)
}
