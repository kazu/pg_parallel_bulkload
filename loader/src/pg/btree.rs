//! B-tree pages and index tuples for the bulk build (nbtree.h, itup.h,
//! bulk_write.h, smgr.h): what nbtsort.c's page building and pg_bulkload's
//! merge touch, as typed operations on bulk-write buffers.

use std::ptr::NonNull;

use pgrx::pg_sys;
use ppbl_ring::runfile::INDEX_SIZE_MASK;

use super::memory::Context;
use super::relation::{Rel, RelFileLocator};
use super::tuple::{Datum, TupDesc, Tuple};

pub use super::index::IndexRel;
pub use super::tuple::ItemPointerData;
pub use pg_sys::{BlockNumber, OffsetNumber};

pub const BLCKSZ: usize = pg_sys::BLCKSZ as usize;
pub const P_NONE: BlockNumber = 0;
pub const P_HIKEY: OffsetNumber = 1;
pub const P_FIRSTKEY: OffsetNumber = 2;
pub const BTREE_METAPAGE: BlockNumber = 0;
const BTP_LEAF: u16 = 1;
const BTP_ROOT: u16 = 2;
const BTP_DELETED: u16 = 4;
const BTP_META: u16 = 8;
const BTP_HALF_DEAD: u16 = 16;
const BTREE_MAGIC: u32 = 0x053162;
const BTREE_VERSION: u32 = 4;
const BTREE_NONLEAF_FILLFACTOR: usize = 70;
const BTREE_DEFAULT_FILLFACTOR: i32 = 90;
/// `BTMaxItemSize` (`ppbl_ring::btree::MAX_ITEM_SIZE`).
pub const BT_MAX_ITEM_SIZE: usize = ppbl_ring::btree::MAX_ITEM_SIZE;
const INDEX_ALT_TID_MASK: u16 = 0x2000;
const INDEX_NULL_MASK: u16 = 0x8000;
const BT_PIVOT_HEAP_TID_ATTR: u16 = 0x1000;
const BT_IS_POSTING: u16 = 0x2000;
const BT_OFFSET_MASK: u16 = 0x0fff;
const SIZEOF_PAGE_HEADER_DATA: usize = 24;
const SIZEOF_ITEM_ID_DATA: usize = 4;
const SIZEOF_INDEX_TUPLE_DATA: usize = 8;
/// `SK_BT_DESC`, `SK_BT_NULLS_FIRST`: INDOPTION bits shifted into sk_flags.
const SK_BT_DESC: i32 = 1 << 24;
const SK_BT_NULLS_FIRST: i32 = 1 << 25;
/// `PROGRESS_CREATEIDX_TUPLES_DONE`.
const PROGRESS_CREATEIDX_TUPLES_DONE: i32 = 12;

/// `IndexRelationGetNumberOfKeyAttributes`.
pub fn key_attributes(index: IndexRel) -> usize {
    // SAFETY: an open index has its pg_index row.
    unsafe { (*(*index.raw()).rd_index).indnkeyatts as usize }
}

/// `RelationGetRelationName`.
pub fn relation_name(index: IndexRel) -> String {
    // SAFETY: an open relation has its pg_class row; relname is NUL-terminated.
    unsafe {
        std::ffi::CStr::from_ptr((*(*index.raw()).rd_rel).relname.data.as_ptr())
            .to_string_lossy()
            .into_owned()
    }
}

/// `BTGetTargetPageFreeSpace(index)`.
pub fn target_page_free_space(index: IndexRel) -> usize {
    // SAFETY: a B-tree's rd_options are BTOptions or NULL.
    let fillfactor = unsafe {
        let options = (*index.raw()).rd_options as *const pg_sys::BTOptions;
        if options.is_null() {
            BTREE_DEFAULT_FILLFACTOR
        } else {
            (*options).fillfactor
        }
    };
    BLCKSZ * (100 - fillfactor as usize) / 100
}

/// `BTGetDeduplicateItems(index)`.
pub fn deduplicate_items(index: IndexRel) -> bool {
    // SAFETY: as above.
    unsafe {
        let options = (*index.raw()).rd_options as *const pg_sys::BTOptions;
        options.is_null() || (*options).deduplicate_items
    }
}

/// Non-leaf pages are filled to BTREE_NONLEAF_FILLFACTOR.
pub fn nonleaf_target_free_space() -> usize {
    BLCKSZ * (100 - BTREE_NONLEAF_FILLFACTOR) / 100
}

/// `LockRelation(index, AccessExclusiveLock)`, `FlushRelationBuffers`,
/// `RelationSetNewRelfilenumber(index, persistence)`: the old file stays on
/// disk until the commit unlinks it; the locator before the switch is returned.
pub fn switch_to_new_relfilenumber(index: IndexRel) -> RelFileLocator {
    // SAFETY: an open index the caller's transaction owns.
    unsafe {
        pg_sys::LockRelation(index.raw(), pg_sys::AccessExclusiveLock as pg_sys::LOCKMODE);
        pg_sys::FlushRelationBuffers(index.raw());
        let old = (*index.raw()).rd_locator;
        pg_sys::RelationSetNewRelfilenumber(index.raw(), (*(*index.raw()).rd_rel).relpersistence);
        old
    }
}

/// `RelationNeedsWAL(index)`: permanent, and either `wal_level` >= replica
/// or the relation's file is not new in this transaction.
pub fn needs_wal(index: IndexRel) -> bool {
    Rel::from_raw(index.raw()).needs_wal()
}

/// `RelationGetNumberOfBlocks(index)`: 1 for an empty B-tree (its metapage).
pub fn index_blocks(index: IndexRel) -> BlockNumber {
    // SAFETY: an open relation.
    unsafe {
        pg_sys::RelationGetNumberOfBlocksInFork(index.raw(), pg_sys::ForkNumber::MAIN_FORKNUM)
    }
}

/// `rd_backend`, for `Smgr::open`.
pub fn backend_of(index: IndexRel) -> pg_sys::ProcNumber {
    Rel::from_raw(index.raw()).get_backend()
}

