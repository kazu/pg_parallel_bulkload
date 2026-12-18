//! Range pivots for the key-range index build (notes/T5.md 3). Loading workers
//! sample the first frame of their own contiguous share and retain that frame
//! for the real load. Only sampled index tuples are sent to the leader.
//! Positions within each first frame are random. The legacy distributed-frame
//! sampler below remains available to the existing standalone probe.
//! The sample converts records as the workers do
//! (fields, TupleFormer, checks; no FILTER, its function must not run on a
//! sample), forms their entries for every B-tree index of the table, sorts
//! them with `KeyCompare` and takes as pivots the R_i - 1 quantiles of each
//! index i by the bytes the runs write of its entries (`runfile::entry_bytes`):
//! the key columns of the entry, without heap TID.  An entry belongs to range
//! k when it is >= pivot k and < pivot k + 1 (equal keys stay in one range);
//! equal pivots make an empty range.  Records that fail to convert
//! are left out, as are blocks that start inside a quoted field.
//!
//! An index has a number of ranges of its own (`ranges`).  The pivots are
//! published in the shared area: per index, R - 1 slots of `SLOT` bytes (R
//! the most ranges an index has), each a `Pivot` header and the tuple image;
//! a zero length is "no pivot", and an index of R_i ranges fills its first
//! R_i - 1.  A pivot longer than a slot's room (`BT_MAX_ITEM_SIZE`) ends
//! its index's pivots there (`ppbl_ring::sampling::put_pivots`).  No pivots are made
//! for stdin and BINARY input or with a FILTER, and the sample may be empty:
//! the build then has one range.

use std::ffi::CStr;
use std::mem::size_of;

use ppbl_ring::csv::{Cursor, Format, SplitError};
use ppbl_ring::frames::{self, inputs::InputReader};
use ppbl_ring::runfile;

use crate::bl;
use crate::keycmp::KeyCompare;
use crate::load::{caught_parse_error, fill_csv_fields, make_tuple};
use crate::pg::btree::{self, IndexTuple, BT_MAX_ITEM_SIZE};
use crate::pg::index::{self, IndexInfo, IndexRel, OpenIndexes, INDEX_MAX_KEYS};
use crate::pg::memory::{Blocks, Context};
use crate::pg::page::maxalign;
use crate::pg::pgtry::try_pg;
use crate::pg::prng::Prng;
use crate::pg::relation::Rel;
use crate::pg::tuple::{Datum, TupDesc};
use crate::shm::{self, Pod};

/// Input bytes per sampled position: how many positions an input affords.
pub const BLOCK: usize = 4 * 1024;
/// Records taken from each sampled position.
pub const RECORDS_PER_BLOCK: usize = 4;
/// Blocks read first, to size the ranges, when SAMPLE_FRACTION is unset.
const FIRST_BLOCKS: usize = 256;

/// The first-frame sample's existing upper bound on selected index entries.
pub(crate) fn first_entry_budget(bytes: usize, workers: usize) -> usize {
    ppbl_ring::sampling::first_positions(bytes, workers, BLOCK, FIRST_BLOCKS) * RECORDS_PER_BLOCK
}
/// Blocks a range's pivot gets then: 64 records (notes/T5.md 3).
const BLOCKS_PER_RANGE: usize = 16;

/// A published pivot: its image length, then the image.
#[repr(C)]
struct Pivot {
    len: u32,
    _pad: u32,
}

// SAFETY: repr(C), all-zero valid (no pivot).
unsafe impl Pod for Pivot {}

/// One pivot slot in the shared area: the header and the largest B-tree entry.
const SLOT: usize = maxalign(size_of::<Pivot>() + BT_MAX_ITEM_SIZE);

/// The CSV options of the load that the sampler converts with.
pub struct Input<'a> {
    pub csv: &'a Format,
    pub force_not_null: &'a [bool],
    pub null_string: &'a CStr,
    pub encoding: i32,
    pub check_constraints: bool,
}

/// Bytes of the shared area for `nindexes` indexes and `nranges` ranges.
pub fn estimate(nindexes: usize, nranges: usize) -> usize {
    nindexes * nranges.saturating_sub(1) * SLOT
}

