//! The one comparison of B-tree entries (notes/T5.md 8): the index's key
//! columns through the index's own SortSupport comparators, in the index's
//! order (DESC, NULLS FIRST), then the heap TID, as tuplesort's
//! comparetup_index_btree orders them.  The sort buffers, the range
//! boundaries, the merges and the unique check all compare through it.
//! A text column under a collation with a trusted strxfrm (ICU) carries a
//! sort key beside the entry (`Keyed`): two such keys compare by bytes, and
//! only equal keys go to the comparator (which decides the deterministic
//! tie by strcmp, or equality for a nondeterministic collation).
//! An index whose every key column has a memcomparable form
//! (`ppbl_ring::memkey`: the column's comparison function is one it
//! reproduces) carries instead its memcomparable key and TID as the sort
//! keys, and entries with them compare and test equal by those bytes, never
//! through the comparators.

use std::cmp::Ordering;

use ppbl_ring::memkey::{self, Kind, Value};

use crate::pg::btree::{self, IndexRel, IndexTuple, ItemPointerData};
use crate::pg::index;
use crate::pg::locale::{self, Collator};
use crate::pg::memory::Blocks;
use crate::pg::sortsupport::SortKey;
use crate::pg::tuple::{self, Datum, TupDesc, VarData};

pub struct KeyCompare {
    keys: Vec<SortKey>,
    /// per key column: its collator when the column carries a sort key
    collators: Vec<Option<Collator>>,
    /// every key column's memcomparable form, or why one has none: with
    /// them an entry's sort keys are its memcomparable key and TID, and
    /// entries with them compare by those bytes alone
    mem: Result<Vec<memkey::Column>, String>,
    /// with them: the bound of an entry's other columns and its TID, and
    /// its varlena columns, whose bounds go by their values
    mem_bound: usize,
    mem_varlena: Vec<usize>,
    desc: TupDesc,
}

/// An entry with its sort keys: empty when the index has none, or the entry
/// came from somewhere without them (the old index, a pivot).
#[derive(Clone, Copy)]
pub struct Keyed<'k> {
    pub tuple: IndexTuple,
    pub keys: &'k [u8],
}

impl Keyed<'_> {
    pub fn bare(tuple: IndexTuple) -> Keyed<'static> {
        Keyed { tuple, keys: &[] }
    }
}

/// The first column's sort key in a sort key blob (`u32` length, bytes) and the rest.
fn take_key(blob: &[u8]) -> (&[u8], &[u8]) {
    let len = u32::from_ne_bytes(blob[..4].try_into().expect("a length")) as usize;
    blob[4..].split_at(len)
}

impl KeyCompare {
    /// The comparators of the index's key columns (INCLUDE columns take no part).
    pub fn new(index: IndexRel) -> KeyCompare {
        let nkeys = btree::key_attributes(index);
        let keys: Vec<SortKey> = (1..=nkeys)
            .map(|attno| SortKey::for_index_column(index, attno))
            .collect();
        let mem = memkey_columns(index, &keys);
        let cols = mem.as_deref().unwrap_or_default();
        let (varlena, fixed): (Vec<_>, Vec<_>) =
            (0..cols.len()).partition(|&i| cols[i].kind.is_varlena());
        KeyCompare {
            mem_bound: memkey::TID_LEN
                + fixed
                    .iter()
                    .map(|&i| memkey::column_bound(cols[i].kind, 0))
                    .sum::<usize>(),
            mem_varlena: varlena,
            mem,
            keys,
            collators: (1..=nkeys)
                .map(|attno| Collator::for_column(index, attno))
                .collect(),
            desc: TupDesc::from_raw(index::descr_raw(index)),
        }
    }

    /// `new` as for an index without memcomparable keys: the comparators
    /// alone, the sort benchmark's PostgreSQL side (sort_bench.rs).
    #[cfg(feature = "probe")]
    pub fn comparators_only(index: IndexRel) -> KeyCompare {
        KeyCompare {
            mem: Err("the comparators only".to_string()),
            ..KeyCompare::new(index)
        }
    }

    /// Whether the index's entries carry sort keys (in the sort buffers and the runs).
    pub fn has_sort_keys(&self) -> bool {
        self.mem.is_ok() || self.collators.iter().any(|c| c.is_some())
    }