/// `pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, n)`.
pub fn report_tuples_done(n: i64) {
    // SAFETY: plain call.
    unsafe { super::raw::pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, n) }
}

/// An index tuple: in a page, owned by a tuplesort until its next fetch, or
/// palloc'd (`copy`, `form_posting`, `truncate`, `minus_infinity`).
#[derive(Clone, Copy)]
pub struct IndexTuple(NonNull<pg_sys::IndexTupleData>);

impl IndexTuple {
    fn from_raw(p: pg_sys::IndexTuple) -> Option<IndexTuple> {
        NonNull::new(p).map(IndexTuple)
    }

    pub fn raw(self) -> pg_sys::IndexTuple {
        self.0.as_ptr()
    }

    fn header(&self) -> &pg_sys::IndexTupleData {
        // SAFETY: a live index tuple.
        unsafe { &*self.0.as_ptr() }
    }

    /// `IndexTupleSize`.
    pub fn size(self) -> usize {
        (self.header().t_info & INDEX_SIZE_MASK) as usize
    }

    /// `IndexTupleHasNulls`.
    fn has_nulls(self) -> bool {
        self.header().t_info & INDEX_NULL_MASK != 0
    }

    /// `itup->t_tid`.
    pub fn tid(self) -> ItemPointerData {
        self.header().t_tid
    }

    /// `BTreeTupleGetHeapTID(itup)` of a leaf item: the first TID of a posting
    /// list, else `t_tid`.
    pub fn heap_tid(self) -> ItemPointerData {
        let h = self.header();
        if h.t_info & INDEX_ALT_TID_MASK != 0 && h.t_tid.ip_posid & BT_IS_POSTING != 0 {
            // SAFETY: a posting list starts at the posting offset inside the tuple.
            unsafe {
                *(self.0.as_ptr().cast::<u8>().add(self.posting_offset()) as *const ItemPointerData)
            }
        } else {
            h.t_tid
        }
    }

    pub fn set_tid(self, tid: ItemPointerData) {
        // SAFETY: a live tuple we may write (a copy or an old-index page in our buffer).
        unsafe { (*self.0.as_ptr()).t_tid = tid }
    }

    /// `BTreeTupleGetNAtts(itup, rel)`: the key columns a pivot carries
    /// (`nkeyatts` for a tuple that is not a pivot).
    pub fn key_natts(self, nkeyatts: usize) -> usize {
        let h = self.header();
        if h.t_info & INDEX_ALT_TID_MASK != 0 {
            (h.t_tid.ip_posid & BT_OFFSET_MASK) as usize
        } else {
            nkeyatts
        }
    }

    /// `BTreeTupleGetHeapTID(itup) != NULL` for a pivot: its heap TID was kept.
    pub fn pivot_heap_tid(self) -> bool {
        let h = self.header();
        h.t_info & INDEX_ALT_TID_MASK != 0 && h.t_tid.ip_posid & BT_PIVOT_HEAP_TID_ATTR != 0
    }

    /// `BTreeTupleSetNAtts(itup, nkeyatts, heaptid)`.
    pub fn set_natts(self, nkeyatts: u16, heaptid: bool) {
        // SAFETY: a live tuple we may write.
        unsafe {
            let t = &mut *self.0.as_ptr();
            t.t_info |= INDEX_ALT_TID_MASK;
            let v = if heaptid {
                nkeyatts | BT_PIVOT_HEAP_TID_ATTR
            } else {
                nkeyatts
            };
            t.t_tid.ip_posid = v;
        }
    }

    /// `BTreeTupleSetDownLink(itup, blkno)`.
    pub fn set_downlink(self, blkno: BlockNumber) {
        // SAFETY: a live tuple we may write.
        unsafe {
            let t = &mut *self.0.as_ptr();
            t.t_tid.ip_blkid.bi_hi = (blkno >> 16) as u16;
            t.t_tid.ip_blkid.bi_lo = (blkno & 0xffff) as u16;
        }
    }

    /// `BTreeTupleGetDownLink(itup)`.
    pub fn downlink(self) -> BlockNumber {
        block_number(self.header().t_tid)
    }

    /// `BTreeTupleGetPostingOffset(posting)`.
    pub fn posting_offset(self) -> usize {
        self.downlink() as usize
    }

    /// `CopyIndexTuple`.
    pub fn copy(self) -> IndexTuple {
        // SAFETY: a live tuple.
        unsafe {
            IndexTuple::from_raw(super::raw::CopyIndexTuple(self.0.as_ptr()))
                .expect("CopyIndexTuple")
        }
    }

    /// `pfree`.
    pub fn free(self) {
        // SAFETY: a palloc'd tuple given up here.
        unsafe { super::raw::pfree(self.0.as_ptr().cast()) }
    }

    /// A minus-infinity pivot: `palloc0(sizeof(IndexTupleData))`, size set, natts 0.
    pub fn minus_infinity() -> IndexTuple {
        // SAFETY: palloc0 of the header size.
        let t = unsafe { pg_sys::palloc0(SIZEOF_INDEX_TUPLE_DATA) as pg_sys::IndexTuple };
        let t = IndexTuple::from_raw(t).expect("palloc0");
        // SAFETY: just allocated.
        unsafe { (*t.0.as_ptr()).t_info = SIZEOF_INDEX_TUPLE_DATA as u16 };
        t.set_natts(0, false);
        t
    }

    /// `index_form_tuple_context(desc, values, isnull, cx)`: the entry
    /// allocated in `cx`, TID unset.
    pub fn form_in(desc: TupDesc, values: &[Datum], isnull: &[bool], cx: Context) -> IndexTuple {
        // SAFETY: arrays of at least the descriptor's attributes; the
        // function reads them and allocates the tuple in a live context.
        let t = unsafe {
            pg_sys::index_form_tuple_context(desc.raw(), values.as_ptr(), isnull.as_ptr(), cx.raw())
        };
        IndexTuple::from_raw(t).expect("index_form_tuple_context")
    }

