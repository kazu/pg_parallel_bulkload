//! Index maintenance through the executor: the indexes of a relation, index
//! datums from a tuple, partial-index predicates, and REINDEX.

use std::ptr::NonNull;

use pgrx::pg_sys;

use super::relation::{Oid, Rel};
use super::tuple::{Datum, TupDesc, Tuple};

pub use pg_sys::INDEX_MAX_KEYS;

/// `BTREE_AM_OID`.
pub const BTREE_AM_OID: Oid = pg_sys::BTREE_AM_OID;

/// A relation's open indexes (`ExecOpenIndices`) with the executor state
/// their expressions need.
pub struct OpenIndexes {
    relinfo: NonNull<pg_sys::ResultRelInfo>,
    estate: NonNull<pg_sys::EState>,
}

impl OpenIndexes {
    /// `makeNode(ResultRelInfo)` over `rel` (range table index 1, a dummy as
    /// pg_bulkload's), `ExecOpenIndices(relinfo, false)`, an executor state
    /// that lists the relinfo among its opened result relations.
    pub fn open(rel: &Rel) -> OpenIndexes {
        // SAFETY: palloc0 of the node, tagged as makeNode does; plain executor
        // calls on it.
        unsafe {
            let relinfo = pg_sys::palloc0(std::mem::size_of::<pg_sys::ResultRelInfo>())
                as *mut pg_sys::ResultRelInfo;
            (*relinfo).type_ = pg_sys::NodeTag::T_ResultRelInfo;
            (*relinfo).ri_RangeTableIndex = 1;
            (*relinfo).ri_RelationDesc = rel.raw();
            pg_sys::ExecOpenIndices(relinfo, false);
            let estate = pg_sys::CreateExecutorState();
            (*estate).es_opened_result_relations =
                pg_sys::lappend((*estate).es_opened_result_relations, relinfo.cast());
            OpenIndexes {
                relinfo: NonNull::new_unchecked(relinfo),
                estate: NonNull::new_unchecked(estate),
            }
        }
    }

    fn relinfo(&self) -> &pg_sys::ResultRelInfo {
        // SAFETY: made by `open`.
        unsafe { &*self.relinfo.as_ptr() }
    }

    /// `ri_NumIndices`.
    pub fn count(&self) -> usize {
        self.relinfo().ri_NumIndices as usize
    }

    /// The `i`th index relation, or `None` once `take_index` took it.
    pub fn index(&self, i: usize) -> Option<IndexRel> {
        assert!(i < self.count());
        // SAFETY: an array of ri_NumIndices relations.
        let p = unsafe { *self.relinfo().ri_IndexRelationDescs.add(i) };
        NonNull::new(p).map(IndexRel)
    }

    /// The open index `oid`.
    pub fn find(&self, oid: Oid) -> IndexRel {
        (0..self.count())
            .filter_map(|i| self.index(i))
            .find(|x| x.oid() == oid)
            .expect("an open index")
    }

    /// `index_close(index, NoLock)` and forget it (reindex_index needs the
    /// index closed, as pg_bulkload's IndexSpoolEnd).
    pub fn close_index(&mut self, i: usize) {
        assert!(i < self.count());
        // SAFETY: as `index`; the slot is cleared so ExecCloseIndices skips it.
        unsafe {
            let slot = self.relinfo().ri_IndexRelationDescs.add(i);
            if !(*slot).is_null() {
                pg_sys::index_close(*slot, pg_sys::NoLock as pg_sys::LOCKMODE);
                *slot = std::ptr::null_mut();
            }
        }
    }

    /// `IndexInfo` of the `i`th index: ready for inserts, and the predicate.
    pub fn info(&self, i: usize) -> IndexInfo {
        assert!(i < self.count());
        // SAFETY: an array of ri_NumIndices infos.
        IndexInfo(unsafe { NonNull::new_unchecked(*self.relinfo().ri_IndexRelationInfo.add(i)) })
    }

    /// A slot over the relation's descriptor, to hold the tuple the index
    /// datums are formed from.
    pub fn make_slot(&self, desc: TupDesc) -> Slot {
        // SAFETY: plain call.
        let p = unsafe { pg_sys::MakeSingleTupleTableSlot(desc.raw(), &pg_sys::TTSOpsHeapTuple) };
        Slot(NonNull::new(p).expect("MakeSingleTupleTableSlot returned NULL"))
    }

    /// `ExecStoreHeapTuple(tuple, slot, false)` and make it the scan tuple of
    /// the per-tuple expression context.  Inlined into each spool of a row
    /// however the code is cut into units.
    #[inline(always)]
    pub fn store(&self, slot: &Slot, tuple: Tuple) {
        // SAFETY: a slot of ours and a live tuple; the executor state is ours.
        unsafe {
            super::raw::ExecStoreHeapTuple(tuple.raw(), slot.0.as_ptr(), false);
            (*self.per_tuple_econtext()).ecxt_scantuple = slot.0.as_ptr();
        }
    }

