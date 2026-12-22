//! heapam.c's insertion, as pg_bulkload's BUFFERED writer goes through it
//! (lib/writer_buffered.c): the rows are counted and their first columns
//! kept, not stored, as no test reads a BUFFERED load's pages.  And the
//! removal of a unique index's duplicate (loader/src/dups.rs): the row is
//! read from the table's file through the one buffer, and its TID kept as
//! deleted.

use std::ffi::c_int;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use pgrx::pg_sys;

/// The rows heap_insert took.
static INSERTED: AtomicUsize = AtomicUsize::new(0);

/// The rows heap_insert took since the last call.
pub fn inserted() -> usize {
    INSERTED.swap(0, Ordering::Relaxed)
}

/// The first column, an int4, of the rows heap_insert took.
static VALUES: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// The first columns of the rows heap_insert took since the last call, in
/// ascending order.
pub fn inserted_values() -> Vec<i32> {
    let mut values = std::mem::take(&mut *VALUES.lock().unwrap());
    values.sort_unstable();
    values
}

/// A state no function here reads.
#[no_mangle]
pub extern "C-unwind" fn GetBulkInsertState() -> pg_sys::BulkInsertState {
    // SAFETY: plain call.
    unsafe { libc::calloc(1, 64).cast() }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn FreeBulkInsertState(bistate: pg_sys::BulkInsertState) {
    // SAFETY: a state of GetBulkInsertState.
    unsafe { libc::free(bistate.cast()) }
}

#[no_mangle]
pub extern "C-unwind" fn heap_insert(
    _relation: pg_sys::Relation,
    tup: pg_sys::HeapTuple,
    _cid: pg_sys::CommandId,
    _options: c_int,
    _bistate: pg_sys::BulkInsertState,
) {
    super::steps::delay_first_insert();
    INSERTED.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the caller's tuple, t_len bytes from its header.
    unsafe {
        let header = (*tup).t_data;
        let hoff = (*header).t_hoff as usize;
        if (*tup).t_len as usize >= hoff + 4 {
            let first = header.cast::<u8>().add(hoff).cast::<i32>().read_unaligned();
            VALUES.lock().unwrap().push(first);
        }
    }
}

/// The (block, offset) of the rows simple_heap_delete deleted since the
/// backend started (xact::start_backend).
pub static DELETED: Mutex<Vec<(u32, u16)>> = Mutex::new(Vec::new());

fn block_and_offset(tid: pg_sys::ItemPointer) -> (u32, u16) {
    // SAFETY: the caller's TID.
    let t = unsafe { *tid };
    let block = (u32::from(t.ip_blkid.bi_hi) << 16) | u32::from(t.ip_blkid.bi_lo);
    (block, t.ip_posid)
}

/// A row the load wrote is there until it is deleted (heap_is_visible).
#[no_mangle]
pub extern "C-unwind" fn table_index_fetch_tuple_check(
    _rel: pg_sys::Relation,
    tid: pg_sys::ItemPointer,
    _snapshot: pg_sys::Snapshot,
    _all_dead: *mut bool,
) -> bool {
    !DELETED.lock().unwrap().contains(&block_and_offset(tid))
}

#[no_mangle]
pub extern "C-unwind" fn simple_heap_delete(_rel: pg_sys::Relation, tid: pg_sys::ItemPointer) {
    DELETED.lock().unwrap().push(block_and_offset(tid));
}

#[repr(C, align(16))]
struct Page([u8; pg_sys::BLCKSZ as usize]);

/// The one buffer's page.
static mut PAGE: Page = Page([0; pg_sys::BLCKSZ as usize]);

/// The pages of an index ReadBuffer read in this process.
static INDEX_READS: AtomicUsize = AtomicUsize::new(0);

/// The pages of an index read in this process (a forked one's: its parent's
/// too).
pub fn index_reads() -> u64 {
    INDEX_READS.load(Ordering::Relaxed) as u64
}

/// The table's block `block` (an index's, the TOAST index's reader's) read
/// into the one buffer, buffer 1 (BufferGetPage finds it at BufferBlocks).
#[no_mangle]
pub extern "C-unwind" fn ReadBuffer(
    rel: pg_sys::Relation,
    block: pg_sys::BlockNumber,
) -> pg_sys::Buffer {
    // SAFETY: an open relation.
    let r = unsafe { &*rel };
    // SAFETY: its pg_class row.
    let name = if unsafe { (*r.rd_rel).relkind } == pg_sys::RELKIND_INDEX as std::ffi::c_char {
        INDEX_READS.fetch_add(1, Ordering::Relaxed);
        let (l, b, main) = (r.rd_locator, r.rd_backend, pg_sys::ForkNumber::MAIN_FORKNUM);
        let path = super::file::GetRelationPath(l.dbOid, l.spcOid, l.relNumber, b, main);
        super::file::path_of(path.str_.as_ptr())
    } else {
        super::file::table_file()
    };
    let file = std::fs::File::open(name).expect("the relation's file");
    // SAFETY: the one buffer, read by a caller at a time.
    unsafe {
        let page = &raw mut PAGE;
        file.read_exact_at(&mut (*page).0, u64::from(block) * u64::from(pg_sys::BLCKSZ))
            .expect("the block");
        pg_sys::BufferBlocks = (*page).0.as_mut_ptr().cast();
    }
    1
}

#[no_mangle]
pub extern "C-unwind" fn LockBuffer(_buffer: pg_sys::Buffer, _mode: c_int) {}

#[no_mangle]
pub extern "C-unwind" fn LockBufferInternal(_buffer: pg_sys::Buffer, _mode: c_int) {}

#[no_mangle]
pub extern "C-unwind" fn UnlockBuffer(_buffer: pg_sys::Buffer) {}

#[no_mangle]
pub extern "C-unwind" fn ReleaseBuffer(_buffer: pg_sys::Buffer) {}

/// Let go, the one buffer no longer holds the block: what is read from it
/// after this reads 0xff (the TOAST index's reader reads a page in place
/// only while it holds it).
#[no_mangle]
pub extern "C-unwind" fn UnlockReleaseBuffer(_buffer: pg_sys::Buffer) {
    let page = &raw mut PAGE;
    // SAFETY: the one buffer, read by a caller at a time.
    unsafe { (*page).0.fill(0xff) }
}