    /// Why the entries' sort keys are not memcomparable keys: the first key
    /// column without a memcomparable form (`None`: they are).
    pub fn memkey_unavailable(&self) -> Option<&str> {
        self.mem.as_ref().err().map(String::as_str)
    }

    /// The index's memcomparable key columns; its keys must be memcomparable.
    fn mem_columns(&self) -> &[memkey::Column] {
        self.mem.as_deref().expect("memcomparable keys")
    }

    /// `memkey` of an index tuple's key columns into `out`, with its heap
    /// TID when `with_tid`: an old index's entry, a pivot.
    pub fn memkey_of(&self, t: IndexTuple, with_tid: bool, out: &mut Vec<u8>) {
        out.clear();
        let mut hasnull = false;
        for (i, col) in self.mem_columns().iter().enumerate() {
            let d = t.attr(i + 1, self.desc);
            hasnull |= d.is_none();
            let at = out.len();
            // a plain varlena's data read once, for its bound and its bytes
            let plain = d
                .filter(|_| col.kind.is_varlena())
                .and_then(tuple::var_bytes);
            let bound = match plain {
                Some(data) => memkey::column_bound(col.kind, data.len()),
                None => value_bound(col, d),
            };
            out.resize(at + bound, 0);
            let len = match plain {
                Some(data) => write_data(col, data, &mut out[at..]),
                None => write_value(col, d, &mut out[at..]),
            };
            out.truncate(at + len);
        }
        if with_tid {
            out.extend_from_slice(&tid_bytes(t.heap_tid(), hasnull));
        }
    }

