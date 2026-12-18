//! A process's sort buffer of one B-tree index (notes/T5.md 4).  The
//! entries are formed into a bump context and listed with their first key
//! column; at the input run boundary (or `limit` bytes without `reserve_run`),
//! or at the end, they are sorted
//! with `KeyCompare`, cut at the index's range pivots and written as run
//! files, one a range (empty ranges write none; runs.rs).  A
//! unique index enforced during the sort (DUPLICATE_ERRORS = 0) is checked
//! here for equal keys inside the buffer, as tuplesort's enforceUnique;
//! equal keys across buffers or processes are found by the merge (runs.rs).
//! A TOAST index's entries come in key order and are not sorted (`skip_sort`).

use std::cmp::Ordering;
use std::mem::size_of;
use std::time::Instant;

use ppbl_ring::run::follows;

use crate::keycmp::{compare_memkeys, Entry, KeyCompare, Keyed};
use crate::pg::btree::{IndexRel, IndexTuple};
use crate::pg::index;
use crate::pg::memory::{Blocks, Context};
use crate::pg::page::maxalign;
use crate::pg::prng::Prng;
use crate::pg::tuple::{Datum, ItemPointerData, TupDesc};
use crate::runs::{RunWriter, Unique};
use crate::sample::Pivots;
use crate::shm;

pub struct SortBuf {
    index_no: usize,
    desc: TupDesc,
    cmp: KeyCompare,
    unique: Option<Unique>,
    /// the context the buffer was made in: the pivots live there
    owner: Context,
    /// the entries' tuples, reset at every flush
    cx: Context,
    /// the entries' sort keys, in blocks of `owner` kept across the flushes
    blocks: Blocks,
    entries: Vec<Entry>,
    /// an entry's sort keys as they are made, before their copy in `cx`
    scratch: Vec<u8>,
    /// tuples and entries held, against `limit`
    bytes: usize,
    limit: usize,
    /// read when the buffer first fills
    pivots: Option<Vec<IndexTuple>>,
    /// the pivots' memcomparable keys, when the entries have them
    pivot_keys: Vec<Vec<u8>>,
    /// the entries come in key order (`skip_sort`)
    presorted: bool,
    /// the last entry of the run written last, against the next run's first:
    /// its image (8-byte aligned; empty before the first run) and sort keys
    last_image: Vec<u64>,
    last_keys: Vec<u8>,
}