/// Extract a small sample from the first frame already held by this worker.
/// Only tuple images leave the worker. Its original input buffer is unchanged.
pub fn first_frame(
    rel: &Rel,
    input: &Input,
    bytes: &[u8],
    ends: &[usize],
    workers: usize,
    seed: u64,
) -> Vec<u8> {
    let indexes = OpenIndexes::open(rel);
    let cx = Context::create(Context::current(), c"first frame sample");
    let switched = cx.switch_to();
    let mut targets = targets(&indexes);
    let positions = ppbl_ring::sampling::first_positions(bytes.len(), workers, BLOCK, FIRST_BLOCKS);
    let mut record_bytes = 0;
    let mut prng = Prng::seeded(seed);
    collect_frames(
        rel,
        &indexes,
        input,
        &mut prng,
        usize::from(!bytes.is_empty()),
        positions,
        |_, _, buf, record_ends| {
            buf.extend_from_slice(bytes);
            record_ends.extend_from_slice(ends);
            true
        },
        &mut targets,
        &mut record_bytes,
    );
    // Header: sampled record bytes. Then (index number, tuple length, image).
    let mut out = (record_bytes as u64).to_le_bytes().to_vec();
    for target in targets {
        for entry in target.entries {
            let image = entry.image();
            out.extend_from_slice(&(target.i as u32).to_le_bytes());
            out.extend_from_slice(&(image.len() as u32).to_le_bytes());
            out.extend_from_slice(image);
        }
    }
    drop(switched);
    cx.delete();
    indexes.close();
    out
}

/// The leader chooses boundaries once, from the workers' first-frame samples:
/// the pivots and ranges as `boundaries` makes them.
pub fn first_boundaries(
    rel: &Rel,
    samples: &[&[u8]],
    size: usize,
    range_bytes: usize,
    jobs: usize,
) -> (Vec<Vec<IndexTuple>>, usize) {
    let indexes = OpenIndexes::open(rel);
    let cx = Context::create(Context::current(), c"worker sample boundaries");
    let switched = cx.switch_to();
    let mut targets = targets(&indexes);
    let mut record_bytes = 0;
    for bytes in samples {
        record_bytes += u64::from_le_bytes(bytes[..8].try_into().unwrap()) as usize;
        let mut rest = &bytes[8..];
        while !rest.is_empty() {
            let i = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
            let len = u32::from_le_bytes(rest[4..8].try_into().unwrap()) as usize;
            let target = targets.iter_mut().find(|t| t.i == i).expect("sample index");
            target
                .entries
                .push(IndexTuple::from_image(&rest[8..8 + len]));
            rest = &rest[8 + len..];
        }
    }
    weigh(&mut targets);
    let (counts, nranges) = ranges(&targets, 1, jobs, size, record_bytes, range_bytes);
    drop(switched);
    let mut out: Vec<Vec<IndexTuple>> = (0..indexes.count()).map(|_| Vec::new()).collect();
    pivots(targets, counts, &mut out);
    cx.delete();
    indexes.close();
    (out, nranges)
}

