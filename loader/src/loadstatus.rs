//! pg_bulkload's load status file ($PGDATA/pg_bulkload/<db>.<rel>.loadstatus),
//! written the way its DIRECT writer writes it, so that `pg_bulkload -r` finds
//! the file a crashed load left behind and removes it (its `ClearLoadedPage`,
//! meant to blank the load's pages, returns before writing any).  One file per
//! load, owned by the leader: `exist_cnt` is the relation's size at the start
//! and `create_cnt` grows with every extent handed out (a write, fsynced when
//! `FSYNC`), before any page of that extent reaches the data file; into a
//! temporary table it stays 0 (load.rs says why).
//! `ppbl -r` (ring/src/recovery.rs) finds the file the same way and clears
//! those pages.  Written only as it is created, the file of a load into a
//! temporary table does not stop the load where pg_bulkload's, written again
//! at every flush, stops it with an ERROR: on a failure of that write (EIO,
//! ENOSPC).

use std::cell::{Cell, RefCell};
use std::ffi::CString;

use ppbl_ring::loadstatus::{write_then_sync, Failed};

use crate::bl;
use crate::pg::error;
use crate::pg::fd::{self, Fd};
use crate::pg::relation::{BlockNumber, Oid, RelFileLocator};

/// Whether the loadstatus file is fsynced after each write; off, as the
/// fsync per extent made the 1 GiB load 24% slower (git_task 016).
const FSYNC: bool = false;

/// A loadstatus file, created by `create`; `unlink` removes it.  Shared
/// between the leader's bookkeeping and its own writer, hence the cells.
pub struct LoadStatusFile {
    ls: RefCell<bl::LoadStatus>,
    fd: Cell<Option<Fd>>,
    path: String,
    /// The relation and the block the load began at: the load's segment
    /// files are the one holding that block and those after it.
    pub start: (RelFileLocator, BlockNumber),
}

impl LoadStatusFile {
    /// `CreateLoadStatusFile`: a file that already exists means a crashed load nobody recovered.
    pub fn create(relid: Oid, locator: RelFileLocator, exist_cnt: BlockNumber) -> LoadStatusFile {
        bl::validate_lsf_directory();
        let ls = bl::LoadStatus::new(relid, locator, exist_cnt);
        let path = ls.path();
        let cpath = CString::new(path.as_str()).expect("no NUL in the path");
        let fd = match fd::basic_open_perm(
            &cpath,
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
            libc::S_IRUSR | libc::S_IWUSR,
        ) {
            Ok(fd) => fd,
            Err(errno) => error::raise_file(
                errno,
                format!("could not create loadstatus file \"{path}\""),
            ),
        };
        let lsf = LoadStatusFile {
            ls: RefCell::new(ls),
            fd: Cell::new(Some(fd)),
            path,
            start: (locator, exist_cnt),
        };
        if let Err(Failed::Write(errno) | Failed::Fsync(errno)) = write_then_sync(
            FSYNC,
            || fd.write_once(lsf.ls.borrow().bytes()),
            || fd.fsync(),
        ) {
            lsf.unlink();
            error::raise_file(
                errno,
                format!("could not write loadstatus file \"{}\"", lsf.path),
            );
        }
        lsf
    }

    /// `ExtendLoadStatusFile`: `create_cnt` blocks are now covered.
    pub fn extend(&self, create_cnt: BlockNumber) {
        let fd = self.fd.get().expect("an open loadstatus file");
        let mut ls = self.ls.borrow_mut();
        ls.set_create_cnt(create_cnt);
        match write_then_sync(FSYNC, || fd.pwrite_once(ls.bytes(), 0), || fd.fsync()) {
            Ok(()) => {}
            Err(Failed::Write(errno)) => {
                error::raise_file(errno, format!("could not write to \"{}\"", self.path))
            }
            Err(Failed::Fsync(errno)) => {
                error::raise_file(errno, format!("could not fsync file \"{}\"", self.path))
            }
        }
    }

    /// `UnlinkLoadStatusFile`: close and remove; nothing when already unlinked.
    pub fn unlink(&self) {
        let Some(fd) = self.fd.take() else {
            return;
        };
        let _ = fd.close();
        let cpath = CString::new(self.path.as_str()).expect("no NUL in the path");
        if let Err(errno) = fd::unlink(&cpath) {
            if errno != libc::ENOENT {
                error::raise_file(errno, "could not unlink load status file");
            }
        }
    }

    /// The new local DIRECT writer retries unlink after a caught ERROR even
    /// when the first attempt already took ownership of the descriptor.
    pub fn unlink_retry(&self) {
        if let Some(fd) = self.fd.take() {
            let _ = fd.close();
        }
        let cpath = CString::new(self.path.as_str()).expect("no NUL in the path");
        if let Err(errno) = fd::unlink(&cpath) {
            if errno != libc::ENOENT {
                error::raise_file(errno, "could not unlink load status file");
            }
        }
    }

    /// The file's unlink for a thread other than the backend's, without
    /// fd.c: the fd stays open for `unlink`, which then closes it and finds
    /// the file gone, or meets again what this unlink met and raises it.
    pub fn unlinker(&self) -> impl FnOnce() + Send {
        let cpath = CString::new(self.path.as_str()).expect("no NUL in the path");
        move || {
            let _ = fd::unlink(&cpath);
        }
    }
}