    /// `index_deform_tuple(itup, desc, values, isnull)`: arrays of the
    /// descriptor's attributes.
    pub fn deform(self, desc: TupDesc, values: &mut [Datum], isnull: &mut [bool]) {
        assert!(values.len() >= desc.natts() && isnull.len() >= desc.natts());
        // SAFETY: a live tuple over the descriptor; arrays of its attributes.
        unsafe {
            pg_sys::index_deform_tuple(
                self.0.as_ptr(),
                desc.raw(),
                values.as_mut_ptr(),
                isnull.as_mut_ptr(),
            )
        }
    }

    /// The sort keys written after an entry in a run (`bytes`, their
    /// length), valid as long as the bytes are, like `at`.
    pub fn keys_at(bytes: &[u8], len: usize) -> &'static [u8] {
        assert!(bytes.len() >= len);
        // SAFETY: the run cursor's window holds the bytes until it is
        // advanced, as the caller promises for `at`.
        unsafe { std::slice::from_raw_parts(bytes.as_ptr(), len) }
    }

    /// The entry at the start of `bytes` (MAXALIGNed, holding its whole
    /// image), valid as long as the bytes are.
    pub fn at(bytes: &[u8]) -> IndexTuple {
        assert!(bytes.len() >= SIZEOF_INDEX_TUPLE_DATA);
        assert!(
            (bytes.as_ptr() as usize).is_multiple_of(8),
            "an entry must be MAXALIGNed"
        );
        // SAFETY: the bytes of an IndexTuple, as the caller promises.
        IndexTuple::from_raw(bytes.as_ptr() as pg_sys::IndexTuple).expect("a non-null slice")
    }

    /// A palloc'd copy of an entry's bytes (its whole `IndexTupleSize`).
    pub fn from_image(image: &[u8]) -> IndexTuple {
        // SAFETY: a fresh allocation of the image's size, filled from it.
        unsafe {
            let p = pg_sys::palloc(image.len()) as *mut u8;
            std::ptr::copy_nonoverlapping(image.as_ptr(), p, image.len());
            IndexTuple::from_raw(p as pg_sys::IndexTuple).expect("palloc")
        }
    }

    /// The tuple's bytes.
    pub fn image(self) -> &'static [u8] {
        // SAFETY: a live tuple of `size` bytes; as long-lived as the caller keeps it.
        unsafe { std::slice::from_raw_parts(self.0.as_ptr() as *const u8, self.size()) }
    }

    /// `index_getattr(itup, attnum, desc, &isnull)`: `None` for NULL.  The
    /// column's offset is the one `desc` caches (`attcacheoff`) in a tuple
    /// without NULLs, as index_getattr takes it, else the walk of
    /// nocache_index_getattr over the columns up to it: a NULL takes no
    /// room, a value is aligned (a varlena only at a pad byte) and then
    /// passed by its length.  The value is read as `fetch_att` reads it.
    pub fn attr(self, attnum: usize, desc: TupDesc) -> Option<Datum> {
        // SAFETY: a live tuple over `desc`; attnum is 1-based and within it,
        // and the walk stays within the tuple's columns.
        unsafe {
            let tup = self.0.as_ptr() as *const u8;
            let att = |i: usize| &*(*desc.raw()).compact_attrs.as_ptr().add(i);
            let isnull =
                |i: usize| *tup.add(SIZEOF_INDEX_TUPLE_DATA + (i >> 3)) & (1 << (i & 7)) == 0;
            let nulls = self.has_nulls();
            if nulls && isnull(attnum - 1) {
                return None;
            }
            // IndexInfoFindDataOffset: MAXALIGN(sizeof(IndexTupleData)), and
            // with the NULL bitmap (IndexAttributeBitMapData, 4 bytes) 16
            let data = tup.add(if nulls { 16 } else { SIZEOF_INDEX_TUPLE_DATA });
            let target = att(attnum - 1);
            let off = if !nulls && target.attcacheoff >= 0 {
                target.attcacheoff as usize
            } else {
                let mut off = 0usize;
                for i in 0..attnum {
                    if nulls && isnull(i) {
                        continue;
                    }
                    let a = att(i);
                    // att_pointer_alignby, att_nominal_alignby
                    if !(a.attlen == -1 && *data.add(off) != 0) {
                        let by = a.attalignby as usize;
                        off = (off + by - 1) & !(by - 1);
                    }
                    if i + 1 == attnum {
                        break;
                    }
                    // att_addlength_pointer
                    off += match a.attlen {
                        len if len > 0 => len as usize,
                        -1 => pgrx::varlena::varsize_any(data.add(off).cast()),
                        _ => std::ffi::CStr::from_ptr(data.add(off).cast()).count_bytes() + 1,
                    };
                }
                off
            };
            let p = data.add(off);
            Some(Datum::from(match (target.attbyval, target.attlen) {
                (false, _) => p as usize,
                (true, 1) => p.cast::<std::ffi::c_char>().read_unaligned() as usize,
                (true, 2) => p.cast::<i16>().read_unaligned() as usize,
                (true, 4) => p.cast::<i32>().read_unaligned() as usize,
                (true, 8) => p.cast::<usize>().read_unaligned(),
                (true, len) => panic!("unsupported byval length: {len}"),
            }))
        }
    }
}

/// `BTScanInsert`: the insertion scan key of the index, with `allequalimage`.
pub struct InsertKey(NonNull<pg_sys::BTScanInsertData>);

impl InsertKey {
    /// `_bt_mkscankey(index, NULL)` with `allequalimage = _bt_allequalimage(index, true)`.
    pub fn make(index: IndexRel) -> InsertKey {
        // SAFETY: an open index.
        unsafe {
            let k = pg_sys::_bt_mkscankey(index.raw(), std::ptr::null_mut());
            (*k).allequalimage = pg_sys::_bt_allequalimage(index.raw(), true);
            InsertKey(NonNull::new(k).expect("_bt_mkscankey"))
        }
    }

    pub fn all_equal_image(&self) -> bool {
        // SAFETY: a live key.
        unsafe { (*self.0.as_ptr()).allequalimage }
    }