/// The pivots of every index of `rel`, in the table's index order
/// (`pivots`), and the most ranges R an index has (`ranges`, at least `m`,
/// `jobs` at least between them; notes/T5.md 3).  The sample reads
/// `fraction` of the input or, when that is 0, `FIRST_BLOCKS` and then
/// enough for `BLOCKS_PER_RANGE` per range.  Palloc'd in the current
/// memory context.
#[allow(clippy::too_many_arguments)]
pub fn boundaries(
    rel: &Rel,
    input: &Input,
    reader: Option<InputReader>,
    m: usize,
    jobs: usize,
    seed: u64,
    fraction: f64,
    range_bytes: usize,
) -> (Vec<Vec<IndexTuple>>, usize) {
    let indexes = OpenIndexes::open(rel);
    let mut out: Vec<Vec<IndexTuple>> = (0..indexes.count()).map(|_| Vec::new()).collect();
    let mut nranges = m.max(1);
    if let Some(mut reader) = reader {
        let size = reader.total_bytes() as usize;
        // the sample's tuples, entries and comparators: gone with the context
        let cx = Context::create(Context::current(), c"index sample");
        let switched = cx.switch_to();
        let mut targets = targets(&indexes);
        let mut prng = Prng::seeded(seed);
        let mut record_bytes = 0usize;
        let all = size.div_ceil(BLOCK);
        let first = if fraction > 0.0 {
            ((size as f64 * fraction / BLOCK as f64).ceil() as usize).clamp(1, all)
        } else {
            FIRST_BLOCKS.min(all)
        };
        let mut take = |blocks: usize, targets: &mut [Target], record_bytes: &mut usize| {
            collect(
                rel,
                &indexes,
                input,
                &mut prng,
                &mut reader,
                blocks,
                targets,
                record_bytes,
            )
        };
        take(first, &mut targets, &mut record_bytes);
        weigh(&mut targets);
        let (counts, most) = ranges(&targets, m, jobs, size, record_bytes, range_bytes);
        nranges = nranges.max(most);
        if fraction == 0.0 {
            let need = (BLOCKS_PER_RANGE * nranges).min(all);
            if need > first {
                take(need - first, &mut targets, &mut record_bytes);
                weigh(&mut targets);
            }
        }
        drop(switched);
        pivots(targets, counts, &mut out);
        cx.delete();
    }
    indexes.close();
    (out, nranges)
}

/// The bytes the runs write of each sampled entry not weighed yet, in
/// `bytes` beside it: its image and its sort keys (`runfile::entry_bytes`).
fn weigh(targets: &mut [Target]) {
    let mut blocks = Blocks::new(Context::current());
    let mut values = [Datum::from(0usize); INDEX_MAX_KEYS as usize];
    let mut isnull = [false; INDEX_MAX_KEYS as usize];
    let mut scratch = Vec::new();
    for t in targets.iter_mut() {
        for e in &t.entries[t.bytes.len()..] {
            e.deform(t.desc, &mut values, &mut isnull);
            let keys = t
                .cmp
                .entry_keys(&values, &isnull, e.heap_tid(), &mut blocks, &mut scratch);
            t.bytes.push(runfile::entry_bytes(e.size(), keys));
        }
    }
    blocks.free();
}

/// The ranges of each index: those the bytes the runs write of it fill in
/// `range_bytes` each, or in less when the indexes would get fewer than
/// `jobs` between them (the processes that take them), at least `m` (an
/// index the sample has no entries of gets no pivots); and the most of
/// them, R.
fn ranges(
    targets: &[Target],
    m: usize,
    jobs: usize,
    size: usize,
    record_bytes: usize,
    range_bytes: usize,
) -> (Vec<usize>, usize) {
    use ppbl_ring::sampling::{index_bytes, largest_range_bytes, ranges_of};
    let bytes: Vec<f64> = targets
        .iter()
        .map(|t| index_bytes(t.bytes.iter().sum(), size, record_bytes))
        .collect();
    let range_bytes = range_bytes.min(largest_range_bytes(&bytes, jobs));
    let counts: Vec<usize> = bytes
        .iter()
        .map(|&b| m.max(ranges_of(b, range_bytes)))
        .collect();
    let most = counts.iter().copied().max().unwrap_or(1);
    (counts, most)
}

/// Each index's `counts` - 1 pivots into `out` at its place: its sampled
/// entries' quantiles by the bytes the runs write of them, in nbtree's form
/// (the key columns counted, no heap TID); none without entries.
fn pivots(targets: Vec<Target>, counts: Vec<usize>, out: &mut [Vec<IndexTuple>]) {
    for (t, n) in targets.into_iter().zip(counts) {
        let mut entries: Vec<(IndexTuple, usize)> = t.entries.into_iter().zip(t.bytes).collect();
        let nkeyatts = btree::key_attributes(t.index);
        out[t.i] = ppbl_ring::sampling::quantiles(
            &mut entries,
            n,
            |a, b| t.cmp.compare(a.0, b.0),
            |&(_, bytes)| bytes,
            |&(entry, _)| {
                let pivot = btree::truncate_tuple(t.desc, entry, nkeyatts);
                pivot.set_natts(nkeyatts as u16, false);
                pivot
            },
        );
    }
}

