//! TOAST done by the load worker itself (notes/T4.md 7.2): a tuple wider than
//! pg_bulkload's threshold is compressed and its large values are cut into
//! chunks exactly as heap_toast_insert_or_update() and toast_save_datum() do
//! it, but the chunk tuples go to the TOAST table through a DirectWriter of
//! their own (so they carry the leader's XID and vanish with it on ROLLBACK,
//! like pg_bulkload's) and the TOAST index entries into an index spool, built
//! with the table's indexes at the end.
//!
//! Contract:
//!  - `ToastWriter::open` with the table; without a TOAST table the writer
//!    only compresses, as PostgreSQL does.  The caller's lock on the TOAST
//!    table and its index (the leader's AccessExclusiveLock) covers the workers.
//!  - `toast`, for a tuple over pg_bulkload's threshold, returns the tuple to
//!    place: a new one, which the caller frees once written and spooled
//!    (`Tuple::free`), or the input itself when nothing changed, which the
//!    caller does not free.  The values it moves to
//!    the TOAST table stay in `moved()` for the row's index entries, which
//!    cannot read them back until the TOAST index is built (ppbl_ring::toast);
//!    those not the toaster's own point into the input.  `toast` only adds to
//!    `moved()`: the caller empties it once the entries are formed, freeing
//!    the toaster's own (`toast::free_value`).  chunk_ids come a window at a
//!    time from the leader's sweep of the OID ring past the chunk_ids in the
//!    TOAST index (`ChunkIdSource`, ppbl_ring::chunk_ids), so they are unique
//!    against the existing rows and within the load even when the OID
//!    counter wraps around during it: the single process sweeps the ring
//!    itself, a worker asks the leader in its exchange (`open`'s `leader`).
//!  - `close` before the table's spools are built.

use pgrx::pg_sys;
use ppbl_ring::chunk_ids::{self, Advance, ChunkIds, ExistingIds, IdPool};
use ppbl_ring::exchange::Exchange;

use crate::direct::{BlockAllocator, DirectWriter, Stamp};
use crate::pg::btree::{self, OldIndex};
use crate::pg::dsm::Segment;
use crate::pg::fmgr;
use crate::pg::index::{self, IndexRel, OpenIndexes};
use crate::pg::latch::{self, LatchAddr};
use crate::pg::relation::{Oid, Rel, RelFileLocator, ACCESS_SHARE_LOCK, NO_LOCK};
use crate::pg::toast::{
    self, ChunkBuf, ToastBuffers, ToastContext, TOAST_MAX_CHUNK_SIZE, TOAST_TUPLE_TARGET,
    TOAST_TUPLE_TARGET_MAIN, TYPSTORAGE_EXTENDED,
};
use crate::pg::tuple::{Datum, TupDesc, Tuple};
use crate::runs::RunFiles;
use crate::sample::Pivots;
use crate::shm;
use crate::spool::IndexSpools;

/// The TOAST table's writer and spools of one process; `None` inside when
/// the table has no TOAST table.
pub struct ToastWriter<'a> {
    inner: Option<Toasting<'a>>,
    /// the deformed values and attribute bookkeeping of the tuple being toasted
    bufs: ToastBuffers,
}

struct Toasting<'a> {
    toastrel: Rel,
    /// its valid index, for the chunk_ids
    toastidx: Oid,
    writer: DirectWriter<'a>,
    spools: IndexSpools,
    /// the window the values' chunk_ids come from
    ids: ChunkIds,
    /// the chunk_ids in the index, once a window may hold some
    existing: Option<ToastIndexIds>,
    source: IdSource<'a>,
}

/// Where a process's windows come from.
enum IdSource<'a> {
    /// the single process sweeps the ring itself
    Own(ChunkIdSource),
    /// a worker asks the leader in its exchange
    Leader { ex: &'a Exchange, leader: LatchAddr },
}

const _: () = assert!(chunk_ids::FIRST_NORMAL_OID == pg_sys::FirstNormalObjectId);

/// The chunk_ids in the TOAST index: its pages read in shared buffers in
/// order from where it is asked, and read again from where it is asked
/// below the last ask (past 2^32, or a leftover below its last window).
/// Before the first ask the index is not looked at: a load without a TOAST
/// value neither reads it nor asks its size.
pub struct ToastIndexIds {
    index: IndexRel,
    /// the reader and the least chunk_id it has not passed
    reader: Option<(OldIndex, Option<u32>)>,
    from: u32,
}