    pub fn raw(&self) -> pg_sys::BTScanInsert {
        self.0.as_ptr()
    }

    /// pg_bulkload's `compare_indextuple` over the first `keysz` key columns:
    /// the comparison and whether a NULL took part.
    pub fn compare(
        &self,
        a: IndexTuple,
        b: IndexTuple,
        keysz: usize,
        desc: TupDesc,
    ) -> (i32, bool) {
        let mut hasnull = false;
        for i in 1..=keysz {
            // SAFETY: scankeys has keysz entries, each with its comparison function.
            let entry = unsafe { &mut *(*self.0.as_ptr()).scankeys.as_mut_ptr().add(i - 1) };
            let (va, vb) = (a.attr(i, desc), b.attr(i, desc));
            let compare = match (va, vb) {
                (None, None) => {
                    hasnull = true;
                    0
                }
                (None, Some(_)) => {
                    hasnull = true;
                    if entry.sk_flags & SK_BT_NULLS_FIRST != 0 {
                        -1
                    } else {
                        1
                    }
                }
                (Some(_), None) => {
                    hasnull = true;
                    if entry.sk_flags & SK_BT_NULLS_FIRST != 0 {
                        1
                    } else {
                        -1
                    }
                }
                (Some(da), Some(db)) => {
                    // SAFETY: the key's function with its collation and two datums of its type.
                    let c = unsafe {
                        pg_sys::FunctionCall2Coll(&mut entry.sk_func, entry.sk_collation, da, db)
                    };
                    let c = c.value() as i32;
                    if entry.sk_flags & SK_BT_DESC != 0 {
                        -c
                    } else {
                        c
                    }
                }
            };
            if compare != 0 {
                return (compare, hasnull);
            }
        }
        (0, hasnull)
    }
}

/// `index_truncate_tuple(desc, itup, leavenatts)`: a palloc'd pivot of the
/// first `leavenatts` columns, without heap TID.
pub fn truncate_tuple(desc: TupDesc, itup: IndexTuple, leavenatts: usize) -> IndexTuple {
    // SAFETY: a live tuple over the descriptor; leavenatts within its columns.
    let t = unsafe { pg_sys::index_truncate_tuple(desc.raw(), itup.raw(), leavenatts as i32) };
    IndexTuple::from_raw(t).expect("index_truncate_tuple")
}

/// `_bt_truncate(index, lastleft, firstright, inskey)`: a palloc'd pivot.
pub fn truncate(
    index: IndexRel,
    lastleft: IndexTuple,
    firstright: IndexTuple,
    key: &InsertKey,
) -> IndexTuple {
    // SAFETY: live tuples and the index's key.
    unsafe {
        IndexTuple::from_raw(super::raw::_bt_truncate(
            index.raw(),
            lastleft.raw(),
            firstright.raw(),
            key.raw(),
        ))
        .expect("_bt_truncate")
    }
}

/// `_bt_keep_natts_fast(index, lastleft, firstright)`.
pub fn keep_natts_fast(index: IndexRel, lastleft: IndexTuple, firstright: IndexTuple) -> usize {
    // SAFETY: live tuples.
    unsafe {
        super::raw::_bt_keep_natts_fast(index.raw(), lastleft.raw(), firstright.raw()) as usize
    }
}

/// `ItemPointerGetBlockNumberNoCheck(tid)`.
pub fn block_number(tid: ItemPointerData) -> BlockNumber {
    ((tid.ip_blkid.bi_hi as u32) << 16) | tid.ip_blkid.bi_lo as u32
}

/// `ItemPointerCompare(a, b)`.
pub fn compare_tids(a: ItemPointerData, b: ItemPointerData) -> i32 {
    // ItemPointerCompare (itemptr.c): the block, then the offset
    (block_number(a), a.ip_posid).cmp(&(block_number(b), b.ip_posid)) as i32
}

impl IndexTuple {
    /// The column as PostgreSQL's own `index_deform_tuple` reads it, which
    /// `attr` agrees with.
    #[cfg(feature = "probe")]
    pub fn attr_pg(self, attnum: usize, desc: TupDesc) -> Option<Datum> {
        let n = desc.natts();
        let (mut values, mut isnull) = (vec![Datum::from(0usize); n], vec![false; n]);
        self.deform(desc, &mut values, &mut isnull);
        (!isnull[attnum - 1]).then_some(values[attnum - 1])
    }
}

/// `BTDedupState` of the sort-time deduplication (`_bt_load`).
pub struct DedupState(NonNull<pg_sys::BTDedupStateData>);

impl DedupState {
    /// `palloc` and the field settings `_bt_load` makes; `maxpostingsize` as
    /// its comment computes it, with the htids array of that size.
    pub fn alloc() -> DedupState {
        // SAFETY: palloc of the struct, every field set as _bt_load sets it.
        unsafe {
            let d = pg_sys::palloc0(std::mem::size_of::<pg_sys::BTDedupStateData>())
                as *mut pg_sys::BTDedupStateData;
            (*d).deduplicate = true;
            (*d).nmaxitems = 0;
            (*d).maxpostingsize = (BLCKSZ * 10 / 100 / 8 * 8) - SIZEOF_ITEM_ID_DATA;
            (*d).base = std::ptr::null_mut();
            (*d).baseoff = pg_sys::InvalidOffsetNumber;
            (*d).basetupsize = 0;
            // the TIDs of any leaf item: an old index's posting list made by a
            // dedup pass holds up to BTMaxItemSize / 2 of them, more than
            // _bt_load's maxpostingsize (a tenth of a page) would hold
            (*d).htids = pg_sys::palloc(BT_MAX_ITEM_SIZE) as *mut ItemPointerData;
            (*d).nhtids = 0;
            (*d).nitems = 0;
            (*d).phystupsize = 0;
            (*d).nintervals = 0;
            DedupState(NonNull::new_unchecked(d))
        }
    }

    fn data(&mut self) -> &mut pg_sys::BTDedupStateData {
        // SAFETY: a live state.
        unsafe { &mut *self.0.as_ptr() }
    }

