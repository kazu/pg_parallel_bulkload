//! The leader joins a B-tree's range subtrees (notes/T5.md 6): shorter
//! subtrees get a page with one downlink per missing level, the rightmost
//! page of each level of a range is linked to the leftmost page of the same
//! level of the next range with entries, the roots go under new upper
//! levels (or the only root becomes the root), and the metapage is written.
//! A page changed twice (as a left and as a right neighbour) is kept in
//! memory between the two changes and written once.

use std::collections::BTreeMap;

use crate::btbuild::WriteState;
use crate::merge::{self, ExtentWriter};
use crate::pg::btree::{self, BulkPage, IndexRel, IndexTuple, InsertKey, BTREE_METAPAGE};
use crate::pg::pgtry::try_pg;
use crate::pg::relation::{BlockNumber, Rel};
use crate::shm;

/// Index `build_no` of the merge area, with its pivots in key order: the
/// subtrees joined into one tree, with its metapage.
pub fn join(
    region: shm::Region,
    build_no: usize,
    heap: &Rel,
    index: IndexRel,
    pivots: &[IndexTuple],
) {
    let nranges = merge::phase(region).nranges as usize;
    let filled: Vec<usize> = (0..nranges)
        .filter(|&r| merge::done(region, build_no, r).nlevels > 0)
        .collect();
    let mut wstate = WriteState {
        heap,
        index,
        sink: ExtentWriter::open(region, build_no, btree::backend_of(index)),
        inskey: InsertKey::make(index),
    };
    // what the join holds lives in this frame, as merge::build_range keeps
    // its page states: an ERROR inside a page call longjmps to the try below
    // and is rethrown, so nothing with a Drop is skipped over
    let mut first: Vec<Vec<BlockNumber>> = Vec::new();
    let mut last: Vec<Vec<BlockNumber>> = Vec::new();
    let mut touched: BTreeMap<BlockNumber, BulkPage> = BTreeMap::new();
    let mut roots: Vec<BlockNumber> = Vec::new();
    let mut state = None;
    let joined = try_pg(|| {
        if filled.is_empty() {
            // no entries at all: a metapage pointing nowhere, as _bt_uppershutdown
            wstate.upper_shutdown(&mut state);
            return;
        }
        let last_filled = *filled.last().expect("a filled range");
        let height = filled
            .iter()
            .map(|&r| merge::done(region, build_no, r).nlevels as usize)
            .max()
            .expect("a filled range");
        // every subtree to the height of the tallest: a page with one downlink per missing level
        for &r in &filled {
            let d = merge::done(region, build_no, r);
            let n = d.nlevels as usize;
            first.push(d.first[..n].to_vec());
            last.push(d.last[..n].to_vec());
            let highkey = (r != last_filled).then(|| pivots[r]);
            for level in n..height {
                state = Some(wstate.page_state(level as u32));
                let below = *last.last().and_then(|l| l.last()).expect("a level below");
                let downlink = IndexTuple::minus_infinity();
                downlink.set_downlink(below);
                wstate.build_add(state.as_mut().expect("a state"), downlink, 0);
                downlink.free();
                let (blkno, _) = wstate.finish_subtree(&mut state, highkey)[0];
                first.last_mut().expect("this range").push(blkno);
                last.last_mut().expect("this range").push(blkno);
            }
        }
        // the ranges after the last one with entries got none: its subtree,
        // built with its range's high key, is the rightmost and gives it up
        if last_filled < pivots.len() {
            let d = merge::done(region, build_no, last_filled);
            for &blkno in &d.last[..d.nlevels as usize] {
                fetch(&mut touched, &mut wstate.sink, blkno).delete_high_key();
            }
        }
        // sibling links between neighbouring ranges, level by level
        for level in 0..height {
            for k in 1..filled.len() {
                let (left, right) = (last[k - 1][level], first[k][level]);
                fetch(&mut touched, &mut wstate.sink, left).set_next(right);
                fetch(&mut touched, &mut wstate.sink, right).set_prev(left);
            }
        }
        roots.extend((0..filled.len()).map(|k| last[k][height - 1]));
        if roots.len() == 1 {
            fetch(&mut touched, &mut wstate.sink, roots[0]).set_root_flag();
        }
        for (blkno, page) in std::mem::take(&mut touched) {
            wstate.sink.write(blkno, page);
        }
        if roots.len() == 1 {
            let mut meta = wstate.sink.get_buf();
            meta.init_meta(roots[0], height as u32 - 1, wstate.inskey.all_equal_image());
            wstate.sink.write(BTREE_METAPAGE, meta);
        } else {
            // the roots under new levels: a root goes under the high key its left neighbour carries
            state = Some(wstate.page_state(height as u32));
            for k in 0..filled.len() {
                let item = if k == 0 {
                    IndexTuple::minus_infinity()
                } else {
                    pivots[filled[k - 1]].copy()
                };
                item.set_downlink(roots[k]);
                wstate.build_add(state.as_mut().expect("a state"), item, 0);
                item.free();
            }
            wstate.upper_shutdown(&mut state);
        }
    });
    if let Err(caught) = joined {
        caught.rethrow();
    }
    wstate.sink.close();
}

/// The page at `blkno`, taken once (from the sink's pending writes, where a
/// page this join added still is, else from the file) and kept until written back.
fn fetch<'m>(
    touched: &'m mut BTreeMap<BlockNumber, BulkPage>,
    sink: &mut ExtentWriter,
    blkno: BlockNumber,
) -> &'m mut BulkPage {
    touched.entry(blkno).or_insert_with(|| sink.take(blkno))
}