impl ToastIndexIds {
    pub fn open(index: IndexRel) -> ToastIndexIds {
        ToastIndexIds {
            index,
            reader: None,
            from: 0,
        }
    }

    pub fn close(ids: Option<ToastIndexIds>) {
        if let Some((r, _)) = ids.and_then(|i| i.reader) {
            r.close();
        }
    }
}

impl ExistingIds for ToastIndexIds {
    fn find_next_existing(&mut self, from: u32) -> Option<u32> {
        let desc = TupDesc::from_raw(index::descr_raw(self.index));
        let chunk_id = move |t: btree::IndexTuple| t.attr(1, desc).map_or(0, |d| d.value() as u32);
        if self.reader.is_none() || from < self.from {
            if let Some((r, _)) = self.reader.take() {
                r.close();
            }
            // down the separators below `from` (`_bt_search`)
            let (mut r, has) = OldIndex::open_at(self.index, None, |sep| chunk_id(sep) < from);
            let first = has.then(|| r.next_item().map(chunk_id)).flatten();
            self.reader = Some((r, first));
        }
        self.from = from;
        let (r, next) = self.reader.as_mut()?;
        if next.is_some_and(|id| id < from) {
            r.read_again();
            while next.is_some_and(|id| id < from) {
                *next = r.next_item().map(chunk_id);
            }
        }
        // the chunk_id is kept until the next ask, not its page
        r.release();
        *next
    }
}

/// The leader's chunk_ids (the single process's own): the ring swept from
/// the OID counter's value at the load's start, past the chunk_ids in the
/// TOAST table's valid index.
pub struct ChunkIdSource {
    pub pool: IdPool,
    pub existing: ToastIndexIds,
    indexes: OpenIndexes,
}

impl ChunkIdSource {
    pub fn open(toastrel: &Rel, nworkers: usize) -> ChunkIdSource {
        let indexes = OpenIndexes::open(toastrel);
        let index = indexes.find(toast::valid_toast_index(toastrel.oid(), ACCESS_SHARE_LOCK));
        let pool = IdPool::new(toast::get_new_object_id().to_u32(), nworkers);
        #[cfg(feature = "probe")]
        let pool = crate::probe::sweep_if_asked(pool);
        ChunkIdSource {
            pool,
            existing: ToastIndexIds::open(index),
            indexes,
        }
    }

    /// The OID counter past the ids swept (`GetNewObjectId` as often as it
    /// takes), as pg_bulkload's is past its last chunk_id.
    pub fn close(self) {
        let at = chunk_ids::count_steps(self.pool.start, toast::get_new_object_id().to_u32());
        for _ in 0..chunk_ids::count_catch_up_calls(self.pool.swept, at) {
            // at every OID, as GetNewOidWithIndex at every candidate
            pgrx::check_for_interrupts!();
            toast::get_new_object_id();
        }
        ToastIndexIds::close(Some(self.existing));
        self.indexes.close();
    }
}

/// No free chunk_id is left on the OID ring for the load's next value: the
/// LOG of `GetNewOidWithIndex`'s search.
pub fn log_no_free_chunk_ids(toast_relid: Oid) {
    pgrx::log!(
        "still searching for an unused OID in relation \"{}\"",
        fmgr::rel_name(toast_relid)
    );
}

/// No free chunk_id is left for the single process: as `GetNewOidWithIndex`,
/// log it and search on until the load is cancelled.
fn wait_for_free_chunk_ids(toast_relid: Oid) -> ! {
    log_no_free_chunk_ids(toast_relid);
    loop {
        latch::wait_mine(None);
    }
}