    fn data_ref(&self) -> &pg_sys::BTDedupStateData {
        // SAFETY: a live state.
        unsafe { &*self.0.as_ptr() }
    }

    /// `_bt_dedup_start_pending(state, CopyIndexTuple(itup), InvalidOffsetNumber)`.
    pub fn start_pending(&mut self, itup: IndexTuple) {
        let base = itup.copy();
        // SAFETY: a live state and a palloc'd base it takes over.
        unsafe {
            super::raw::_bt_dedup_start_pending(
                self.0.as_ptr(),
                base.raw(),
                pg_sys::InvalidOffsetNumber,
            )
        }
    }

    /// `_bt_dedup_save_htid(state, itup)`.
    pub fn save_htid(&mut self, itup: IndexTuple) -> bool {
        // SAFETY: a live state with a pending base.
        unsafe { super::raw::_bt_dedup_save_htid(self.0.as_ptr(), itup.raw()) }
    }

    pub fn base(&self) -> IndexTuple {
        IndexTuple::from_raw(self.data_ref().base).expect("a pending base")
    }

    pub fn nitems(&self) -> usize {
        self.data_ref().nitems as usize
    }

    /// `_bt_form_posting(base, htids, nhtids)`: a palloc'd posting list tuple.
    pub fn form_posting(&self) -> IndexTuple {
        let d = self.data_ref();
        // SAFETY: the pending base and its saved TIDs.
        unsafe {
            IndexTuple::from_raw(super::raw::_bt_form_posting(d.base, d.htids, d.nhtids))
                .expect("_bt_form_posting")
        }
    }

    /// The resets `_bt_sort_dedup_finish_pending` makes after adding.
    pub fn finish_pending(&mut self) {
        let d = self.data();
        d.nmaxitems = 0;
        d.nhtids = 0;
        d.nitems = 0;
        d.phystupsize = 0;
    }

    /// `pfree(dstate->base)`.
    pub fn free_base(&self) {
        self.base().free();
    }

    /// `pfree(htids)`, `pfree(dstate)`.
    pub fn free(self) {
        // SAFETY: palloc'd by `new`, given up here.
        unsafe {
            pg_sys::pfree((*self.0.as_ptr()).htids.cast());
            pg_sys::pfree(self.0.as_ptr().cast());
        }
    }
}

/// `smgr_bulk_start_rel(index, MAIN_FORKNUM)`: the new file's bulk writer.
pub struct BulkWriter(NonNull<pg_sys::BulkWriteState>);

/// A `BulkWriteBuffer` (or a page of `alloc`): one page being built, owned
/// until `BulkWriter::write` takes it (or `free`).
#[derive(Clone, Copy)]
pub struct BulkPage(NonNull<pg_sys::PGIOAlignedBlock>);

impl BulkWriter {
    pub fn start(index: IndexRel) -> BulkWriter {
        // SAFETY: an open index.
        let s =
            unsafe { pg_sys::smgr_bulk_start_rel(index.raw(), pg_sys::ForkNumber::MAIN_FORKNUM) };
        BulkWriter(NonNull::new(s).expect("smgr_bulk_start_rel"))
    }

    /// `smgr_bulk_get_buf`.
    pub fn get_buf(&self) -> BulkPage {
        // SAFETY: a live bulk state.
        let b = unsafe { super::raw::smgr_bulk_get_buf(self.0.as_ptr()) };
        BulkPage(NonNull::new(b).expect("smgr_bulk_get_buf"))
    }

    /// `smgr_bulk_write(state, blkno, buf, true)`: takes the buffer.
    pub fn write(&self, blkno: BlockNumber, page: BulkPage) {
        // SAFETY: a buffer get_buf returned, given up here.
        unsafe { super::raw::smgr_bulk_write(self.0.as_ptr(), blkno, page.0.as_ptr(), true) }
    }

    /// `smgr_bulk_finish`.
    pub fn finish(self) {
        // SAFETY: a live bulk state given up here.
        unsafe { pg_sys::smgr_bulk_finish(self.0.as_ptr()) }
    }
}

impl BulkPage {
    /// `palloc_aligned(BLCKSZ, PG_IO_ALIGN_SIZE)`: a page of our own, for
    /// `Smgr::write`; `free` when done.
    pub fn alloc() -> BulkPage {
        // SAFETY: plain call; it raises instead of returning NULL.
        let p = unsafe { pg_sys::palloc_aligned(BLCKSZ, pg_sys::PG_IO_ALIGN_SIZE as usize, 0) };
        BulkPage(NonNull::new(p as *mut pg_sys::PGIOAlignedBlock).expect("palloc_aligned"))
    }

    /// `pfree` of a page from `alloc`.
    pub fn free(self) {
        // SAFETY: palloc'd by `alloc`, given up here.
        unsafe { pg_sys::pfree(self.0.as_ptr().cast()) }
    }

    /// All zero bytes, as a fresh `BulkWriteBuffer`.
    pub fn zero(&mut self) {
        // SAFETY: a BLCKSZ page of ours.
        unsafe { std::ptr::write_bytes(self.0.as_ptr() as *mut u8, 0, BLCKSZ) }
    }

    /// `PageSetChecksum(page, blkno)`.
    pub fn set_checksum_inplace(&mut self, blkno: BlockNumber) {
        // SAFETY: an initialised page.
        unsafe { super::raw::PageSetChecksum(self.page(), blkno) }
    }

    pub fn page(&self) -> pg_sys::Page {
        self.0.as_ptr() as pg_sys::Page
    }

    fn header(&mut self) -> &mut pg_sys::PageHeaderData {
        // SAFETY: a BLCKSZ page.
        unsafe { &mut *(self.page() as pg_sys::PageHeader) }
    }

    fn header_ref(&self) -> &pg_sys::PageHeaderData {
        // SAFETY: a BLCKSZ page.
        unsafe { &*(self.page() as pg_sys::PageHeader) }
    }