    /// The sort keys of the entry of `values` with `tid`, in `blocks`: its
    /// memcomparable key and TID, its collated columns' sort keys (made in
    /// `scratch` first), or none.
    pub fn entry_keys(
        &self,
        values: &[Datum],
        isnull: &[bool],
        tid: ItemPointerData,
        blocks: &mut Blocks,
        scratch: &mut Vec<u8>,
    ) -> &'static [u8] {
        if self.mem.is_ok() {
            let cols = self.mem_columns();
            let (values, isnull) = (&values[..cols.len()], &isnull[..cols.len()]);
            if self.mem_varlena.is_empty() {
                return blocks.write(self.mem_bound, |out| {
                    let (mut at, mut hasnull) = (0, false);
                    for ((col, &v), &null) in cols.iter().zip(values).zip(isnull) {
                        hasnull |= null;
                        at += write_value(col, (!null).then_some(v), &mut out[at..]);
                    }
                    out[at..at + memkey::TID_LEN].copy_from_slice(&tid_bytes(tid, hasnull));
                    at + memkey::TID_LEN
                });
            }
            // the first varlena column's data where it lies (when it is not
            // NULL, compressed or external), read once for the bound and the
            // bytes; the others are read again for theirs
            let mut first = None;
            let mut bound = self.mem_bound;
            for (j, &i) in self.mem_varlena.iter().enumerate() {
                let len = if isnull[i] {
                    0
                } else if let Some(b) = tuple::var_bytes(values[i]) {
                    if j == 0 {
                        first = Some(b);
                    }
                    b.len()
                } else {
                    tuple::var_data_len(values[i])
                };
                bound += memkey::column_bound(cols[i].kind, len);
            }
            let first_varlena = self.mem_varlena[0];
            blocks.write(bound, |out| {
                let (mut at, mut hasnull) = (0, false);
                for (i, ((col, &v), &null)) in cols.iter().zip(values).zip(isnull).enumerate() {
                    hasnull |= null;
                    let out = &mut out[at..];
                    at += match first {
                        Some(data) if i == first_varlena => write_data(col, data, out),
                        _ => write_value(col, (!null).then_some(v), out),
                    };
                }
                out[at..at + memkey::TID_LEN].copy_from_slice(&tid_bytes(tid, hasnull));
                at + memkey::TID_LEN
            })
        } else if self.has_sort_keys() {
            self.sort_keys(values, isnull, scratch);
            blocks.copy_bytes(scratch)
        } else {
            &[]
        }
    }

    /// The sort key blob of an entry's `values` into `out`: for every
    /// collated column its length and key (a NULL's length is 0).
    fn sort_keys(&self, values: &[Datum], isnull: &[bool], out: &mut Vec<u8>) {
        out.clear();
        for (i, c) in self.collators.iter().enumerate() {
            let Some(c) = c else { continue };
            let at = out.len();
            out.extend_from_slice(&0u32.to_ne_bytes());
            if !isnull[i] {
                c.sort_key(values[i], out);
            }
            let len = (out.len() - at - 4) as u32;
            out[at..at + 4].copy_from_slice(&len.to_ne_bytes());
        }
    }

    /// The key columns `first..end` (0-based): a collated column by its
    /// sort keys when both entries carry them, else (and on equal keys)
    /// through the comparator.
    fn compare_cols(&self, first: usize, end: usize, a: Keyed, b: Keyed) -> Ordering {
        let keyed = !a.keys.is_empty() && !b.keys.is_empty();
        let (mut ka, mut kb) = (a.keys, b.keys);
        for (i, key) in self.keys.iter().enumerate().take(end) {
            let mut by_key = None;
            if keyed && self.collators[i].is_some() {
                let (sa, rest_a) = take_key(ka);
                let (sb, rest_b) = take_key(kb);
                (ka, kb) = (rest_a, rest_b);
                by_key = Some((sa, sb));
            }
            if i < first {
                continue;
            }
            let (va, vb) = (
                a.tuple.attr(i + 1, self.desc),
                b.tuple.attr(i + 1, self.desc),
            );
            if let (Some((sa, sb)), Some(_), Some(_)) = (by_key, va, vb) {
                let c = sa.cmp(sb);
                if c != Ordering::Equal {
                    return if key.reverse() { c.reverse() } else { c };
                }
            }
            let c = key.compare(va, vb);
            if c != 0 {
                return c.cmp(&0);
            }
        }
        Ordering::Equal
    }

    /// The key columns alone.
    pub fn compare_keys(&self, a: IndexTuple, b: IndexTuple) -> Ordering {
        self.compare_cols(0, self.keys.len(), Keyed::bare(a), Keyed::bare(b))
    }

    /// The key columns, then the heap TID: a total order over the entries,
    /// through the comparators.
    pub fn compare(&self, a: IndexTuple, b: IndexTuple) -> Ordering {
        self.compare_through(Keyed::bare(a), Keyed::bare(b))
    }

    /// `compare` over entries with their sort keys: memcomparable keys,
    /// which every entry then carries, by their bytes alone.
    pub fn compare_keyed(&self, a: Keyed, b: Keyed) -> Ordering {
        if self.mem.is_ok() {
            debug_assert!(
                !a.keys.is_empty() && !b.keys.is_empty(),
                "memcomparable keys"
            );
            return a.keys.cmp(b.keys);
        }
        self.compare_through(a, b)
    }

    fn compare_through(&self, a: Keyed, b: Keyed) -> Ordering {
        // an old index's entry may be a posting list: its first heap TID, as nbtree orders it
        self.compare_cols(0, self.keys.len(), a, b)
            .then_with(|| btree::compare_tids(a.tuple.heap_tid(), b.tuple.heap_tid()).cmp(&0))
    }

    /// Whether the separator `sep` of an old index's internal page is at or
    /// below `key` (a sampled pivot: every key column, no heap TID), as
    /// `_bt_compare` reads a truncated pivot: its missing columns and a
    /// missing heap TID are minus infinity.
    pub fn separator_at_or_below(&self, sep: IndexTuple, key: IndexTuple) -> bool {
        let natts = sep.key_natts(self.keys.len());
        match self.compare_cols(0, natts, Keyed::bare(sep), Keyed::bare(key)) {
            Ordering::Less => true,
            Ordering::Equal => natts < self.keys.len() || !sep.pivot_heap_tid(),
            Ordering::Greater => false,
        }
    }

    /// A sort buffer's entry of `tuple` with its sort keys: the first key
    /// column pulled out (the first 8 bytes of its sort key when it has
    /// one, as PostgreSQL's abbreviated key), or its memcomparable key's
    /// first 8 value bytes (`memkey::key_prefix`).
    pub fn entry(&self, tuple: IndexTuple, keys: &'static [u8]) -> Entry {
        let none = Datum::from(0usize);
        let datum1 = if self.mem.is_ok() {
            Datum::from(memkey::key_prefix(keys) as usize)
        } else if self.collators[0].is_some() && !keys.is_empty() {
            tuple.attr(1, self.desc).map_or(none, |_| {
                Datum::from(memkey::prefix(take_key(keys).0) as usize)
            })
        } else {
            tuple.attr(1, self.desc).unwrap_or(none)
        };
        Entry {
            datum1,
            tuple,
            keys,
        }
    }

    /// `compare` over entries: the first column from the entries themselves.
    pub fn compare_entries(&self, a: &Entry, b: &Entry) -> Ordering {
        if self.mem.is_ok() {
            return compare_memkeys(a, b);
        }
        let key = &self.keys[0];
        let abbreviated = self.collators[0].is_some() && !a.keys.is_empty();
        let (da, db) = (a.first(self.desc), b.first(self.desc));
        let c = if abbreviated {
            match (da, db) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) | (Some(_), None) => {
                    if da.is_none() == key.nulls_first() {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    }
                }
                (Some(x), Some(y)) => {
                    let c = x.value().cmp(&y.value());
                    if key.reverse() {
                        c.reverse()
                    } else {
                        c
                    }
                }
            }
        } else {
            key.compare(da, db).cmp(&0)
        };
        if c != Ordering::Equal {
            return c;
        }
        // equal abbreviations say nothing: the first column again, in full
        let first = if abbreviated { 0 } else { 1 };
        self.compare_cols(first, self.keys.len(), a.keyed(), b.keyed())
            .then_with(|| btree::compare_tids(a.tuple.tid(), b.tuple.tid()).cmp(&0))
    }

    /// Equal in every key column: `Some(whether a NULL took part)`, else `None`.
    pub fn equal_keys(&self, a: IndexTuple, b: IndexTuple) -> Option<bool> {
        self.equal_through(Keyed::bare(a), Keyed::bare(b))
    }

    /// `equal_keys` over entries with their sort keys: different keys say
    /// "not equal" without the comparator; memcomparable keys, which every
    /// entry then carries, say both, without their TIDs.
    pub fn equal_keyed(&self, a: Keyed, b: Keyed) -> Option<bool> {
        if self.mem.is_ok() {
            debug_assert!(
                !a.keys.is_empty() && !b.keys.is_empty(),
                "memcomparable keys"
            );
            fn key(entry: &[u8]) -> &[u8] {
                &entry[..entry.len() - memkey::TID_LEN]
            }
            return (key(a.keys) == key(b.keys)).then(|| memkey::has_null(a.keys));
        }
        self.equal_through(a, b)
    }

    fn equal_through(&self, a: Keyed, b: Keyed) -> Option<bool> {
        if !a.keys.is_empty() && !b.keys.is_empty() && a.keys != b.keys {
            return None;
        }
        let mut hasnull = false;
        for (i, key) in self.keys.iter().enumerate() {
            let (va, vb) = (
                a.tuple.attr(i + 1, self.desc),
                b.tuple.attr(i + 1, self.desc),
            );
            if key.compare(va, vb) != 0 {
                return None;
            }
            hasnull |= va.is_none();
        }
        Some(hasnull)
    }
}

