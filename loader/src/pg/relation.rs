//! Relations: opening, closing, and what the loader reads off the relcache entry.

use std::ffi::{CStr, CString};
use std::ptr::NonNull;

use pgrx::pg_sys;

use super::tuple::TupDesc;

pub use pg_sys::{BlockNumber, Oid, RelFileLocator};

/// A lock mode (`lmgr.h`).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct LockMode(pg_sys::LOCKMODE);

impl LockMode {
    pub fn raw(self) -> pg_sys::LOCKMODE {
        self.0
    }
}

pub const NO_LOCK: LockMode = LockMode(pg_sys::NoLock as pg_sys::LOCKMODE);
pub const ACCESS_SHARE_LOCK: LockMode = LockMode(pg_sys::AccessShareLock as pg_sys::LOCKMODE);
pub const ACCESS_EXCLUSIVE_LOCK: LockMode =
    LockMode(pg_sys::AccessExclusiveLock as pg_sys::LOCKMODE);

/// An open relation.  Closed explicitly (`close`), never by drop: on an
/// abort the resource owner releases it.
pub struct Rel(NonNull<pg_sys::RelationData>);

impl Rel {
    /// A local benchmark's resident fixture, copied into the current context.
    #[cfg(feature = "probe")]
    pub fn copy_heap_tuples(&self) -> Vec<super::tuple::Tuple> {
        // SAFETY: the caller holds the relation lock and an active snapshot.
        // Each borrowed scan tuple is copied before advancing the scan.
        unsafe {
            let scan = pg_sys::heap_beginscan(
                self.raw(),
                pg_sys::GetActiveSnapshot(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                pg_sys::ScanOptions::SO_TYPE_SEQSCAN | pg_sys::ScanOptions::SO_ALLOW_PAGEMODE,
            );
            let mut tuples = Vec::new();
            loop {
                let tuple = pg_sys::heap_getnext(scan, pg_sys::ScanDirection::ForwardScanDirection);
                if tuple.is_null() {
                    break;
                }
                tuples.push(super::tuple::Tuple::from_raw(tuple).copy());
            }
            pg_sys::heap_endscan(scan);
            tuples
        }
    }

    /// `table_open(relid, lockmode)`.
    pub fn open_table(relid: Oid, lockmode: LockMode) -> Rel {
        // SAFETY: plain call; table_open raises instead of returning NULL.
        let p = unsafe { pg_sys::table_open(relid, lockmode.0) };
        Rel(NonNull::new(p).expect("table_open returned NULL"))
    }

    /// `table_close(rel, lockmode)`.
    pub fn close(self, lockmode: LockMode) {
        // SAFETY: an open relation the caller gives up.
        unsafe { pg_sys::table_close(self.0.as_ptr(), lockmode.0) }
    }

    pub fn from_raw(p: pg_sys::Relation) -> Rel {
        Rel(NonNull::new(p).expect("a NULL Relation"))
    }

    pub fn raw(&self) -> pg_sys::Relation {
        self.0.as_ptr()
    }

    fn data(&self) -> &pg_sys::RelationData {
        // SAFETY: an open relation.
        unsafe { &*self.0.as_ptr() }
    }

    fn form(&self) -> &pg_sys::FormData_pg_class {
        // SAFETY: an open relation has its pg_class row.
        unsafe { &*self.data().rd_rel }
    }

    /// `RelationGetRelid`.
    pub fn oid(&self) -> Oid {
        self.data().rd_id
    }

    /// `rel->rd_locator`.
    pub fn locator(&self) -> RelFileLocator {
        self.data().rd_locator
    }

    /// `RelationGetDescr`.
    pub fn descr(&self) -> TupDesc {
        TupDesc::from_raw(self.data().rd_att)
    }

    /// `rel->rd_rel->reltoastrelid`.
    pub fn toast_relid(&self) -> Oid {
        self.form().reltoastrelid
    }

    /// `rel->rd_rel->relkind == RELKIND_TOASTVALUE`.
    pub fn is_toast(&self) -> bool {
        self.form().relkind as u8 == pg_sys::RELKIND_TOASTVALUE
    }

    /// `rel->rd_rel->relpersistence`.
    pub fn persistence(&self) -> u8 {
        self.form().relpersistence as u8
    }

    pub fn get_backend(&self) -> pg_sys::ProcNumber {
        self.data().rd_backend
    }

    /// `RELATION_IS_LOCAL(rel)`: created or truncated in this transaction, or a temp table of ours.
    pub fn is_local(&self) -> bool {
        let d = self.data();
        d.rd_islocaltemp || d.rd_createSubid != 0 // InvalidSubTransactionId
    }

    /// `RelationNeedsWAL(rel)`: permanent, and wal_level is above minimal or the
    /// relation's storage was not created in this transaction.
    pub fn needs_wal(&self) -> bool {
        let d = self.data();
        // SAFETY: reads a GUC.
        let xlog_is_needed =
            unsafe { pg_sys::wal_level } >= pg_sys::WalLevel::WAL_LEVEL_REPLICA as i32;
        self.persistence() == pg_sys::RELPERSISTENCE_PERMANENT
            && (xlog_is_needed || (d.rd_createSubid == 0 && d.rd_firstRelfilelocatorSubid == 0))
    }

    /// `RelationGetNumberOfBlocks(rel)`.
    pub fn number_of_blocks(&self) -> BlockNumber {
        // SAFETY: an open relation.
        unsafe {
            pg_sys::RelationGetNumberOfBlocksInFork(
                self.0.as_ptr(),
                pg_sys::ForkNumber::MAIN_FORKNUM,
            )
        }
    }

    /// `RelationGetFillFactor(rel, default)`.
    fn fillfactor(&self, default: i32) -> i32 {
        let options = self.data().rd_options as *const pg_sys::StdRdOptions;
        if options.is_null() {
            default
        } else {
            // SAFETY: a heap relation's rd_options are StdRdOptions.
            unsafe { (*options).fillfactor }
        }
    }

    /// `RelationGetTargetPageFreeSpace(rel, HEAP_DEFAULT_FILLFACTOR)`.
    pub fn target_page_free_space(&self) -> usize {
        let fillfactor = self.fillfactor(pg_sys::HEAP_DEFAULT_FILLFACTOR as i32);
        pg_sys::BLCKSZ as usize * (100 - fillfactor as usize) / 100
    }

    /// `RelationGetToastTupleTarget(rel, default)`.
    pub fn toast_tuple_target(&self, default: i32) -> i32 {
        let options = self.data().rd_options as *const pg_sys::StdRdOptions;
        if options.is_null() {
            default
        } else {
            // SAFETY: a heap relation's rd_options are StdRdOptions.
            unsafe { (*options).toast_tuple_target }
        }
    }
}

/// `relpathbackend(locator, backend, MAIN_FORKNUM)`: the main fork's first
/// segment file.
pub fn main_fork_path(locator: RelFileLocator, backend: pg_sys::ProcNumber) -> CString {
    // SAFETY: plain call returning a NUL-terminated string by value.
    let path = unsafe {
        pg_sys::GetRelationPath(
            locator.dbOid,
            locator.spcOid,
            locator.relNumber,
            backend,
            pg_sys::ForkNumber::MAIN_FORKNUM,
        )
    };
    CStr::from_bytes_until_nul(bytemuck_free_bytes(&path.str_))
        .expect("a NUL-terminated path")
        .to_owned()
}

fn bytemuck_free_bytes(chars: &[i8]) -> &[u8] {
    // SAFETY: i8 and u8 have the same size and alignment.
    unsafe { std::slice::from_raw_parts(chars.as_ptr() as *const u8, chars.len()) }
}