    fn opaque(&mut self) -> &mut pg_sys::BTPageOpaqueData {
        // SAFETY: an initialised B-tree page has its special space.
        unsafe {
            &mut *((self.page() as *mut u8).add(self.header_ref().pd_special as usize)
                as *mut pg_sys::BTPageOpaqueData)
        }
    }

    /// `_bt_blnewpage`'s page setup: `_bt_pageinit`, the opaque fields, and
    /// the P_HIKEY line pointer made to appear allocated.
    pub fn init_bt(&mut self, level: u32) {
        // SAFETY: a BLCKSZ page.
        unsafe { super::raw::_bt_pageinit(self.page(), BLCKSZ) };
        let o = self.opaque();
        o.btpo_prev = P_NONE;
        o.btpo_next = P_NONE;
        o.btpo_level = level;
        o.btpo_flags = if level > 0 { 0 } else { BTP_LEAF };
        o.btpo_cycleid = 0;
        self.header().pd_lower += SIZEOF_ITEM_ID_DATA as u16;
    }

    /// `_bt_initmetapage(page, root, level, allequalimage)`.
    pub fn init_meta(&mut self, root: BlockNumber, level: u32, allequalimage: bool) {
        // SAFETY: a BLCKSZ page.
        unsafe { pg_sys::_bt_initmetapage(self.page(), root, level, allequalimage) }
    }

    pub fn set_next(&mut self, next: BlockNumber) {
        self.opaque().btpo_next = next;
    }

    pub fn set_prev(&mut self, prev: BlockNumber) {
        self.opaque().btpo_prev = prev;
    }

    pub fn set_root_flag(&mut self) {
        self.opaque().btpo_flags |= BTP_ROOT;
    }

    /// `PageIndexTupleDelete(page, P_HIKEY)`: the high key off a page that
    /// becomes its level's rightmost.
    pub fn delete_high_key(&mut self) {
        // SAFETY: an initialised page with a high key at P_HIKEY.
        unsafe { pg_sys::PageIndexTupleDelete(self.page(), P_HIKEY) }
    }

    /// `PageGetFreeSpace`.
    pub fn free_space(&self) -> usize {
        // SAFETY: an initialised page.
        unsafe { super::raw::PageGetFreeSpace(self.page()) }
    }

    /// `PageGetMaxOffsetNumber`.
    pub fn max_offset(&self) -> OffsetNumber {
        let lower = self.header_ref().pd_lower as usize;
        if lower <= SIZEOF_PAGE_HEADER_DATA {
            0
        } else {
            ((lower - SIZEOF_PAGE_HEADER_DATA) / SIZEOF_ITEM_ID_DATA) as OffsetNumber
        }
    }

    fn item_id_ptr(&self, off: OffsetNumber) -> *mut pg_sys::ItemIdData {
        // SAFETY: a line pointer within pd_lower (the callers' offsets are allocated ones).
        unsafe { pg_sys::PageGetItemId(self.page(), off) }
    }

    /// The item at `off`, as an index tuple in the page.
    pub fn item(&self, off: OffsetNumber) -> IndexTuple {
        // SAFETY: an allocated line pointer of this page.
        unsafe {
            IndexTuple::from_raw(
                pg_sys::PageGetItem(self.page(), self.item_id_ptr(off)) as pg_sys::IndexTuple
            )
            .expect("an item")
        }
    }

    /// `ItemIdGetLength` of the line pointer at `off`.
    pub fn item_length(&self, off: OffsetNumber) -> usize {
        // SAFETY: an allocated line pointer.
        unsafe { (*self.item_id_ptr(off)).lp_len() as usize }
    }

    /// `*hii = *ii; ItemIdSetUnused(ii); pd_lower -= sizeof(ItemIdData)`: the
    /// last item becomes the high key (`_bt_buildadd`).
    pub fn move_last_to_hikey(&mut self, last_off: OffsetNumber) {
        // SAFETY: allocated line pointers; the moved slot is then unused.
        unsafe {
            let ii = self.item_id_ptr(last_off);
            let hii = self.item_id_ptr(P_HIKEY);
            *hii = *ii;
            (*ii).set_lp_flags(pg_sys::LP_UNUSED);
            (*ii).set_lp_len(0);
        }
        self.header().pd_lower -= SIZEOF_ITEM_ID_DATA as u16;
    }

    /// `_bt_slideleft`: the ItemId array slid back one slot over P_HIKEY.
    pub fn slide_left(&mut self) {
        let maxoff = self.max_offset();
        // SAFETY: allocated line pointers from P_HIKEY to maxoff.
        unsafe {
            let mut previi = self.item_id_ptr(P_HIKEY);
            for off in P_FIRSTKEY..=maxoff {
                let thisii = self.item_id_ptr(off);
                *previi = *thisii;
                previi = thisii;
            }
        }
        self.header().pd_lower -= SIZEOF_ITEM_ID_DATA as u16;
    }

    /// `PageAddItem(page, item, size, off, false, false) != InvalidOffsetNumber`.
    pub fn add_item(&mut self, item: &[u8], off: OffsetNumber) -> bool {
        // SAFETY: an initialised page; `item` is read for its length.
        unsafe {
            super::raw::PageAddItemExtended(self.page(), item.as_ptr().cast(), item.len(), off, 0)
                != pg_sys::InvalidOffsetNumber
        }
    }

    /// `PageAddItem(page, item, size, P_HIKEY, true, false)`: the high key
    /// into the slot `init_bt` reserved, on a page that kept its last item.
    pub fn add_item_at_hikey(&mut self, item: &[u8]) -> bool {
        // SAFETY: an initialised page with the reserved, unused P_HIKEY slot.
        unsafe {
            super::raw::PageAddItemExtended(
                self.page(),
                item.as_ptr().cast(),
                item.len(),
                P_HIKEY,
                pg_sys::PAI_OVERWRITE as i32,
            ) != pg_sys::InvalidOffsetNumber
        }
    }

    /// `PageIndexTupleOverwrite(page, off, itup, size)`.
    pub fn overwrite_item(&mut self, off: OffsetNumber, itup: IndexTuple) -> bool {
        // SAFETY: an allocated line pointer and a live tuple.
        unsafe {
            super::raw::PageIndexTupleOverwrite(self.page(), off, itup.raw().cast(), itup.size())
        }
    }