impl<'a> ToastWriter<'a> {
    /// `OpenToastWriter`.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        rel: &Rel,
        locator: RelFileLocator,
        stamp: Stamp,
        alloc: &'a BlockAllocator,
        index_shared: shm::Region,
        seg: Option<&Segment>,
        nworkers: usize,
        w: usize,
        leader: Option<(&'a Exchange, LatchAddr)>,
    ) -> ToastWriter<'a> {
        let toast_relid = rel.toast_relid();
        let bufs = ToastBuffers::new(rel.descr().natts());
        if toast_relid == Oid::INVALID {
            return ToastWriter { inner: None, bufs };
        }
        let toastrel = Rel::open_table(toast_relid, ACCESS_SHARE_LOCK);
        let toastidx = toast::valid_toast_index(toast_relid, ACCESS_SHARE_LOCK);
        let writer = DirectWriter::open(&toastrel, locator, stamp, alloc);
        // one range: the chunk ids are not sampled
        let spools = IndexSpools::open(
            &toastrel,
            index_shared,
            seg,
            nworkers,
            w,
            Pivots::Fixed(Vec::new()),
        );
        let source = match leader {
            Some((ex, leader)) => IdSource::Leader { ex, leader },
            None => IdSource::Own(ChunkIdSource::open(&toastrel, 1)),
        };
        ToastWriter {
            inner: Some(Toasting {
                toastrel,
                toastidx,
                writer,
                spools,
                ids: ChunkIds::default(),
                existing: None,
                source,
            }),
            bufs,
        }
    }

    /// The leader's own writer serves the TOAST allocator itself.
    pub fn set_loadstatus(&mut self, lsf: &'a crate::loadstatus::LoadStatusFile) {
        if let Some(inner) = self.inner.as_mut() {
            inner.writer.set_loadstatus(lsf);
        }
    }

    /// Before a request: what is left of the window, for a waiting ask.
    pub fn put_leftover(&self, ex: &Exchange) {
        if let Some(inner) = &self.inner {
            chunk_ids::put_leftover(ex, inner.ids.leftover());
        }
    }

    /// After the response: the window goes when the leader took its leftover.
    pub fn drop_taken(&mut self, ex: &Exchange) {
        if let Some(inner) = self.inner.as_mut() {
            if chunk_ids::is_taken(ex) {
                inner.ids.drop_window();
            }
        }
    }

    /// `CloseToastWriter`; the single process's run files are returned for
    /// the build.  A worker's leftover goes to the leader; the single
    /// process's sweep ends where its chunk_ids did, and the OID counter
    /// goes past it.
    pub fn close(self) -> Option<RunFiles> {
        let inner = self.inner?;
        match inner.source {
            IdSource::Own(mut source) => {
                let leftover = inner.ids.leftover();
                if leftover.len > 0 {
                    source.pool.rewind_to(leftover.start);
                }
                source.close();
            }
            IdSource::Leader { ex, leader } => {
                chunk_ids::finish_header(ex, inner.ids.leftover());
                latch::set(leader);
            }
        }
        ToastIndexIds::close(inner.existing);
        inner.writer.close();
        let spools = inner.spools.close();
        inner.toastrel.close(NO_LOCK);
        spools
    }

    /// The values the last `toast` moved to the TOAST table, for the caller
    /// to empty (freeing the toaster's own) before the next.
    pub fn moved(&mut self) -> &mut ppbl_ring::toast::Moved<Datum> {
        &mut self.bufs.moved
    }

    /// `ToastTuple`: `heap_toast_insert_or_update(rel, tuple, NULL, 0)` with
    /// our externalize, for a tuple over `TOAST_TUPLE_THRESHOLD` (as
    /// pg_bulkload's DirectWriterInsert, `ppbl_ring::toast::place_row`): a
    /// new tuple in the current context, for the caller to free once written
    /// and spooled, or the input itself when nothing is to do.
    pub fn toast(&mut self, rel: &Rel, newtup: Tuple) -> Tuple {
        let ToastWriter { inner, bufs } = self;
        let mut ttc = ToastContext::init(rel, newtup, bufs);
        let natts = ttc.natts();
        // compute header overhead --- this should match heap_form_tuple()
        let mut hoff = toast::SIZEOF_HEAP_TUPLE_HEADER;
        if ttc.has_nulls() {
            hoff += toast::bitmap_len(natts);
        }
        let hoff = crate::pg::page::maxalign(hoff);
        let mut max_data_len = rel.toast_tuple_target(TOAST_TUPLE_TARGET) as usize - hoff;

        // 1: compress EXTENDED attributes; store very large EXTENDED/EXTERNAL ones external at once
        while ttc.data_size() > max_data_len {
            let Some(biggest) = ttc.find_biggest_attribute(true, false) else {
                break;
            };
            if ttc.attr_storage(biggest) == TYPSTORAGE_EXTENDED {
                ttc.try_compression(biggest);
            } else {
                ttc.mark_incompressible(biggest);
            }
            if ttc.attr_size(biggest) > max_data_len && inner.is_some() {
                Self::externalize(inner, &mut ttc, biggest);
            }
        }
        // 2: EXTENDED/EXTERNAL attributes still inline go external
        while ttc.data_size() > max_data_len && inner.is_some() {
            let Some(biggest) = ttc.find_biggest_attribute(false, false) else {
                break;
            };
            Self::externalize(inner, &mut ttc, biggest);
        }
        // 3: MAIN attributes get compressed
        while ttc.data_size() > max_data_len {
            let Some(biggest) = ttc.find_biggest_attribute(true, true) else {
                break;
            };
            ttc.try_compression(biggest);
        }
        // 4: MAIN attributes go external, against a larger target
        max_data_len = TOAST_TUPLE_TARGET_MAIN - hoff;
        while ttc.data_size() > max_data_len && inner.is_some() {
            let Some(biggest) = ttc.find_biggest_attribute(false, true) else {
                break;
            };
            Self::externalize(inner, &mut ttc, biggest);
        }

        let result = if ttc.needs_change() {
            ttc.form_changed_tuple(newtup)
        } else {
            newtup
        };
        ttc.cleanup();
        result
    }

    /// `toast_tuple_externalize()` with save_datum in place of `toast_save_datum()`.
    fn externalize(inner: &mut Option<Toasting<'a>>, ttc: &mut ToastContext, attribute: usize) {
        let inner = inner.as_mut().expect("a TOAST table");
        ttc.externalize_with(attribute, |value| inner.save_datum(value));
    }
}