/// The memcomparable form of each key column of `index` (its comparison
/// function, and its place in the order as `keys` hold it), or why one
/// has none.
fn memkey_columns(index: IndexRel, keys: &[SortKey]) -> Result<Vec<memkey::Column>, String> {
    let column = |(i, key): (usize, &SortKey)| {
        let attno = i + 1;
        let proc = index.order_proc(attno).to_u32();
        let kind = memkey::kind_of(proc, || locale::collate_is_c(index, attno))
            .map_err(|why| format!("key column {attno}: {why}"))?;
        Ok(memkey::Column {
            kind,
            desc: key.reverse(),
            nulls_first: key.nulls_first(),
        })
    };
    keys.iter().enumerate().map(column).collect()
}

/// Column `col` of the value `d` (`None`: NULL) into the front of `out`,
/// which holds its `value_bound`: its length.  Each kind calls the
/// encoder with its own `Value`, so the encoder's branch on it folds away;
/// a varlena is detoasted while it is written.
#[inline(always)]
fn write_value(col: &memkey::Column, d: Option<Datum>, out: &mut [u8]) -> usize {
    let Some(d) = d else {
        return memkey::write_column(col, Value::Null, out);
    };
    let x = d.value();
    match col.kind {
        Kind::Int2 => memkey::write_column(col, Value::Int(x as i16 as i64), out),
        Kind::Int4 => memkey::write_column(col, Value::Int(x as i32 as i64), out),
        Kind::Int8 => memkey::write_column(col, Value::Int(x as i64), out),
        Kind::Float4 => memkey::write_column(col, Value::Float4(f32::from_bits(x as u32)), out),
        Kind::Float8 => memkey::write_column(col, Value::Float8(f64::from_bits(x as u64)), out),
        Kind::Bool => memkey::write_column(col, Value::Bool(x != 0), out),
        Kind::Uuid => memkey::write_column(col, Value::Uuid(tuple::uuid_bytes(d)), out),
        Kind::Bytes | Kind::Numeric => write_varlena(col, d, out),
    }
}