    /// `_bt_check_third_page(index, heap, needheaptidspace, page, newtup)`.
    pub fn check_third_page(&self, index: IndexRel, heap: &Rel, isleaf: bool, itup: IndexTuple) {
        // SAFETY: open relations, this page, a live tuple.
        unsafe {
            pg_sys::_bt_check_third_page(index.raw(), heap.raw(), isleaf, self.page(), itup.raw())
        }
    }
}

/// The old index file, leaf page by leaf page, read through smgr on its
/// locator after the index got its new relfilenumber (`BTReader`), or the
/// index itself read in its shared buffers, a page pinned and share-locked
/// at a time (`release`).
pub struct OldIndex {
    /// None: the index through shared buffers
    smgr: Option<pg_sys::SMgrRelation>,
    index: IndexRel,
    /// the shared buffer `page` is in, pinned and share-locked
    buffer: Option<pg_sys::Buffer>,
    /// None: nothing (more) to read
    blkno: Option<BlockNumber>,
    offnum: OffsetNumber,
    /// null once `release` let go of the shared buffer
    page: *mut u8,
}

impl OldIndex {
    /// `reader_init`: open the old file and go to its leftmost leaf.  `(reader, has_items)`.
    pub fn open(index: IndexRel, locator: RelFileLocator) -> (OldIndex, bool) {
        Self::open_at(index, locator, |_| false)
    }

    /// Open the old file (the index through shared buffers without
    /// `locator`, nothing read when it is empty) and descend to a leaf: on
    /// every level the last downlink whose separator `take` accepts (the
    /// first, the minus infinity, when none), as `_bt_search` with the
    /// separators that are at or below a key.  `(reader, has_items)`.
    pub fn open_at(
        index: IndexRel,
        locator: impl Into<Option<RelFileLocator>>,
        take: impl Fn(IndexTuple) -> bool,
    ) -> (OldIndex, bool) {
        // SAFETY: the locator of a file that exists until the commit; an
        // aligned page buffer; metapage and tree pages read as nbtree lays them out.
        unsafe {
            let locator: Option<RelFileLocator> = locator.into();
            let smgr = locator.map(|l| pg_sys::smgropen(l, (*index.raw()).rd_backend));
            // the file's pages are read into it; shared buffers' are read where they are
            let page = match smgr {
                Some(_) => pg_sys::palloc_aligned(BLCKSZ, pg_sys::PG_IO_ALIGN_SIZE as usize, 0),
                None => std::ptr::null_mut(),
            } as *mut u8;
            let mut r = OldIndex {
                smgr,
                index,
                buffer: None,
                blkno: None,
                offnum: pg_sys::InvalidOffsetNumber,
                page,
            };
            // an empty index is its metapage alone
            if smgr.is_none() && index_blocks(index) <= 1 {
                return (r, false);
            }
            r.read_page(BTREE_METAPAGE);
            let meta_flags = r.opaque().btpo_flags;
            let metad = &*(r.page.add(SIZEOF_PAGE_HEADER_DATA) as *const pg_sys::BTMetaPageData);
            let name = relation_name(index);
            if meta_flags & BTP_META == 0 || metad.btm_magic != BTREE_MAGIC {
                super::error::raise(
                    pgrx::PgSqlErrorCode::ERRCODE_INDEX_CORRUPTED,
                    format!("index \"{name}\" is not a btree"),
                );
            }
            if metad.btm_version != BTREE_VERSION {
                super::error::raise(
                    pgrx::PgSqlErrorCode::ERRCODE_INDEX_CORRUPTED,
                    format!(
                        "version mismatch in index \"{name}\": file version {}, code version {BTREE_VERSION}",
                        metad.btm_version
                    ),
                );
            }
            if metad.btm_root == P_NONE {
                r.blkno = None; // nothing to read, not the metapage
                return (r, false);
            }
            let mut blkno = metad.btm_fastroot;
            r.read_page(blkno);
            while r.opaque().btpo_flags & BTP_LEAF == 0 {
                let first = r.first_data_key();
                let mut chosen = first;
                // the separators ascend: the first one refused ends the walk
                for off in first + 1..=r.max_offset() {
                    if !take(r.item(off)) {
                        break;
                    }
                    chosen = off;
                }
                blkno = r.item(chosen).downlink();
                loop {
                    r.read_page(blkno);
                    let o = r.opaque();
                    if o.btpo_flags & (BTP_DELETED | BTP_HALF_DEAD) == 0 {
                        break;
                    }
                    if o.btpo_next == P_NONE {
                        r.blkno = None;
                        return (r, false);
                    }
                    blkno = o.btpo_next;
                }
            }
            (r, true)
        }
    }

    unsafe fn read_page(&mut self, blkno: BlockNumber) {
        let main = pg_sys::ForkNumber::MAIN_FORKNUM;
        match self.smgr {
            Some(smgr) => pg_sys::smgrread(smgr, main, blkno, self.page.cast()),
            None => {
                self.release();
                // at every page, no buffer held, as _bt_readnextpage
                pgrx::check_for_interrupts!();
                let buffer = pg_sys::ReadBuffer(self.index.raw(), blkno);
                pg_sys::LockBuffer(buffer, pg_sys::BUFFER_LOCK_SHARE as _);
                self.page = pg_sys::BufferGetPage(buffer).cast();
                self.buffer = Some(buffer);
            }
        }
        self.blkno = Some(blkno);
        self.offnum = pg_sys::InvalidOffsetNumber;
    }