impl SortBuf {
    /// Images from entries already formed for this process's first frame.
    /// A partial index has fewer entries than input rows, so selecting by
    /// entry position cannot reproduce the old input-byte sample exactly.
    pub fn sample_images(&self, budget: usize, seed: u64) -> Vec<&'static [u8]> {
        let count = budget.min(self.entries.len());
        if count == 0 {
            return Vec::new();
        }
        let stride = self.entries.len() / count;
        let mut prng = Prng::seeded(seed.wrapping_add(self.index_no as u64));
        let start = prng.below(stride as u64) as usize;
        (0..count)
            .map(|i| self.entries[start + i * stride].tuple.image())
            .collect()
    }

    /// Start a frame-counted run, reserving its maximum number of entries.
    pub fn reserve_run(&mut self, records: usize) {
        self.limit = usize::MAX;
        self.entries
            .reserve(records.saturating_sub(self.entries.len()));
    }

    /// The buffer of the table's `index_no`th index, flushed at `limit`
    /// bytes (SORT_BUFFER_BYTES); `unique` when equal keys are an ERROR.
    pub fn new(index_no: usize, index: IndexRel, limit: usize, unique: Option<Unique>) -> SortBuf {
        let owner = Context::current();
        let cx = Context::create_bump(owner, c"sort buffer");
        SortBuf {
            index_no,
            desc: TupDesc::from_raw(index::descr_raw(index)),
            cmp: KeyCompare::new(index),
            unique,
            owner,
            cx,
            blocks: Blocks::new(owner),
            entries: Vec::new(),
            scratch: Vec::new(),
            bytes: 0,
            limit,
            pivots: None,
            pivot_keys: Vec::new(),
            presorted: false,
            last_image: Vec::new(),
            last_keys: Vec::new(),
        }
    }

    /// Write the entries in the order they come, for an index whose entries
    /// come in key order, none equal to the one before (a TOAST index's, in
    /// a run its writer cuts where the chunk_ids go down: toast_writer.rs).
    pub fn skip_sort(&mut self) {
        self.presorted = true;
    }

    /// The entry of a placed row: formed in the buffer, with the row's TID.
    pub fn add(
        &mut self,
        values: &[Datum],
        isnull: &[bool],
        tid: ItemPointerData,
        writer: &mut RunWriter,
        pivots: &Pivots,
    ) {
        let t = IndexTuple::form_in(self.desc, values, isnull, self.cx);
        t.set_tid(tid);
        let keys = self
            .cmp
            .entry_keys(values, isnull, tid, &mut self.blocks, &mut self.scratch);
        self.bytes += maxalign(t.size()) + size_of::<Entry>() + keys.len();
        self.entries.push(self.cmp.entry(t, keys));
        if self.bytes >= self.limit {
            self.flush(writer, pivots);
        }
    }

    /// Sort the buffer (the unique check between neighbours, as tuplesort's);
    /// nothing for one in key order (`skip_sort`).
    fn sort(&mut self) {
        if self.presorted {
            return;
        }
        let cmp = &self.cmp;
        if cmp.memkey_unavailable().is_none() {
            self.entries.sort_unstable_by(compare_memkeys);
        } else {
            self.entries
                .sort_unstable_by(|a, b| cmp.compare_entries(a, b));
        }
        if let Some(u) = self.unique {
            for w in self.entries.windows(2) {
                u.check(cmp, w[0].keyed(), w[1].keyed());
            }
        }
    }

    /// The index's pivots, read once.
    fn read_pivots(&mut self, pivots: &Pivots) {
        if self.pivots.is_none() {
            let switched = self.owner.switch_to();
            let of = pivots.of(self.index_no);
            drop(switched);
            if self.cmp.memkey_unavailable().is_none() {
                for p in &of {
                    let mut key = Vec::new();
                    self.cmp.memkey_of(*p, false, &mut key);
                    self.pivot_keys.push(key);
                }
            }
            self.pivots = Some(of);
        }
    }

    /// Sort, cut at the pivots and write the runs; the buffer is empty after.
    pub fn flush(&mut self, writer: &mut RunWriter, pivots: &Pivots) {
        if self.entries.is_empty() {
            return;
        }
        let sorting = Instant::now();
        self.sort();
        writer.note_sort(self.index_no, sorting.elapsed());
        self.read_pivots(pivots);
        let cmp = &self.cmp;
        let pivots = self.pivots.as_ref().expect("the pivots");
        // "key < pivot" goes left; equal keys all go right
        let mut cuts = Vec::with_capacity(pivots.len());
        let mut start = 0;
        for (k, p) in pivots.iter().enumerate() {
            // a memcomparable entry's key and TID against the pivot's key alone
            let rest = &self.entries[start..];
            start += match self.pivot_keys.get(k) {
                Some(key) => rest.partition_point(|e| e.keys < key.as_slice()),
                None => rest.partition_point(|e| cmp.compare_keys(e.tuple, *p) == Ordering::Less),
            };
            cuts.push(start);
        }
        let continues = !self.last_image.is_empty() && {
            let image = shm::view_slice_bytes::<u64, 8>(&self.last_image).as_flattened();
            let last = Keyed {
                tuple: IndexTuple::at(image),
                keys: &self.last_keys,
            };
            follows_run(cmp, self.unique.is_some(), last, self.entries[0].keyed())
        };
        writer.write_run_after(self.index_no, &self.entries, &cuts, continues);
        // the run's last entry, kept past the reset of the context it is in
        let last = self.entries.last().expect("a run's entries");
        let (image, keys) = (last.tuple.image(), last.keys);
        self.last_image.resize(image.len().div_ceil(8), 0);
        shm::view_slice_bytes_mut::<u64, 8>(&mut self.last_image).as_flattened_mut()[..image.len()]
            .copy_from_slice(image);
        self.last_keys.clear();
        self.last_keys.extend_from_slice(keys);
        self.entries.clear();
        self.bytes = 0;
        self.blocks.reset();
        self.cx.reset();
    }

    /// The last run.  With `keep`, an index whose entries all fit the buffer
    /// (nothing written yet, one range) is returned sorted instead, with the
    /// context its tuples live in and the blocks its keys live in: the
    /// single process builds the index from it without a run file, as
    /// tuplesort builds from memory.
    pub fn close(
        mut self,
        writer: &mut RunWriter,
        pivots: &Pivots,
        keep: bool,
    ) -> Option<(Vec<Entry>, Context, Blocks)> {
        // the pivots are read at the first flush: none read, nothing written
        let never_flushed = self.pivots.is_none();
        self.read_pivots(pivots);
        if keep && never_flushed && self.pivots.as_ref().is_some_and(|p| p.is_empty()) {
            let sorting = Instant::now();
            self.sort();
            writer.note_sort(self.index_no, sorting.elapsed());
            return Some((std::mem::take(&mut self.entries), self.cx, self.blocks));
        }
        self.flush(writer, pivots);
        self.blocks.free();
        self.cx.delete();
        None
    }
}

/// Whether a run whose first entry is `first` follows, in key order, the
/// run that ended with `last` (`ppbl_ring::run::follows`; `unique`: equal
/// keys are an ERROR), so that a merge reads the two as one input.
pub fn follows_run(cmp: &KeyCompare, unique: bool, last: Keyed, first: Keyed) -> bool {
    let order = cmp.compare_keyed(last, first);
    follows(order, unique, cmp.equal_keyed(last, first).is_some())
}
