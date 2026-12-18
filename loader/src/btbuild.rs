//! B-tree pages built bottom-up from entries in key order, after PostgreSQL
//! 18.6's src/backend/access/nbtree/nbtsort.c (the page building routines
//! of _bt_leafbuild): the heap scan and the ParallelContext parts of the
//! original are left out.  A range's job (merge.rs) loads its entries into
//! leaves through `WriteState` and finishes them as a subtree (notes/T5.md
//! 5); the leader joins the subtrees (link.rs) with the same page building
//! for the levels above and the metapage, and `build_indexes` runs that join
//! for every spooled B-tree of a table (spool::is_spooled; the table's every
//! other index is rebuilt with reindex_index, as pg_bulkload's
//! IndexSpoolEnd, and a TOAST table's is left as it is).
//!
//! Portions Copyright (c) 1996-2026, PostgreSQL Global Development Group
//! Portions Copyright (c) 1994, Regents of the University of California
//! Distributed under the PostgreSQL License (see vendor/pg_bulkload/COPYRIGHT
//! for the same terms applied by pg_bulkload to its nbtsort copy).

use crate::link;
use crate::merge::{self, ExtentWriter};
use crate::pg::btree::{
    self, BulkPage, DedupState, IndexRel, IndexTuple, InsertKey, BLCKSZ, BTREE_METAPAGE,
    BT_MAX_ITEM_SIZE, P_FIRSTKEY, P_HIKEY, P_NONE,
};
use crate::pg::error;
use crate::pg::index::{self, OpenIndexes};
use crate::pg::page::maxalign;
use crate::pg::relation::Rel;
use crate::sample::Pivots;
use crate::shm;
use crate::spool;

/// Status record for a btree page being built, one per active tree level (`BTPageState`).
pub struct PageState {
    /// workspace for page building
    buf: Option<BulkPage>,
    /// block # to write this page at
    blkno: btree::BlockNumber,
    /// block # of the level's first page (the subtree's leftmost)
    first: btree::BlockNumber,
    /// page's strict lower bound pivot tuple
    lowkey: Option<IndexTuple>,
    /// last item offset loaded
    lastoff: btree::OffsetNumber,
    /// last item's extra posting list space
    lastextra: usize,
    /// tree level (0 = leaf)
    level: u32,
    /// "full" if less than this much free space
    full: usize,
    /// link to parent level, if any
    next: Option<Box<PageState>>,
}

/// Overall status record for index writing phase (`BTWriteState`).
pub struct WriteState<'a> {
    pub heap: &'a Rel,
    pub index: IndexRel,
    /// where the pages go: the extents claimed from the index's shared counter
    pub sink: ExtentWriter,
    /// generic insertion scankey
    pub inskey: InsertKey,
}

