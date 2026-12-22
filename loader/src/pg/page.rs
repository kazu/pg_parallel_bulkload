//! Heap pages assembled in the loader's own buffers (`bufpage.h`).

use pgrx::pg_sys;

pub use pg_sys::OffsetNumber;

pub const BLCKSZ: usize = pg_sys::BLCKSZ as usize;

/// `MaxHeapTupleSize`: BLCKSZ less the MAXALIGNed page header with one line pointer.
pub const MAX_HEAP_TUPLE_SIZE: usize = BLCKSZ - 32;

pub use ppbl_ring::exchange::maxalign;

/// One block, aligned as PostgreSQL's page code expects (`PGAlignedBlock`).
#[derive(Clone, Copy)]
#[repr(C, align(8))]
pub struct Block(pub [u8; BLCKSZ]);

// SAFETY: repr(C) over a byte array: any bytes are a valid page image.
unsafe impl crate::shm::Pod for Block {}

impl Block {
    pub const ZERO: Block = Block([0; BLCKSZ]);

    fn raw(&mut self) -> pg_sys::Page {
        self.0.as_mut_ptr() as pg_sys::Page
    }

    /// `PageInit(page, BLCKSZ, 0)`.
    pub fn init(&mut self) {
        // SAFETY: a block of BLCKSZ bytes.
        unsafe { super::raw::PageInit(self.raw(), BLCKSZ, 0) }
    }

    /// `PageGetFreeSpace`.
    pub fn free_space(&mut self) -> usize {
        // SAFETY: an initialised page.
        unsafe { super::raw::PageGetFreeSpace(self.raw()) }
    }

    /// `PageAddItem(page, item, size, InvalidOffsetNumber, false, true)`:
    /// the heap tuple image goes to the next line pointer.  `InvalidOffsetNumber`
    /// (with a WARNING from PostgreSQL) when it does not fit.
    pub fn add_heap_item(&mut self, item: &[u8]) -> OffsetNumber {
        // SAFETY: an initialised page; `item` is read for its length.
        unsafe {
            super::raw::PageAddItemExtended(
                self.raw(),
                item.as_ptr().cast(),
                item.len(),
                pg_sys::InvalidOffsetNumber,
                pg_sys::PAI_IS_HEAP as i32,
            )
        }
    }

    /// `item->t_ctid = tid` for the heap tuple at `offnum`.
    pub fn set_item_ctid(&mut self, offnum: OffsetNumber, tid: pg_sys::ItemPointerData) {
        // SAFETY: `offnum` was returned by add_heap_item on this page, so the
        // line pointer and the tuple header behind it are in the block.
        // PageGetItemId / PageGetItem are inline in C; pgrx offers them only
        // through its per-call guard, so the arithmetic is written out here.
        unsafe {
            let header = self.raw() as *mut pg_sys::PageHeaderData;
            let item_id = (*header).pd_linp.as_ptr().add(offnum as usize - 1);
            let item = self.0.as_mut_ptr().add((*item_id).lp_off() as usize);
            (*(item as pg_sys::HeapTupleHeader)).t_ctid = tid;
        }
    }

    /// `PageSetLSN`.
    pub fn set_lsn(&mut self, lsn: pg_sys::XLogRecPtr) {
        // SAFETY: an initialised page header.
        unsafe {
            let header = &mut *(self.raw() as pg_sys::PageHeader);
            header.pd_lsn.lsn = if cfg!(target_endian = "little") {
                lsn.rotate_left(32)
            } else {
                lsn
            };
        }
    }

    /// `PageSetChecksum(page, blkno)`.
    pub fn set_checksum_inplace(&mut self, blkno: pg_sys::BlockNumber) {
        // SAFETY: an initialised page.
        unsafe { super::raw::PageSetChecksum(self.raw(), blkno) }
    }
}
