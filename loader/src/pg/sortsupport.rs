//! The SortSupport comparator of an index key column, prepared as
//! tuplesort_begin_index_btree prepares it (PrepareSortSupportFromIndexRel
//! with the column's collation, DESC and NULLS FIRST) and applied as
//! sortsupport.h's ApplySortComparator applies it.

use std::cell::UnsafeCell;

use pgrx::pg_sys;

use super::index::IndexRel;
use super::tuple::Datum;

/// `SortSupportData` of one key column.  The comparator may keep state in
/// `ssup_extra`, so the data is interior-mutable.
pub struct SortKey(UnsafeCell<pg_sys::SortSupportData>);

impl SortKey {
    /// Key column `attno` (1-based) of `index`, prepared in the current memory context.
    pub fn for_index_column(index: IndexRel, attno: usize) -> SortKey {
        // SAFETY: an open index; attno is within its key columns, so the
        // collation and option arrays have the entry; the fields
        // PrepareSortSupportFromIndexRel reads are set before the call.
        unsafe {
            let rel = index.raw();
            let mut ssup: pg_sys::SortSupportData = std::mem::zeroed();
            ssup.ssup_cxt = pg_sys::CurrentMemoryContext;
            ssup.ssup_collation = *(*rel).rd_indcollation.add(attno - 1);
            let indoption = *(*rel).rd_indoption.add(attno - 1) as u32;
            ssup.ssup_nulls_first = indoption & pg_sys::INDOPTION_NULLS_FIRST != 0;
            ssup.ssup_attno = attno as pg_sys::AttrNumber;
            pg_sys::PrepareSortSupportFromIndexRel(
                rel,
                indoption & pg_sys::INDOPTION_DESC != 0,
                &mut ssup,
            );
            SortKey(UnsafeCell::new(ssup))
        }
    }

    /// `ApplySortComparator(a, a is NULL, b, b is NULL, ssup)`: negative,
    /// zero or positive in the column's order.
    pub fn compare(&self, a: Option<Datum>, b: Option<Datum>) -> i32 {
        // SAFETY: the comparator of this column's type, given two datums of
        // it and its own SortSupport, which only it writes to.
        unsafe {
            let ssup = self.0.get();
            match (a, b) {
                (None, None) => 0,
                (None, Some(_)) | (Some(_), None) => {
                    // the NULL side sorts first when nulls are first
                    if a.is_none() == (*ssup).ssup_nulls_first {
                        -1
                    } else {
                        1
                    }
                }
                (Some(a), Some(b)) => {
                    let comparator = (*ssup).comparator.expect("a prepared comparator");
                    let c = comparator(a, b, ssup);
                    if (*ssup).ssup_reverse {
                        -c
                    } else {
                        c
                    }
                }
            }
        }
    }

    /// DESC: the comparator's order reversed.
    pub fn reverse(&self) -> bool {
        // SAFETY: a prepared SortSupport, read only.
        unsafe { (*self.0.get()).ssup_reverse }
    }

    /// NULLS FIRST.
    pub fn nulls_first(&self) -> bool {
        // SAFETY: as `reverse`.
        unsafe { (*self.0.get()).ssup_nulls_first }
    }
}
