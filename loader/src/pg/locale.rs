//! The collation sort key of a text key column (notes/T5.md 8): where the
//! column's collation has a trusted strxfrm (ICU), `pg_strnxfrm` makes a
//! byte string whose memcmp order is the collation's order, once per entry,
//! so the sorts and merges compare bytes instead of calling `pg_strcoll` on
//! every comparison (what PostgreSQL's abbreviated keys do for the first 8
//! bytes of an in-memory sort).

use std::os::raw::c_char;

use pgrx::pg_sys;

use super::index::IndexRel;
use super::tuple::{Datum, VarData};

/// Whether key column `attno` (1-based, a collatable one) of `index` is
/// under a C collation (`collate_is_c`: memcmp, as `varstr_cmp`).
pub fn collate_is_c(index: IndexRel, attno: usize) -> bool {
    // SAFETY: an open index; attno is within its key columns.
    unsafe {
        let collid = *(*index.raw()).rd_indcollation.add(attno - 1);
        (*pg_sys::pg_newlocale_from_collation(collid)).collate_is_c
    }
}

/// A key column whose values get a sort key.
pub struct Collator {
    locale: pg_sys::pg_locale_t,
    /// bpchar: trailing blanks do not count (`bcTruelen`)
    bpchar: bool,
}

impl Collator {
    /// Key column `attno` (1-based) of `index` when it is text, varchar or
    /// bpchar under a collation that is not C and has a trusted strxfrm.
    pub fn for_column(index: IndexRel, attno: usize) -> Option<Collator> {
        // SAFETY: an open index; attno is within its key columns.
        unsafe {
            let rel = index.raw();
            let desc = (*rel).rd_att;
            let natts = (*desc).natts as usize;
            let attrs =
                (*desc).compact_attrs.as_ptr().add(natts) as *const pg_sys::FormData_pg_attribute;
            let bpchar = match (*attrs.add(attno - 1)).atttypid {
                pg_sys::TEXTOID | pg_sys::VARCHAROID => false,
                pg_sys::BPCHAROID => true,
                _ => return None,
            };
            let collid = *(*rel).rd_indcollation.add(attno - 1);
            let locale = pg_sys::pg_newlocale_from_collation(collid);
            if (*locale).collate_is_c || !pg_sys::pg_strxfrm_enabled(locale) {
                return None;
            }
            Some(Collator { locale, bpchar })
        }
    }

    /// The sort key of `datum` (a value of the column, not NULL) appended to `out`.
    pub fn sort_key(&self, datum: Datum, out: &mut Vec<u8>) {
        let v = VarData::of(datum);
        let mut data = v.data();
        if self.bpchar {
            while let [rest @ .., b' '] = data {
                data = rest;
            }
        }
        let start = out.len();
        let mut room = 2 * data.len() + 16;
        loop {
            out.resize(start + room, 0);
            // SAFETY: pg_strnxfrm writes within `room` bytes from `start`.
            let n = unsafe {
                pg_sys::pg_strnxfrm(
                    out.as_mut_ptr().add(start) as *mut c_char,
                    room,
                    data.as_ptr() as *const c_char,
                    data.len() as isize,
                    self.locale,
                )
            };
            if n < room {
                out.truncate(start + n);
                break;
            }
            room = n + 1;
        }
    }
}