/// A B-tree index the sample makes entries for.
struct Target {
    i: usize,
    index: IndexRel,
    info: IndexInfo,
    desc: TupDesc,
    cmp: KeyCompare,
    entries: Vec<IndexTuple>,
    /// the bytes the runs write of each entry weighed so far (`weigh`)
    bytes: Vec<usize>,
}

/// The B-tree indexes the sample makes entries for, empty so far.
fn targets(indexes: &OpenIndexes) -> Vec<Target> {
    let mut targets = Vec::new();
    for i in 0..indexes.count() {
        let index = indexes.index(i).expect("an open index");
        let info = indexes.info(i);
        if !crate::spool::is_spooled(index, info, false) {
            continue;
        }
        targets.push(Target {
            i,
            index,
            info,
            desc: TupDesc::from_raw(index::descr_raw(index)),
            cmp: KeyCompare::new(index),
            entries: Vec::new(),
            bytes: Vec::new(),
        });
    }
    targets
}

/// `blocks` more blocks at random positions into the targets' entries, up
/// to `RECORDS_PER_BLOCK` records each, converted inside one try per record
/// so that a record's error drops the record alone; `record_bytes` adds up
/// the records split.
#[allow(clippy::too_many_arguments)]
fn collect(
    rel: &Rel,
    indexes: &OpenIndexes,
    input: &Input,
    prng: &mut Prng,
    reader: &mut InputReader,
    blocks: usize,
    targets: &mut [Target],
    record_bytes: &mut usize,
) {
    let nframes = reader.frames();
    let (frames_to_read, positions) = frames::sample_plan(blocks, nframes);
    let stride = nframes / frames_to_read.max(1);
    collect_frames(
        rel,
        indexes,
        input,
        prng,
        frames_to_read,
        positions,
        |k, prng, buf, ends| {
            let frame = k * stride + prng.below(stride as u64) as usize;
            reader.read_records_into(frame, buf, ends).is_ok()
        },
        targets,
        record_bytes,
    );
}