impl WriteState<'_> {
    /// `_bt_blnewpage`.
    fn new_page(&mut self, level: u32) -> BulkPage {
        let mut buf = self.sink.get_buf();
        buf.init_bt(level);
        buf
    }

    /// `_bt_pagestate`: a new level's state with its first page.
    pub fn page_state(&mut self, level: u32) -> Box<PageState> {
        let buf = self.new_page(level);
        let blkno = self.sink.alloc_block();
        Box::new(PageState {
            buf: Some(buf),
            blkno,
            first: blkno,
            lowkey: None,
            // initialize lastoff so first item goes into P_FIRSTKEY
            lastoff: P_HIKEY,
            lastextra: 0,
            level,
            full: if level > 0 {
                btree::nonleaf_target_free_space()
            } else {
                btree::target_page_free_space(self.index)
            },
            next: None,
        })
    }

    /// `_bt_sortaddtup`: add an item to a page being built; the first data
    /// item of a non-leaf page is truncated to its downlink.
    fn sort_add_tup(
        page: &mut BulkPage,
        itemsize: usize,
        itup: IndexTuple,
        off: btree::OffsetNumber,
        newfirstdataitem: bool,
    ) {
        let ok = if newfirstdataitem {
            let mut trunc = itup.image()[..8].to_vec();
            // t_info = sizeof(IndexTupleData); BTreeTupleSetNAtts(&trunctuple, 0, false)
            let t_info: u16 = 8 | 0x2000;
            trunc[6..8].copy_from_slice(&t_info.to_ne_bytes());
            trunc[4..6].copy_from_slice(&0u16.to_ne_bytes()); // ip_posid = 0 attributes
            page.add_item(&trunc, off)
        } else {
            page.add_item(&itup.image()[..itemsize.min(itup.size())], off)
        };
        if !ok {
            error::internal("failed to add item to the index page");
        }
    }

    /// The second half of `_bt_buildadd`'s page turn: the level's current
    /// page is finished (its last item becomes its high key, truncated on a
    /// leaf) and written, its low key goes into the parent level, and a new
    /// page of the level starts with that last item.  The state is left on
    /// the new page with `lastoff` = P_FIRSTKEY.
    fn turn_page(&mut self, state: &mut PageState) {
        let last_off = state.lastoff;
        let isleaf = state.level == 0;
        // Finish off the page and write it out.
        let mut opage = state.buf.take().expect("a page");
        let oblkno = state.blkno;
        // Create new page of same level, and assign it a page position
        let mut npage = self.new_page(state.level);
        let nblkno = self.sink.alloc_block();
        // We copy the last item on the page into the new page, and then
        // rearrange the old page so that the 'last item' becomes its high
        // key rather than a true data item.
        let oitup = opage.item(last_off);
        Self::sort_add_tup(
            &mut npage,
            opage.item_length(last_off),
            oitup,
            P_FIRSTKEY,
            !isleaf,
        );
        // Move 'last' into the high key position on opage.
        opage.move_last_to_hikey(last_off);
        let mut oitup = opage.item(P_HIKEY);
        if isleaf {
            // Truncate away any unneeded attributes from high key on leaf level.
            let lastleft = opage.item(last_off - 1);
            let truncated = btree::truncate(self.index, lastleft, oitup, &self.inskey);
            if !opage.overwrite_item(P_HIKEY, truncated) {
                error::internal("failed to add high key to the index page");
            }
            truncated.free();
            // oitup should continue to point to the page's high key
            oitup = opage.item(P_HIKEY);
        }
        // Link the old page into its parent, using its low key.  If we don't
        // have a parent, we have to create one; this adds a new btree level.
        if state.next.is_none() {
            state.next = Some(self.page_state(state.level + 1));
        }
        let lowkey = state.lowkey.take().expect("a low key");
        lowkey.set_downlink(oblkno);
        self.build_add(state.next.as_mut().expect("the parent level"), lowkey, 0);
        lowkey.free();
        // Save a copy of the high key from the old page.  It is also the low key for the new page.
        state.lowkey = Some(oitup.copy());
        // Set the sibling links for both pages.
        opage.set_next(nblkno);
        npage.set_prev(oblkno);
        npage.set_next(P_NONE);
        // Write out the old page.
        self.sink.write(oblkno, opage);
        state.buf = Some(npage);
        state.blkno = nblkno;
        // Reset last_off to point to new page
        state.lastoff = P_FIRSTKEY;
    }

    /// `_bt_buildadd`: add an item to a disk page from the sort output (or a
    /// posting list item formed from it), finishing and writing the page when
    /// it is full.  `truncextra` is the size of the posting list in itup, if any.
    pub fn build_add(&mut self, state: &mut PageState, itup: IndexTuple, truncextra: usize) {
        pgrx::check_for_interrupts!();
        let last_truncextra = state.lastextra;
        state.lastextra = truncextra;
        let isleaf = state.level == 0;
        let itupsz = maxalign(itup.size());
        let pgspc = {
            let npage = state.buf.as_ref().expect("a page");
            // Check whether the new item can fit on a btree page on current level at all.
            if itupsz > BT_MAX_ITEM_SIZE {
                npage.check_third_page(self.index, self.heap, isleaf, itup);
            }
            npage.free_space()
        };
        // Check to see if current page will fit new item, with space left over to
        // append a heap TID during suffix truncation when page is a leaf page.
        // Always leave at least two items plus a high key on each page before
        // starting a new page.
        if pgspc
            < itupsz
                + if isleaf {
                    maxalign(std::mem::size_of::<btree::ItemPointerData>())
                } else {
                    0
                }
            || (pgspc + last_truncextra < state.full && state.lastoff > P_FIRSTKEY)
        {
            self.turn_page(state);
        }
        let mut last_off = state.lastoff;
        // If the new item is the first for its page, it must also be the first
        // item on its entire level: generate a minus infinity low key.
        if last_off == P_HIKEY {
            debug_assert!(state.lowkey.is_none());
            state.lowkey = Some(IndexTuple::minus_infinity());
        }
        // Add the new item into the current page.
        last_off += 1;
        let npage = state.buf.as_mut().expect("a page");
        Self::sort_add_tup(
            npage,
            itupsz,
            itup,
            last_off,
            !isleaf && last_off == P_FIRSTKEY,
        );
        state.lastoff = last_off;
    }

    /// A range's subtree finished (notes/T5.md 5): each level's last page
    /// gets `highkey` (the range's pivot; another page is started first when
    /// it does not fit) or, for the rightmost range, none; the low keys go
    /// up as in `upper_shutdown`; no metapage, no root flag.  The first and
    /// last block of every level come back for the leader to join.
    pub fn finish_subtree(
        &mut self,
        state: &mut Option<Box<PageState>>,
        highkey: Option<IndexTuple>,
    ) -> Vec<(btree::BlockNumber, btree::BlockNumber)> {
        let mut levels = Vec::new();
        while let Some(s) = state.as_mut() {
            if let Some(hk) = highkey {
                let room = s.buf.as_ref().expect("a page").free_space();
                if room < maxalign(hk.size()) {
                    self.turn_page(s);
                }
            }
            let blkno = s.blkno;
            let first = s.first;
            let mut page = s.buf.take().expect("a page");
            if let Some(parent) = s.next.as_mut() {
                let lowkey = s.lowkey.take().expect("a low key");
                lowkey.set_downlink(blkno);
                self.build_add(parent, lowkey, 0);
                lowkey.free();
            }
            match highkey {
                Some(hk) => {
                    if !page.add_item_at_hikey(hk.image()) {
                        error::internal("failed to add the range's high key to the index page");
                    }
                }
                None => page.slide_left(),
            }
            self.sink.write(blkno, page);
            levels.push((first, blkno));
            let parent = s.next.take();
            *state = parent;
        }
        levels
    }

    /// `_bt_sort_dedup_finish_pending`: finalize the pending posting list tuple and add it.
    fn dedup_finish_pending(&mut self, state: &mut PageState, dstate: &mut DedupState) {
        if dstate.nitems() == 1 {
            self.build_add(state, dstate.base(), 0);
        } else {
            let posting = dstate.form_posting();
            // Calculate posting list overhead
            let truncextra = posting.size() - posting.posting_offset();
            self.build_add(state, posting, truncextra);
            posting.free();
        }
        dstate.finish_pending();
    }

    /// `_bt_uppershutdown`: finish writing out the completed btree.
    pub fn upper_shutdown(&mut self, state: &mut Option<Box<PageState>>) {
        let mut rootblkno = P_NONE;
        let mut rootlevel = 0;
        // Each iteration of this loop completes one more level of the tree.
        while let Some(s) = state.as_mut() {
            let blkno = s.blkno;
            let mut page = s.buf.take().expect("a page");
            // We have to link the last page on this level to somewhere: the root
            // to the metapage, otherwise an entry in its parent using its low key.
            match s.next.as_mut() {
                None => {
                    page.set_root_flag();
                    rootblkno = blkno;
                    rootlevel = s.level;
                }
                Some(parent) => {
                    let lowkey = s.lowkey.take().expect("a low key");
                    lowkey.set_downlink(blkno);
                    self.build_add(parent, lowkey, 0);
                    lowkey.free();
                }
            }
            // This is the rightmost page, so the ItemId array needs to be slid
            // back one slot.  Then we can dump out the page.
            page.slide_left();
            self.sink.write(blkno, page);
            // the chain stays in the caller's frame: only this level is dropped
            let parent = s.next.take();
            *state = parent;
        }
        // As the last step in the process, construct the metapage and make it
        // point to the new root (unless we had no data at all, in which case
        // it's set to point to "P_NONE").
        let mut meta = self.sink.get_buf();
        meta.init_meta(rootblkno, rootlevel, self.inskey.all_equal_image());
        self.sink.write(BTREE_METAPAGE, meta);
    }

    /// `_bt_load` without its shutdown: the entries `next` yields in sort
    /// order into the leaves (a tree is finished by `upper_shutdown`, a
    /// range's subtree by `finish_subtree`).  An entry is read before the
    /// next is fetched.
    pub fn load_from(
        &mut self,
        mut next: impl FnMut() -> Option<IndexTuple>,
        isunique: bool,
        state: &mut Option<Box<PageState>>,
    ) {
        let keysz = btree::key_attributes(self.index);
        let mut tuples_done: i64 = 0;
        let deduplicate =
            self.inskey.all_equal_image() && !isunique && btree::deduplicate_items(self.index);
        if deduplicate {
            // merge is unnecessary, deduplicate into posting lists
            let mut dstate = DedupState::alloc();
            while let Some(itup) = next() {
                match state.as_mut() {
                    None => {
                        // When we see first tuple, create first index page
                        *state = Some(self.page_state(0));
                        // start new pending posting list with itup copy
                        dstate.start_pending(itup);
                    }
                    Some(s) => {
                        if btree::keep_natts_fast(self.index, dstate.base(), itup) > keysz
                            && dstate.save_htid(itup)
                        {
                            // Tuple is equal to base tuple of pending posting list.  Heap TID saved.
                        } else {
                            self.dedup_finish_pending(s, &mut dstate);
                            dstate.free_base();
                            dstate.start_pending(itup);
                        }
                    }
                }
                tuples_done += 1;
                btree::report_tuples_done(tuples_done);
            }
            if let Some(s) = state.as_mut() {
                // Handle the last item
                self.dedup_finish_pending(s, &mut dstate);
                dstate.free_base();
            }
            dstate.free();
        } else {
            // merging and deduplication are both unnecessary
            while let Some(itup) = next() {
                if state.is_none() {
                    *state = Some(self.page_state(0));
                }
                self.build_add(state.as_mut().expect("a state"), itup, 0);
                tuples_done += 1;
                btree::report_tuples_done(tuples_done);
            }
        }
    }
}

