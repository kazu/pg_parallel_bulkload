//! A relation file through the storage manager (`smgr.h`), by its locator:
//! extended with zero pages, written and read in whole blocks, from any
//! process.  Writes are registered with the checkpointer (no `skipFsync`),
//! so the file is fsynced like one bufmgr wrote.

use std::ptr::NonNull;

use pgrx::pg_sys;

use super::btree::BulkPage;
use super::page::Block;
use super::relation::{BlockNumber, RelFileLocator};

pub struct Smgr(NonNull<pg_sys::SMgrRelationData>);

impl Smgr {
    /// `smgropen(locator, backend)` (`INVALID_PROC_NUMBER` for a permanent relation).
    pub fn open(locator: RelFileLocator, backend: pg_sys::ProcNumber) -> Smgr {
        // SAFETY: plain call; it raises instead of returning NULL.
        let p = unsafe { pg_sys::smgropen(locator, backend) };
        Smgr(NonNull::new(p).expect("smgropen"))
    }

    /// `smgrzeroextend(MAIN_FORKNUM, blkno, n, false)`: blocks
    /// [blkno, blkno + n) appended as zero pages (blkno is the file's end).
    pub fn zeroextend(&self, blkno: BlockNumber, n: usize) {
        // SAFETY: an open relation; extending in order is the caller's job.
        unsafe {
            pg_sys::smgrzeroextend(
                self.0.as_ptr(),
                pg_sys::ForkNumber::MAIN_FORKNUM,
                blkno,
                n as i32,
                false,
            )
        }
    }

    /// `smgrwritev(MAIN_FORKNUM, blkno, pages, n, false)`: the pages to
    /// blocks [blkno, blkno + n), which exist already.
    pub fn write(&self, blkno: BlockNumber, pages: &[BulkPage]) {
        let mut ptrs: Vec<*const std::ffi::c_void> =
            pages.iter().map(|p| p.page() as *const _).collect();
        // SAFETY: an open relation; `ptrs` are BLCKSZ pages for the call.
        unsafe {
            pg_sys::smgrwritev(
                self.0.as_ptr(),
                pg_sys::ForkNumber::MAIN_FORKNUM,
                blkno,
                ptrs.as_mut_ptr(),
                pages.len() as BlockNumber,
                false,
            )
        }
    }

    /// `smgrreadv(MAIN_FORKNUM, blkno, &page, 1)`.
    pub fn read(&self, blkno: BlockNumber, page: &mut BulkPage) {
        let mut ptrs = [page.page() as *mut std::ffi::c_void];
        // SAFETY: an open relation; one BLCKSZ page.
        unsafe {
            pg_sys::smgrreadv(
                self.0.as_ptr(),
                pg_sys::ForkNumber::MAIN_FORKNUM,
                blkno,
                ptrs.as_mut_ptr(),
                1,
            )
        }
    }

    /// `smgrreadv(MAIN_FORKNUM, blkno, pages, blocks.len())` into `blocks`.
    pub fn read_blocks(&self, blkno: BlockNumber, blocks: &mut [Block]) {
        let mut ptrs: Vec<*mut std::ffi::c_void> =
            blocks.iter_mut().map(|b| b.0.as_mut_ptr().cast()).collect();
        // SAFETY: an open relation; one BLCKSZ buffer per pointer.
        unsafe {
            pg_sys::smgrreadv(
                self.0.as_ptr(),
                pg_sys::ForkNumber::MAIN_FORKNUM,
                blkno,
                ptrs.as_mut_ptr(),
                ptrs.len() as pg_sys::BlockNumber,
            )
        }
    }

    /// `smgrclose`.
    pub fn close(self) {
        // SAFETY: opened by `open`, given up here.
        unsafe { pg_sys::smgrclose(self.0.as_ptr()) }
    }
}