    /// `GetPerTupleExprContext(estate)`.
    #[inline]
    unsafe fn per_tuple_econtext(&self) -> *mut pg_sys::ExprContext {
        let estate = self.estate.as_ptr();
        if (*estate).es_per_tuple_exprcontext.is_null() {
            pg_sys::MakePerTupleExprContext(estate)
        } else {
            (*estate).es_per_tuple_exprcontext
        }
    }

    /// Whether the partial index's predicate holds for the stored tuple
    /// (`ExecPrepareQual` once, then `ExecQual`); `true` for a full index.
    /// Inlined as `store` is.
    #[inline(always)]
    pub fn predicate_holds(&self, info: &IndexInfo) -> bool {
        // SAFETY: the info is one of this relinfo's; the expression state is
        // kept in it as pg_bulkload does; ExecQual's inline body follows.
        unsafe {
            let info = &mut *info.0.as_ptr();
            if info.ii_Predicate.is_null() {
                return true;
            }
            if info.ii_PredicateState.is_null() {
                info.ii_PredicateState =
                    pg_sys::ExecPrepareQual(info.ii_Predicate, self.estate.as_ptr());
            }
            let state = info.ii_PredicateState;
            let econtext = self.per_tuple_econtext();
            let old = pg_sys::MemoryContextSwitchTo((*econtext).ecxt_per_tuple_memory);
            let mut isnull = false;
            let ret =
                (*state).evalfunc.expect("an expression evaluator")(state, econtext, &mut isnull);
            pg_sys::MemoryContextSwitchTo(old);
            !isnull && ret.value() != 0
        }
    }

    /// `FormIndexDatum(info, slot, estate, values, isnull)`.
    #[inline]
    pub fn form_index_datum(
        &self,
        info: &IndexInfo,
        slot: &Slot,
        values: &mut [Datum; INDEX_MAX_KEYS as usize],
        isnull: &mut [bool; INDEX_MAX_KEYS as usize],
    ) {
        // SAFETY: arrays of INDEX_MAX_KEYS, as FormIndexDatum expects.
        unsafe {
            super::raw::FormIndexDatum(
                info.0.as_ptr(),
                slot.0.as_ptr(),
                self.estate.as_ptr(),
                values.as_mut_ptr(),
                isnull.as_mut_ptr(),
            )
        }
    }

    /// `ResetPerTupleExprContext(estate)`.
    #[inline]
    pub fn reset_per_tuple(&self) {
        // SAFETY: the executor state is ours.
        unsafe {
            let estate = self.estate.as_ptr();
            if !(*estate).es_per_tuple_exprcontext.is_null() {
                super::raw::MemoryContextReset(
                    (*(*estate).es_per_tuple_exprcontext).ecxt_per_tuple_memory,
                );
            }
        }
    }

    /// `ExecCloseIndices` and `FreeExecutorState`.
    pub fn close(self) {
        // SAFETY: made by `open`, given up here.
        unsafe {
            pg_sys::ExecCloseIndices(self.relinfo.as_ptr());
            pg_sys::FreeExecutorState(self.estate.as_ptr());
        }
    }

    /// `FreeExecutorState` alone, after every index was closed one by one.
    pub fn free_state(self) {
        // SAFETY: made by `open`, given up here.
        unsafe { pg_sys::FreeExecutorState(self.estate.as_ptr()) }
    }
}

/// An index relation ExecOpenIndices opened.
#[derive(Clone, Copy)]
pub struct IndexRel(NonNull<pg_sys::RelationData>);

impl IndexRel {
    fn data(&self) -> &pg_sys::RelationData {
        // SAFETY: an open relation.
        unsafe { &*self.0.as_ptr() }
    }

    fn form(&self) -> &pg_sys::FormData_pg_index {
        // SAFETY: an index relation has its pg_index row.
        unsafe { &*self.data().rd_index }
    }

    pub fn oid(&self) -> Oid {
        self.data().rd_id
    }

    /// `rd_index->indisvalid`.
    pub fn is_valid(&self) -> bool {
        self.form().indisvalid
    }

    /// `rd_rel->relam == BTREE_AM_OID`.
    pub fn is_btree(&self) -> bool {
        // SAFETY: an open relation has its pg_class row.
        unsafe { (*self.data().rd_rel).relam == BTREE_AM_OID }
    }

    pub fn is_unique(&self) -> bool {
        self.form().indisunique
    }

    pub fn nulls_not_distinct(&self) -> bool {
        self.form().indnullsnotdistinct
    }

    /// `indnatts > indnkeyatts`: INCLUDE columns after the key columns.
    pub fn has_include_columns(&self) -> bool {
        self.form().indnatts > self.form().indnkeyatts
    }