/// `write_value` of a varlena, apart so that the fixed-width columns'
/// entries keep a small frame.
#[inline(never)]
fn write_varlena(col: &memkey::Column, d: Datum, out: &mut [u8]) -> usize {
    let held;
    let data = match tuple::var_bytes(d) {
        Some(data) => data,
        None => {
            held = VarData::of(d);
            held.data()
        }
    };
    write_data(col, data, out)
}

/// Varlena column `col` of the data `data` (detoasted) into the front of
/// `out`, as `write_value`.
#[inline(always)]
fn write_data(col: &memkey::Column, data: &[u8], out: &mut [u8]) -> usize {
    match col.kind {
        Kind::Bytes => memkey::write_column(col, Value::Bytes(data), out),
        _ => memkey::write_column(col, Value::Numeric(data), out),
    }
}

/// `memkey::column_bound` of column `col` of the value `d`.
#[inline]
fn value_bound(col: &memkey::Column, d: Option<Datum>) -> usize {
    let len = d
        .filter(|_| col.kind.is_varlena())
        .map_or(0, tuple::var_data_len);
    memkey::column_bound(col.kind, len)
}

/// `memkey::tid_bytes` of an entry's heap TID.
fn tid_bytes(t: ItemPointerData, hasnull: bool) -> [u8; memkey::TID_LEN] {
    memkey::tid_bytes(btree::block_number(t), t.ip_posid, hasnull)
}

/// `KeyCompare::compare_entries` of memcomparable entries: the keys'
/// `memkey::key_prefix` (`datum1`), then the keys with their TIDs.
pub fn compare_memkeys(a: &Entry, b: &Entry) -> Ordering {
    a.datum1
        .value()
        .cmp(&b.datum1.value())
        .then_with(|| a.keys.cmp(b.keys))
}

/// An entry of a sort buffer, as tuplesort's SortTuple: the first key column
/// beside the tuple, so most comparisons touch no tuple.  32 bytes: `datum1`
/// is the column's value (its abbreviation or memcomparable prefix) and 0 when
/// the column is NULL, which `first` tells from a zero value by the tuple.
#[derive(Clone, Copy)]
pub struct Entry {
    pub datum1: Datum,
    pub tuple: IndexTuple,
    /// the sort keys (empty when the index has none)
    pub keys: &'static [u8],
}

const _: () = assert!(std::mem::size_of::<Entry>() == 32);

impl Entry {
    /// The first key column as `attr` gives it: `None` for NULL.  The tuple is
    /// read only when `datum1` is 0 (a zero value or NULL).
    pub fn first(&self, desc: TupDesc) -> Option<Datum> {
        if self.datum1.value() != 0 {
            Some(self.datum1)
        } else {
            self.tuple.attr(1, desc).map(|_| self.datum1)
        }
    }

    pub fn keyed(&self) -> Keyed<'static> {
        Keyed {
            tuple: self.tuple,
            keys: self.keys,
        }
    }
}