#[allow(clippy::too_many_arguments)]
fn collect_frames(
    rel: &Rel,
    indexes: &OpenIndexes,
    input: &Input,
    prng: &mut Prng,
    frames_to_read: usize,
    positions: usize,
    mut read: impl FnMut(usize, &mut Prng, &mut Vec<u8>, &mut Vec<usize>) -> bool,
    targets: &mut [Target],
    record_bytes: &mut usize,
) {
    if targets.is_empty() {
        return;
    }
    let desc = rel.descr();
    let mut filter = bl::Filter::none();
    let mut former = bl::Former::init(&mut filter, desc);
    let mut checker = bl::Checker::init(input.encoding, input.check_constraints, rel, None);
    let slot = indexes.make_slot(desc);
    // one spare byte after the records, for the cursor
    let mut buf = Vec::new();
    let mut record_ends = Vec::new();
    let mut fields: Vec<Option<usize>> = Vec::with_capacity(former.maxfields());
    let mut values = [Datum::from(0usize); INDEX_MAX_KEYS as usize];
    let mut isnull = [false; INDEX_MAX_KEYS as usize];
    let mut parsing_field;
    for k in 0..frames_to_read {
        if !read(k, prng, &mut buf, &mut record_ends) {
            break;
        }
        let len = buf.len();
        buf.push(0); // the cursor's spare byte after the records
                     // the positions in order, skipping any inside the records the one before split in place
        let mut offsets: Vec<usize> = (0..positions)
            .map(|_| prng.below(len.max(1) as u64) as usize)
            .collect();
        offsets.sort_unstable();
        let mut floor = 0usize;
        for offset in offsets {
            if len == 0 || offset < floor {
                continue;
            }
            let Some((start, mut index)) = ppbl_ring::sampling::record_after(&record_ends, offset)
            else {
                break;
            };
            let mut pos = 0;
            for _ in 0..RECORDS_PER_BLOCK {
                while index < record_ends.len() && record_ends[index] <= start + pos {
                    index += 1;
                }
                let Some(&end) = record_ends.get(index) else {
                    break;
                };
                fields.clear();
                let mut cursor = Cursor::new(&mut buf[start..], len - start, input.csv);
                cursor.pos = pos;
                let split = cursor.split_record_to(end - start, |_, f| fields.push(f));
                let from = pos;
                pos = cursor.pos;
                let n: i64 = match split {
                    Ok(None) => break,
                    Ok(Some(n)) => n as i64,
                    Err(SplitError::UnterminatedQuote) => break,
                };
                *record_bytes += pos - from;
                let data = &buf[start..];
                // fields read, as the load's parser sets before converting: a record short of a
                // column is the record's error from here on
                parsing_field = n.max(0) as i32;
                // the record's error (a field, a check) drops the record; anything else is the load's
                let outcome = try_pg(|| {
                    // no FILTER: the record has every column, no DEFAULT argument to fill
                    fill_csv_fields(
                        &mut former,
                        &mut checker,
                        &filter,
                        desc,
                        data,
                        &fields,
                        n,
                        input.force_not_null,
                        input.null_string,
                        &mut parsing_field,
                    );
                    let tuple = make_tuple(
                        &mut former,
                        &mut filter,
                        &mut checker,
                        None,
                        false,
                        false,
                        &mut parsing_field,
                    );
                    // an index expression or predicate failing on the record (a
                    // record cut inside a quote may look like one) drops it too
                    indexes.store(&slot, tuple);
                    for t in targets.iter_mut() {
                        if !indexes.predicate_holds(&t.info) {
                            continue;
                        }
                        indexes.form_index_datum(&t.info, &slot, &mut values, &mut isnull);
                        t.entries.push(IndexTuple::form_in(
                            t.desc,
                            &values,
                            &isnull,
                            Context::current(),
                        ));
                    }
                    indexes.reset_per_tuple();
                });
                if let Err(caught) = outcome {
                    if let Err(c) = caught_parse_error(parsing_field, caught) {
                        c.rethrow();
                    }
                }
            }
            floor = start + pos;
        }
    }
    slot.drop();
    checker.term();
    former.term();
}

/// The pivots into the shared area: index `i`'s pivot `k` in slot `i * (M - 1) + k`.
pub fn publish(region: shm::Region, nranges: usize, pivots: &[Vec<IndexTuple>]) {
    for (i, ps) in pivots.iter().enumerate() {
        ppbl_ring::sampling::put_pivots(ps.iter().map(|p| p.image()), |k| {
            let bytes = region.sub((i * (nranges - 1) + k) * SLOT, SLOT).bytes_mut();
            let (header, body) = bytes.split_at_mut(size_of::<Pivot>());
            (&mut shm::view_mut::<Pivot>(header).len, body)
        });
    }
}

/// Where a sort buffer gets its index's pivots when it first fills.
pub enum Pivots {
    /// given, per index (a probe); empty: one range (the TOAST index)
    Fixed(Vec<Vec<IndexTuple>>),
    /// the leader's, in the shared area (published before the workers start)
    Shared { region: shm::Region, nranges: usize },
}

impl Pivots {
    /// Index `i`'s pivots, palloc'd copies in the current context.
    pub fn of(&self, i: usize) -> Vec<IndexTuple> {
        match self {
            Pivots::Fixed(all) => all
                .get(i)
                .map_or_else(Vec::new, |ps| ps.iter().map(|p| p.copy()).collect()),
            Pivots::Shared { region, nranges } => read(*region, *nranges, i),
        }
    }
}

/// Index `i`'s pivots read back from the shared area, palloc'd copies in key
/// order; empty when none were published for it.
pub fn read(region: shm::Region, nranges: usize, i: usize) -> Vec<IndexTuple> {
    let mut out = Vec::new();
    for k in 0..nranges.saturating_sub(1) {
        let bytes = region.sub((i * (nranges - 1) + k) * SLOT, SLOT).bytes();
        let (header, body) = bytes.split_at(size_of::<Pivot>());
        let len = shm::view::<Pivot>(header).len as usize;
        if len == 0 {
            break;
        }
        out.push(IndexTuple::from_image(&body[..len]));
    }
    out
}