    /// `rd_rel->relpersistence`.
    pub fn persistence(&self) -> u8 {
        // SAFETY: as `is_btree`.
        unsafe { (*self.data().rd_rel).relpersistence as u8 }
    }

    /// `rel->rd_locator`.
    pub fn locator(&self) -> pg_sys::RelFileLocator {
        self.data().rd_locator
    }

    /// `index_getprocid(rel, attno, BTORDER_PROC)`: the B-tree comparison
    /// function of key column `attno` (1-based).
    pub fn order_proc(&self, attno: usize) -> Oid {
        // SAFETY: an open B-tree index; attno is one of its key columns.
        unsafe {
            pg_sys::index_getprocid(
                self.raw(),
                attno as pg_sys::AttrNumber,
                pg_sys::BTORDER_PROC as u16,
            )
        }
    }

    pub fn raw(&self) -> pg_sys::Relation {
        self.0.as_ptr()
    }
}

/// `IndexInfo` of an open index.
#[derive(Clone, Copy)]
pub struct IndexInfo(NonNull<pg_sys::IndexInfo>);

impl IndexInfo {
    /// The index evaluates an expression or a partial-index predicate.
    pub fn evaluates_row_expression(&self) -> bool {
        // SAFETY: ExecOpenIndices built this IndexInfo for the open index.
        let info = unsafe { self.0.as_ref() };
        !info.ii_Expressions.is_null() || !info.ii_Predicate.is_null()
    }

    /// `ii_ReadyForInserts`.
    pub fn ready_for_inserts(&self) -> bool {
        // SAFETY: an info ExecOpenIndices built.
        unsafe { (*self.0.as_ptr()).ii_ReadyForInserts }
    }
}

/// A `TupleTableSlot` of ours.
pub struct Slot(NonNull<pg_sys::TupleTableSlot>);

impl Slot {
    /// `slot_getsomeattrs(slot, upto)`, then its `tts_values` that far: the
    /// stored tuple's attributes before `upto` (not past its natts), which
    /// the next reads of the slot see.
    pub fn values(&mut self, upto: usize) -> &mut [Datum] {
        // SAFETY: a slot of ours holding a stored tuple: slot_getsomeattrs_int
        // fills tts_values up to `upto`, within its descriptor's natts.
        unsafe {
            let slot = self.0.as_ptr();
            assert!(upto <= (*(*slot).tts_tupleDescriptor).natts as usize);
            if i32::from((*slot).tts_nvalid) < upto as i32 {
                super::raw::slot_getsomeattrs_int(slot, upto as i32);
            }
            std::slice::from_raw_parts_mut((*slot).tts_values, upto)
        }
    }

    /// `ExecDropSingleTupleTableSlot`.
    pub fn drop(self) {
        // SAFETY: made by make_slot, given up here.
        unsafe { pg_sys::ExecDropSingleTupleTableSlot(self.0.as_ptr()) }
    }
}

/// `BuildIndexValueDescription(index, values, isnull)`: the "(col)=(val)"
/// text of an entry's key columns for an error message; "" when the user
/// may not see the values.
pub fn value_description(index: IndexRel, values: &[Datum], isnull: &[bool]) -> String {
    // SAFETY: arrays of the index's attributes; the palloc'd text is copied.
    unsafe {
        let p = pg_sys::BuildIndexValueDescription(index.raw(), values.as_ptr(), isnull.as_ptr());
        if p.is_null() {
            return String::new();
        }
        let s = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
        pg_sys::pfree(p.cast());
        s
    }
}

/// `RelationGetDescr(index)`.
pub fn descr_raw(index: IndexRel) -> pg_sys::TupleDesc {
    // SAFETY: an open relation.
    unsafe { (*index.raw()).rd_att }
}

/// `reindex_index(NULL, indexOid, false, persistence, &params)` with default params.
pub fn reindex_index(index: Oid, persistence: u8) {
    let params = pg_sys::ReindexParams {
        options: 0,
        tablespaceOid: Oid::INVALID,
    };
    // SAFETY: plain call; the index is closed (as reindex_index requires).
    unsafe {
        pg_sys::reindex_index(
            std::ptr::null_mut(),
            index,
            false,
            persistence as i8,
            &params,
        )
    }
}

/// `CommandCounterIncrement()`.
pub fn command_counter_increment() {
    // SAFETY: plain call.
    unsafe { pg_sys::CommandCounterIncrement() }
}

/// `list_length(RelationGetIndexList(rel))`.
pub fn index_count(rel: &Rel) -> usize {
    // SAFETY: plain calls; the list is freed.
    unsafe {
        let list = pg_sys::RelationGetIndexList(rel.raw());
        let n = if list.is_null() {
            0
        } else {
            (*list).length as usize
        };
        pg_sys::list_free(list);
        n
    }
}