impl Toasting<'_> {
    /// `toast_save_datum()` for an insert: the chunks go to our writer and spool.
    fn save_datum(&mut self, value: toast::Varlena) -> Datum {
        let view = value.view();
        let toastrelid = self.toastrel.oid();
        if self.ids.is_spent() {
            self.refill_ids();
        }
        let valueid = Oid::from(self.ids.take());
        toast::advance_oid_counter();
        let desc = self.toastrel.descr();
        let mut chunk = ChunkBuf::new();
        let mut t_values = [
            Datum::from(valueid.to_u32()),
            Datum::from(0i32),
            Datum::from(0usize),
        ];
        let t_isnull = [false; 3];
        for (seq, data) in view.data.chunks(TOAST_MAX_CHUNK_SIZE).enumerate() {
            pgrx::check_for_interrupts!();
            t_values[1] = Datum::from(seq as i32);
            t_values[2] = chunk.fill(data);
            let toasttup = Tuple::form(desc, &t_values, &t_isnull);
            self.writer.add(toasttup);
            self.spools.spool(toasttup);
            toasttup.free();
        }
        toast::toast_pointer_datum(view.rawsize, view.extinfo, valueid, toastrelid)
    }

    /// The window ran to its end, an existing chunk_id or 2^32: past the
    /// existing ones, or on to the next window.  The index's runs are not
    /// sorted (spool.rs): one ends where the chunk_ids go down.
    #[cold]
    fn refill_ids(&mut self) {
        loop {
            match self.ids.advance(&mut self.existing) {
                Advance::Up => return,
                Advance::Down => return self.spools.flush_run(),
                Advance::Spent => {}
            }
            let w = match &mut self.source {
                // alone, the ask waits only once the ring is swept
                IdSource::Own(s) => s
                    .pool
                    .ask(0, &mut s.existing)
                    .unwrap_or_else(|| wait_for_free_chunk_ids(self.toastrel.oid())),
                IdSource::Leader { ex, leader } => {
                    chunk_ids::ask_header(ex);
                    latch::set(*leader);
                    loop {
                        if let Some(w) = chunk_ids::read_given(ex) {
                            break w;
                        }
                        latch::wait_mine(None);
                    }
                }
            };
            if w.may_skip && self.existing.is_none() {
                self.existing = Some(ToastIndexIds::open(self.spools.indexes.find(self.toastidx)));
            }
            self.ids.set_window(w);
        }
    }
}