    /// Through shared buffers, the page's buffer unlocked and unpinned: no
    /// page is held between reads, and `read_again` reads it again.
    pub fn release(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            // SAFETY: pinned and share-locked by `read_page`.
            unsafe { pg_sys::UnlockReleaseBuffer(buffer) };
            self.page = std::ptr::null_mut();
        }
    }

    /// The page `release` let go of, read again for `next_item` to go on
    /// where it was.
    pub fn read_again(&mut self) {
        if let Some(blkno) = self.blkno.filter(|_| self.page.is_null()) {
            let offnum = self.offnum;
            // SAFETY: the block `release` let go of.
            unsafe { self.read_page(blkno) };
            self.offnum = offnum;
        }
    }

    fn header(&self) -> &pg_sys::PageHeaderData {
        // SAFETY: a page read into the buffer.
        unsafe { &*(self.page as *const pg_sys::PageHeaderData) }
    }

    fn opaque(&self) -> &pg_sys::BTPageOpaqueData {
        // SAFETY: a B-tree page has its special space.
        unsafe {
            &*(self.page.add(self.header().pd_special as usize) as *const pg_sys::BTPageOpaqueData)
        }
    }

    /// `P_FIRSTDATAKEY(opaque)`.
    fn first_data_key(&self) -> OffsetNumber {
        if self.opaque().btpo_next == P_NONE {
            P_HIKEY
        } else {
            P_FIRSTKEY
        }
    }

    fn max_offset(&self) -> OffsetNumber {
        let lower = self.header().pd_lower as usize;
        if lower <= SIZEOF_PAGE_HEADER_DATA {
            0
        } else {
            ((lower - SIZEOF_PAGE_HEADER_DATA) / SIZEOF_ITEM_ID_DATA) as OffsetNumber
        }
    }

    fn item_id(&self, off: OffsetNumber) -> &pg_sys::ItemIdData {
        // SAFETY: an allocated line pointer of the page in the buffer.
        unsafe { &*pg_sys::PageGetItemId(self.page as pg_sys::Page, off) }
    }

    fn item(&self, off: OffsetNumber) -> IndexTuple {
        // SAFETY: an allocated line pointer.
        unsafe {
            IndexTuple::from_raw(pg_sys::PageGetItem(
                self.page as pg_sys::Page,
                pg_sys::PageGetItemId(self.page as pg_sys::Page, off),
            ) as pg_sys::IndexTuple)
            .expect("an item")
        }
    }

    /// `reader_next`: the next live item of the old index, or `None` at its end.
    pub fn next_item(&mut self) -> Option<IndexTuple> {
        self.blkno?;
        let mut maxoff = self.max_offset();
        loop {
            self.offnum = if self.offnum == pg_sys::InvalidOffsetNumber {
                self.first_data_key()
            } else {
                self.offnum + 1
            };
            if self.offnum <= maxoff {
                if self.item_id(self.offnum).lp_flags() == pg_sys::LP_DEAD {
                    continue;
                }
                return Some(self.item(self.offnum));
            }
            let o = self.opaque();
            if o.btpo_next == P_NONE {
                self.blkno = None;
                return None;
            }
            let next = o.btpo_next;
            // SAFETY: a block of the old file.
            unsafe { self.read_page(next) };
            maxoff = self.max_offset();
        }
    }

    /// `reader_term`.
    pub fn close(mut self) {
        self.release();
        if let Some(smgr) = self.smgr {
            // SAFETY: opened by `open`, given up here.
            unsafe {
                pg_sys::smgrclose(smgr);
                pg_sys::pfree(self.page.cast());
            }
        }
    }
}

/// `heap_is_visible(heap, tid)`: `table_index_fetch_tuple_check` under a dirty snapshot.
pub fn heap_is_visible(heap: &Rel, tid: ItemPointerData) -> bool {
    // SAFETY: a zeroed SnapshotData with SNAPSHOT_DIRTY is InitDirtySnapshot; a TID on the stack.
    unsafe {
        let mut snapshot: pg_sys::SnapshotData = std::mem::zeroed();
        snapshot.snapshot_type = pg_sys::SnapshotType::SNAPSHOT_DIRTY;
        let mut tid = tid;
        pg_sys::table_index_fetch_tuple_check(
            heap.raw(),
            &mut tid,
            &mut snapshot,
            std::ptr::null_mut(),
        )
    }
}

/// The heap row at `tid` in pg_bulkload's duplicate bad-file format, if the
/// line pointer is normal (`remove_duplicate`'s look at the page); then
/// `simple_heap_delete`.  `None` when the row is not there.
pub fn delete_heap_row(heap: &Rel, tid: ItemPointerData) -> Option<String> {
    delete_heap_row_with_record(heap, tid, Tuple::format_bulkload_record)
}

pub(crate) fn delete_heap_row_bytes(heap: &Rel, tid: ItemPointerData) -> Option<Vec<u8>> {
    delete_heap_row_with_record(heap, tid, Tuple::format_bulkload_record_bytes)
}

fn delete_heap_row_with_record<T>(
    heap: &Rel,
    tid: ItemPointerData,
    format_record: impl FnOnce(Tuple, TupDesc) -> T,
) -> Option<T> {
    // SAFETY: a buffer of the heap, locked while the page is read; the tuple
    // text is made while the lock is held and the row deleted after.
    unsafe {
        let buffer = pg_sys::ReadBuffer(heap.raw(), block_number(tid));
        pg_sys::LockBuffer(buffer, pg_sys::BUFFER_LOCK_SHARE as _);
        let page = pg_sys::BufferGetPage(buffer);
        let itemid = pg_sys::PageGetItemId(page, tid.ip_posid);
        let normal = (*itemid).lp_flags() == pg_sys::LP_NORMAL;
        let mut record = None;
        if normal {
            let mut tuple = pg_sys::HeapTupleData {
                t_len: (*itemid).lp_len(),
                t_self: tid,
                t_tableOid: pg_sys::Oid::INVALID,
                t_data: pg_sys::PageGetItem(page, itemid) as pg_sys::HeapTupleHeader,
            };
            let desc = TupDesc::from_raw((*heap.raw()).rd_att);
            record = Some(format_record(Tuple::from_raw(&mut tuple), desc));
        }
        pg_sys::LockBuffer(buffer, pg_sys::BUFFER_LOCK_UNLOCK as _);
        if normal {
            pg_sys::simple_heap_delete(heap.raw(), &tid);
        }
        pg_sys::ReleaseBuffer(buffer);
        record
    }
}