/// The merge phase's area and this table's place in it, for the indexes the
/// pool built by range (merge.rs): the leader joins their subtrees.
pub struct Builds<'a> {
    pub region: shm::Region,
    /// the table's first index in the area (the TOAST table's come first)
    pub base: usize,
    pub pivots: &'a Pivots,
}

/// `BuildIndexesFromSpools`: every spooled B-tree index (spool::is_spooled),
/// built by the pool from the runs by range, joined from its subtrees
/// (link.rs); the table's every other index rebuilt with reindex_index, a
/// TOAST table's left as it is (pg_bulkload does not rebuild them, and
/// index.c refuses to reindex an invalid one).  `region` is the table's
/// spool area.  Returns the seconds the reindexing took, for the stage line.
pub fn build_indexes(rel: &Rel, region: shm::Region, builds: Builds) -> f64 {
    let mut reindex_secs = 0.0;
    let mut indexes = OpenIndexes::open(rel);
    if indexes.count() != spool::shared_nindexes(region) {
        error::internal("index list changed while the load was running");
    }
    for i in 0..indexes.count() {
        let index = indexes.index(i).expect("an open index");
        if merge::build(builds.region, builds.base + i).ranged != 0 {
            let pivots = builds.pivots.of(i);
            link::join(builds.region, builds.base + i, rel, index, &pivots);
            for p in pivots {
                p.free();
            }
        } else if !rel.is_toast() {
            let oid = index.oid();
            let persistence = index.persistence();
            // reindex_index needs the index closed, as pg_bulkload's IndexSpoolEnd
            indexes.close_index(i);
            let began = std::time::Instant::now();
            index::reindex_index(oid, persistence);
            reindex_secs += began.elapsed().as_secs_f64();
        }
    }
    for i in 0..indexes.count() {
        indexes.close_index(i);
    }
    indexes.free_state();
    index::command_counter_increment();
    reindex_secs
}

const _: () = assert!(BLCKSZ == 8192);
