//! The parallel build of the B-trees (notes/T5.md 2, 5): once every process
//! has written its runs, the processes of the pool (or the single process)
//! take jobs "index i, range r" from a shared counter, merge the range's
//! runs and write its subtree, leaves up to the range's own root, into
//! pages they claim in extents from the index's shared block counter.  The
//! last page of every level of a range carries the range's pivot as its
//! high key (the next range's keys are all >= it), so no range waits for
//! another; the last range carries none.  The leader then joins the
//! subtrees (link.rs), and takes the high key off the last one with entries
//! when the ranges after it got none.
//!
//! Shared area (`estimate`): a `Phase` header, one `IndexBuild` per index
//! of the table and of its TOAST table, and one `RangeDone` per index and
//! range.  The workers write their pages through `smgrwritev`, logged with
//! `log_newpages` when the index needs WAL, as smgr_bulk does, and start no
//! write-back of them: it would wait in the block layer beside the leader's
//! fsyncs of the heap (git_task 021).

use std::cell::RefCell;
use std::mem::size_of;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::btbuild::WriteState;
use crate::dups::GroupSink;
use crate::keycmp::{KeyCompare, Keyed};
use crate::pg::btree::{
    self, BulkPage, IndexRel, IndexTuple, InsertKey, ItemPointerData, OldIndex, BTREE_METAPAGE,
};
use crate::pg::error;
use crate::pg::index::OpenIndexes;
use crate::pg::latch::{self, LatchAddr};
use crate::pg::page::maxalign;
use crate::pg::pgtry::try_pg;
use crate::pg::relation::{BlockNumber, Rel, RelFileLocator};
use crate::pg::smgr::Smgr;
use crate::pg::xlog;
use crate::runs::RunFiles;
use crate::sample;
use crate::shm::{self, Pod};
use crate::spool;

/// Levels a subtree may have (a B-tree of 2^32 pages has fewer).
pub const MAX_LEVELS: usize = 16;
/// Pages gathered before a write (and one WAL record).
const BATCH: usize = 32;

/// The phase's header.
#[repr(C)]
pub struct Phase {
    /// processes that closed their spools (their runs are complete)
    pub loaded: AtomicU32,
    /// open: the indexes have their new files; take jobs, with the leader's
    /// combo command IDs (a segment's handle, `loaded_and_wait`)
    pub go: ppbl_ring::pool::Handover,
    /// the next job: range `job % nranges` of the `job / nranges`th build in
    /// `work`'s order (`ppbl_ring::follow::order_builds`)
    pub next_job: AtomicU32,
    /// builds whose duplicates the leader resolved (notes/T5.md 7): a job of
    /// such a build of rank r waits for `resolved` to reach r
    pub resolved: AtomicU32,
    /// key ranges: what the sample gave (M with pivots, else 1); the area
    /// holds results for this many per index
    pub nranges: u32,
    /// indexes of the table, then of the TOAST table
    pub nindexes: u32,
    pub ntoast_indexes: u32,
    pub extent_blocks: u32,
    /// 1: VERIFY_INDEX_ORDER (`build_range`)
    pub verify_order: u32,
    /// the pool's processes (notes/T5.md 11.3 5): the N loading, then the
    /// merge-only ones up to max(N, M)
    pub nprocesses: u32,
    /// what a job may hold to read its runs (`set_merge_bytes`)
    pub merge_bytes: u64,
    /// the jobs that merged a range, for the stage line (`summary`): how
    /// many, the fewest and most runs one merged, the fewest and most inputs
    /// it merged them as (runs that follow one another one), the most bytes
    /// one held to read them (`Merge::window`: not the buffers read ahead),
    /// their time in µs in all and at most
    pub jobs: AtomicU32,
    pub runs_min: AtomicU32,
    pub runs_max: AtomicU32,
    pub inputs_min: AtomicU32,
    pub inputs_max: AtomicU32,
    pub window_max: AtomicU64,
    pub job_us: AtomicU64,
    pub job_max_us: AtomicU64,
    /// the longest job's index and range (written with `job_max_us`, not atomically with it)
    pub job_max_index: AtomicU32,
    pub job_max_range: AtomicU32,
    /// the jobs' time reading their runs' entries from the streams, in µs in all
    pub read_us: AtomicU64,
    /// the jobs' time merging inputs first, in µs, and the entries' bytes
    /// they wrote, in all (`runs::Merge::premerged`)
    pub premerge_us: AtomicU64,
    pub premerge_bytes: AtomicU64,
}

// SAFETY: repr(C), all-zero valid.
unsafe impl Pod for Phase {}

/// One index's build, written by the leader before `go`.
#[repr(C)]
pub struct IndexBuild {
    /// the new file
    pub locator: RelFileLocator,
    /// the old file, whose leaves every range's job merges with its runs
    /// (relNumber 0: none)
    pub old_locator: RelFileLocator,
    /// 1: a B-tree built from runs here; 0: built by the leader (or not a B-tree)
    pub ranged: u32,
    /// 1: equal keys are an ERROR in the merge (a unique index with DUPLICATE_ERRORS = 0)
    pub unique: u32,
    /// 1: the jobs hand the groups of equal keys to the leader, which
    /// resolves them once the build's jobs are done, in `rank` order
    pub resolve: u32,
    pub rank: u32,
    pub done_jobs: AtomicU32,
    pub needs_wal: u32,
    /// the next block an extent starts at (the metapage is block 0)
    pub next_block: AtomicU32,
    /// 1 while a process extends the file
    pub extend_lock: AtomicU32,
}

// SAFETY: repr(C), all-zero valid.
unsafe impl Pod for IndexBuild {}

/// What a range's builder leaves for the leader.
#[repr(C)]
pub struct RangeDone {
    pub nlevels: u32,
    pub first: [BlockNumber; MAX_LEVELS],
    pub last: [BlockNumber; MAX_LEVELS],
}

// SAFETY: repr(C), all-zero valid (no entries).
unsafe impl Pod for RangeDone {}

/// One process of the pool, for the leader.
#[repr(C)]
pub struct Proc {
    /// its latch (`LatchAddr`), set when it starts: `go` and `resolved_one` wake it
    pub latch: AtomicUsize,
    /// groups of duplicates it wrote to its file (dups.rs)
    pub dup_groups: AtomicU64,
    /// when it closed its runs and when it left the wait for `go` (unix ns;
    /// 0 until then): the stage line's per-process skew before the merge
    pub runs_done_ns: AtomicU64,
    pub merge_begun_ns: AtomicU64,
}

// SAFETY: repr(C), all-zero valid, every field atomic.
unsafe impl Pod for Proc {}

/// Bytes of the shared area.
pub fn estimate(
    nindexes: usize,
    ntoast_indexes: usize,
    nranges: usize,
    nprocesses: usize,
) -> usize {
    let n = nindexes + ntoast_indexes;
    maxalign(
        size_of::<Phase>() + n * size_of::<IndexBuild>() + n * nranges * size_of::<RangeDone>(),
    ) + nprocesses * size_of::<Proc>()
}

pub fn phase(region: shm::Region) -> &'static Phase {
    shm::view::<Phase>(region.sub(0, size_of::<Phase>()).bytes())
}

/// The leader, before the workers start: the counts; the rest at `start`.
pub fn init(
    region: shm::Region,
    nindexes: usize,
    ntoast_indexes: usize,
    nranges: usize,
    extent_blocks: u32,
    nprocesses: usize,
    verify_order: bool,
) {
    let p = shm::zeroed::<Phase>(region.sub(0, size_of::<Phase>()).bytes_mut());
    p.nranges = nranges as u32;
    p.nindexes = nindexes as u32;
    p.ntoast_indexes = ntoast_indexes as u32;
    p.extent_blocks = extent_blocks;
    p.verify_order = verify_order as u32;
    p.nprocesses = nprocesses as u32;
    p.runs_min.store(u32::MAX, Ordering::Relaxed);
    p.inputs_min.store(u32::MAX, Ordering::Relaxed);
    let procs = procs_region(region);
    shm::zeroed_slice::<Proc>(procs.bytes_mut(), nprocesses);
}

/// The processes that run, before they start: fewer than `init` was given
/// when the pool could not register them all.
pub fn set_processes(region: shm::Region, nprocesses: usize) {
    shm::view_mut::<Phase>(region.sub(0, size_of::<Phase>()).bytes_mut()).nprocesses =
        nprocesses as u32;
}

/// What a job may hold to read its runs (MERGE_RANGE_BYTES), after `init`.
pub fn set_merge_bytes(region: shm::Region, bytes: usize) {
    shm::view_mut::<Phase>(region.sub(0, size_of::<Phase>()).bytes_mut()).merge_bytes =
        bytes as u64;
}

fn procs_region(region: shm::Region) -> shm::Region {
    let p = phase(region);
    // the results are 4-aligned, the processes' atomics 8-aligned
    let start = maxalign(
        size_of::<Phase>()
            + nbuilds(region) * size_of::<IndexBuild>()
            + nbuilds(region) * p.nranges as usize * size_of::<RangeDone>(),
    );
    region.sub(start, p.nprocesses as usize * size_of::<Proc>())
}

/// Process `w` of the pool.
pub fn proc(region: shm::Region, w: usize) -> &'static Proc {
    let r = procs_region(region).sub(w * size_of::<Proc>(), size_of::<Proc>());
    shm::view::<Proc>(r.bytes())
}

/// A process at its start: its latch for the leader.
pub fn register(region: shm::Region, w: usize, latch: LatchAddr) {
    proc(region, w)
        .latch
        .store(latch.to_usize(), Ordering::Release);
}

/// The latches of every process (all registered once `loaded` reached them).
pub fn latches(region: shm::Region) -> Vec<LatchAddr> {
    (0..phase(region).nprocesses as usize)
        .map(|w| LatchAddr::from_usize(proc(region, w).latch.load(Ordering::Acquire)))
        .collect()
}

/// Every process's `runs_done_ns`, then every process's `merge_begun_ns`.
pub fn stamps(region: shm::Region) -> (Vec<u64>, Vec<u64>) {
    let procs = 0..phase(region).nprocesses as usize;
    let of = |f: fn(&Proc) -> &AtomicU64| {
        procs
            .clone()
            .map(|w| f(proc(region, w)).load(Ordering::Relaxed))
            .collect::<Vec<u64>>()
    };
    (of(|p| &p.runs_done_ns), of(|p| &p.merge_begun_ns))
}

fn nbuilds(region: shm::Region) -> usize {
    let p = phase(region);
    (p.nindexes + p.ntoast_indexes) as usize
}

fn builds_region(region: shm::Region) -> shm::Region {
    region.sub(
        size_of::<Phase>(),
        nbuilds(region) * size_of::<IndexBuild>(),
    )
}

fn builds(region: shm::Region) -> &'static [IndexBuild] {
    shm::view_slice::<IndexBuild>(builds_region(region).bytes(), nbuilds(region))
}

fn builds_mut(region: shm::Region) -> &'static mut [IndexBuild] {
    shm::view_slice_mut::<IndexBuild>(builds_region(region).bytes_mut(), nbuilds(region))
}

fn done_region(region: shm::Region, index: usize, range: usize) -> shm::Region {
    let start = size_of::<Phase>() + nbuilds(region) * size_of::<IndexBuild>();
    let nranges = phase(region).nranges as usize;
    let at = start + (index * nranges + range) * size_of::<RangeDone>();
    region.sub(at, size_of::<RangeDone>())
}

/// `(index, range)`'s result; `index` counts the TOAST table's after the table's.
pub fn done(region: shm::Region, index: usize, range: usize) -> &'static RangeDone {
    shm::view::<RangeDone>(done_region(region, index, range).bytes())
}

fn done_mut(region: shm::Region, index: usize, range: usize) -> &'static mut RangeDone {
    shm::view_mut::<RangeDone>(done_region(region, index, range).bytes_mut())
}

/// The leader: index `index` (the table's, then the TOAST table's) is built
/// from runs under its new file `locator`, merged with the leaves of `old`
/// when there is one; block 0 is left for the metapage.
pub fn start_index(
    region: shm::Region,
    index: usize,
    locator: RelFileLocator,
    old: Option<RelFileLocator>,
    unique: bool,
    resolve_rank: Option<u32>,
    needs_wal: bool,
) {
    let b = &mut builds_mut(region)[index];
    b.locator = locator;
    if let Some(old) = old {
        b.old_locator = old;
    }
    b.ranged = 1;
    b.unique = unique as u32;
    if let Some(rank) = resolve_rank {
        b.resolve = 1;
        b.rank = rank;
    }
    b.needs_wal = needs_wal as u32;
    b.next_block.store(BTREE_METAPAGE + 1, Ordering::Relaxed);
}

pub fn build(region: shm::Region, index: usize) -> &'static IndexBuild {
    &builds(region)[index]
}

/// The leader: the builds are set up; the workers may take jobs, with its
/// combo command IDs in the segment `combo_cids`.
pub fn go(region: shm::Region, combo_cids: u32, worker_latches: impl Iterator<Item = LatchAddr>) {
    phase(region).go.open(combo_cids);
    for l in worker_latches {
        latch::set(l);
    }
}

/// Pages of one builder: claimed in extents from the index's counter (the
/// file extended with zero pages under the lock, in order), written in
/// batches through smgr, WAL-logged first when the index needs it.
pub struct ExtentWriter {
    smgr: Smgr,
    needs_wal: bool,
    build: &'static IndexBuild,
    extent_blocks: u32,
    /// the current extent's next free block and its end
    next: BlockNumber,
    end: BlockNumber,
    pending: Vec<(BlockNumber, BulkPage)>,
    free: Vec<BulkPage>,
    checksums: bool,
}

impl ExtentWriter {
    pub fn open(
        region: shm::Region,
        index: usize,
        backend: pgrx::pg_sys::ProcNumber,
    ) -> ExtentWriter {
        let build = &builds(region)[index];
        ExtentWriter {
            smgr: Smgr::open(build.locator, backend),
            needs_wal: build.needs_wal != 0,
            build,
            extent_blocks: phase(region).extent_blocks,
            next: 0,
            end: 0,
            pending: Vec::with_capacity(BATCH),
            free: Vec::new(),
            checksums: xlog::data_checksums_enabled(),
        }
    }

    /// The next extent, extended in the file under the lock.
    fn claim(&mut self) {
        let b = self.build;
        while b
            .extend_lock
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            // the holder is in one smgrzeroextend; a holder that failed in it let go
            pgrx::check_for_interrupts!();
            std::hint::spin_loop();
        }
        let start = b.next_block.fetch_add(self.extent_blocks, Ordering::AcqRel);
        let extended = try_pg(|| self.smgr.zeroextend(start, self.extent_blocks as usize));
        b.extend_lock.store(0, Ordering::Release);
        if let Err(caught) = extended {
            caught.rethrow();
        }
        self.next = start;
        self.end = start + self.extent_blocks;
    }

    /// Write the pending pages: logged (when WAL), checksummed, and out in
    /// runs of consecutive blocks.
    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        self.pending.sort_by_key(|(b, _)| *b);
        if self.needs_wal {
            let blknos: Vec<BlockNumber> = self.pending.iter().map(|(b, _)| *b).collect();
            let pages: Vec<pgrx::pg_sys::Page> =
                self.pending.iter().map(|(_, p)| p.page()).collect();
            xlog::log_newpages(self.build.locator, &blknos, &pages);
        }
        if self.checksums {
            for (b, p) in self.pending.iter_mut() {
                p.set_checksum_inplace(*b);
            }
        }
        // consecutive blocks within one segment file: smgrwritev takes no more
        let (pending, smgr) = (&self.pending, &self.smgr);
        ppbl_ring::pages::write_runs(
            pending.len(),
            |k| pending[k].0,
            pgrx::pg_sys::RELSEG_SIZE,
            |start, run| {
                let pages: Vec<BulkPage> = pending[run].iter().map(|(_, p)| *p).collect();
                smgr.write(start, &pages);
            },
        );
        for (_, p) in self.pending.drain(..) {
            self.free.push(p);
        }
    }

    /// The page at `blkno` to change and write again: taken back from the
    /// pending writes when it is still there, else read from the file.
    pub fn take(&mut self, blkno: BlockNumber) -> BulkPage {
        if let Some(i) = self.pending.iter().position(|(b, _)| *b == blkno) {
            return self.pending.swap_remove(i).1;
        }
        let mut page = self.get_buf();
        self.smgr.read(blkno, &mut page);
        page
    }

    /// Written out and closed.
    pub fn close(mut self) {
        self.flush();
        for p in self.free {
            p.free();
        }
        self.smgr.close();
    }

    /// A zeroed page buffer.
    pub fn get_buf(&mut self) -> BulkPage {
        let mut page = self.free.pop().unwrap_or_else(BulkPage::alloc);
        page.zero();
        page
    }

    /// The block number the next page goes to.
    pub fn alloc_block(&mut self) -> BlockNumber {
        if self.next == self.end {
            self.claim();
        }
        let b = self.next;
        self.next += 1;
        b
    }

    /// The finished page to its block; the buffer is the writer's again.
    pub fn write(&mut self, blkno: BlockNumber, page: BulkPage) {
        self.pending.push((blkno, page));
        if self.pending.len() >= BATCH {
            self.flush();
        }
    }
}

/// What a process brings to the merge phase besides the runs: where a job's
/// groups of duplicates go (dups.rs), the leader's latch to set after a job
/// (a worker), and what to do when a build's last job is done (the leader's
/// own process, which does the leader's part of `follow` itself).
pub struct Jobs<'a> {
    pub sink: &'a mut GroupSink<'a>,
    pub leader_latch: Option<LatchAddr>,
    pub after_build: Option<&'a mut dyn FnMut(usize)>,
}

/// A process's share of the merge phase: jobs until none is left.
pub fn work(
    region: shm::Region,
    rel: &Rel,
    toastrel: Option<&Rel>,
    files: &RunFiles,
    toast_files: Option<&RunFiles>,
    pivots: &sample::Pivots,
    jobs: &mut Jobs,
) {
    let p = phase(region);
    let nranges = p.nranges as usize;
    let ntoast = p.ntoast_indexes as usize;
    let njobs = nbuilds(region) * nranges;
    let indexes = OpenIndexes::open(rel);
    let toast_indexes = toastrel.map(OpenIndexes::open);
    let ranges: Vec<Option<usize>> = (0..nbuilds(region))
        .map(|i| {
            let b = build(region, i);
            (i >= ntoast && b.ranged != 0 && b.resolve == 0).then(|| {
                let ps = pivots.of(i - ntoast);
                let n = ps.len() + 1;
                for pv in ps {
                    pv.free();
                }
                n
            })
        })
        .collect();
    let order = ppbl_ring::follow::order_builds(&ranges);
    loop {
        let job = p.next_job.fetch_add(1, Ordering::AcqRel) as usize;
        if job >= njobs {
            break;
        }
        let (i, r) = (order[job / nranges], job % nranges);
        let b = build(region, i);
        if b.ranged != 0 {
            // the builds the leader resolves go one at a time (notes/T5.md 7)
            if b.resolve != 0 {
                while p.resolved.load(Ordering::Acquire) < b.rank {
                    latch::wait_mine(Some(10));
                    pgrx::check_for_interrupts!();
                }
            }
            // the TOAST table's indexes come first, with no pivots (one range)
            let (heap, opened, files, local_i) = if i < ntoast {
                (
                    toastrel.expect("the TOAST table"),
                    toast_indexes.as_ref().expect("its indexes"),
                    toast_files.expect("its run files"),
                    i,
                )
            } else {
                (rel, &indexes, files, i - ntoast)
            };
            let index = opened.index(local_i).expect("an open index");
            let cmp = KeyCompare::new(index);
            let range_pivots = if i < ntoast {
                Vec::new()
            } else {
                pivots.of(local_i)
            };
            // a range beyond the pivots (none for the TOAST index) was cut nothing
            if r <= range_pivots.len() {
                let low = (r > 0).then(|| range_pivots[r - 1]);
                let high = range_pivots.get(r).copied();
                let runs = (!files.has_unranged_workers()).then(|| files.slices(local_i, r).0);
                let began = Instant::now();
                let read = files.read_time();
                let (levels, window, source_runs) = build_range(
                    region,
                    i,
                    heap,
                    index,
                    &cmp,
                    files,
                    local_i,
                    r,
                    low,
                    high,
                    &mut *jobs.sink,
                );
                note_job(
                    p,
                    (i, r),
                    runs.unwrap_or(source_runs),
                    window as u64,
                    began.elapsed(),
                    files.read_time() - read,
                );
                let d = done_mut(region, i, r);
                d.nlevels = levels.len() as u32;
                for (l, (first, last)) in levels.iter().enumerate() {
                    d.first[l] = *first;
                    d.last[l] = *last;
                }
            }
            for pv in range_pivots {
                pv.free();
            }
        }
        let done = b.done_jobs.fetch_add(1, Ordering::AcqRel) as usize + 1;
        if let Some(l) = jobs.leader_latch {
            latch::set(l);
        }
        if done == nranges {
            if let Some(f) = jobs.after_build.as_mut() {
                f(i);
            }
        }
    }
    if let Some(t) = toast_indexes {
        t.close();
    }
    indexes.close();
}

/// Job `(index, range)`'s runs, bytes held to read them, time and time
/// reading its runs into the phase's totals.
fn note_job(
    p: &Phase,
    job: (usize, usize),
    runs: usize,
    bytes: u64,
    took: Duration,
    read: Duration,
) {
    let us = took.as_micros() as u64;
    p.read_us
        .fetch_add(read.as_micros() as u64, Ordering::Relaxed);
    p.jobs.fetch_add(1, Ordering::Relaxed);
    p.runs_min.fetch_min(runs as u32, Ordering::Relaxed);
    p.runs_max.fetch_max(runs as u32, Ordering::Relaxed);
    p.window_max.fetch_max(bytes, Ordering::Relaxed);
    p.job_us.fetch_add(us, Ordering::Relaxed);
    if p.job_max_us.fetch_max(us, Ordering::Relaxed) < us {
        p.job_max_index.store(job.0 as u32, Ordering::Relaxed);
        p.job_max_range.store(job.1 as u32, Ordering::Relaxed);
    }
}

/// The jobs that merged a range, for the stage line (notes/T5.md 10).
#[derive(Clone, Copy, Default)]
pub struct Summary {
    pub jobs: u32,
    pub runs_min: u32,
    pub runs_max: u32,
    pub inputs_min: u32,
    pub inputs_max: u32,
    pub avg_secs: f64,
    pub max_secs: f64,
    /// what the jobs spent reading their runs, in all
    pub read_secs: f64,
    /// the longest job: its index (the area's numbering) and range
    pub max_job: (u32, u32),
    /// the most one job held to read its runs (`runs::Merge::window`)
    pub window_bytes: u64,
    /// what the jobs spent merging inputs first, and the bytes they wrote
    pub premerge_secs: f64,
    pub premerge_bytes: u64,
}

pub fn summary(region: shm::Region) -> Summary {
    let p = phase(region);
    let jobs = p.jobs.load(Ordering::Relaxed);
    let runs_max = p.runs_max.load(Ordering::Relaxed);
    let inputs_max = p.inputs_max.load(Ordering::Relaxed);
    Summary {
        jobs,
        // u32::MAX until a job: no job, no runs
        runs_min: p.runs_min.load(Ordering::Relaxed).min(runs_max),
        runs_max,
        inputs_min: p.inputs_min.load(Ordering::Relaxed).min(inputs_max),
        inputs_max,
        avg_secs: p.job_us.load(Ordering::Relaxed) as f64 / 1e6 / jobs.max(1) as f64,
        max_secs: p.job_max_us.load(Ordering::Relaxed) as f64 / 1e6,
        read_secs: p.read_us.load(Ordering::Relaxed) as f64 / 1e6,
        max_job: (
            p.job_max_index.load(Ordering::Relaxed),
            p.job_max_range.load(Ordering::Relaxed),
        ),
        window_bytes: p.window_max.load(Ordering::Relaxed),
        premerge_secs: p.premerge_us.load(Ordering::Relaxed) as f64 / 1e6,
        premerge_bytes: p.premerge_bytes.load(Ordering::Relaxed),
    }
}

/// The leader of a pool during the phase: for each build of `order`, once
/// its jobs are done, `after_build` (the TOAST indexes joined, a build's
/// duplicates resolved); `built` for every build once its jobs are done
/// (the write-back started of one written outside the WAL), until all are.
pub fn follow(
    region: shm::Region,
    order: impl IntoIterator<Item = usize>,
    check: impl Fn(),
    after_build: impl FnMut(usize),
    built: impl FnMut(usize),
) {
    let nranges = phase(region).nranges;
    ppbl_ring::follow::follow_builds(
        nbuilds(region),
        order,
        |i| build(region, i).done_jobs.load(Ordering::Acquire) >= nranges,
        || {
            check();
            latch::wait_mine(Some(10));
        },
        after_build,
        built,
    );
}

/// A build's duplicates are resolved: the build of the next rank may go on.
pub fn resolved_one(region: shm::Region, worker_latches: impl Iterator<Item = LatchAddr>) {
    phase(region).resolved.fetch_add(1, Ordering::AcqRel);
    for l in worker_latches {
        latch::set(l);
    }
}

/// The old index's leaves from its first entry at or above `low` (all of
/// them without one), skipping the entries `below_low`: the reader and
/// that entry (`None`: no entry there).
fn open_old(
    index: IndexRel,
    locator: RelFileLocator,
    cmp: &KeyCompare,
    low: Option<IndexTuple>,
    below_low: impl Fn(IndexTuple) -> bool,
) -> (OldIndex, Option<IndexTuple>) {
    let (mut old, has_items) = match low {
        Some(lo) => OldIndex::open_at(index, locator, |sep| cmp.separator_at_or_below(sep, lo)),
        None => OldIndex::open(index, locator),
    };
    let mut first = has_items.then(|| old.next_item()).flatten();
    if low.is_some() {
        // the leaf descended to starts below `low`: skip, over pages too
        while first.is_some_and(&below_low) {
            first = old.next_item();
        }
    }
    (old, first)
}

/// VERIFY_INDEX_ORDER: `t`, the next entry for the leaves of the range
/// [`low`, `high`), against the one before it (`prev`, a copy kept here;
/// empty before the first) as the index's comparators order them, or the
/// end (`None`) against `high`.  An ERROR when they disagree.
pub fn check_order(
    cmp: &KeyCompare,
    index: IndexRel,
    prev: &mut Vec<u64>,
    t: Option<IndexTuple>,
    low: Option<IndexTuple>,
    high: Option<IndexTuple>,
) {
    use std::cmp::Ordering::Less;
    let last = (!prev.is_empty())
        .then(|| IndexTuple::at(shm::view_slice_bytes::<u64, 8>(prev).as_flattened()));
    let tid = |t: IndexTuple| {
        let h = t.heap_tid();
        format!("({},{})", btree::block_number(h), h.ip_posid)
    };
    let disorder = match (last, t) {
        (None, Some(t)) => low
            .filter(|lo| cmp.compare_keys(t, *lo) == Less)
            .map(|_| format!("the range's first entry {} is below its low pivot", tid(t))),
        (Some(p), Some(t)) => {
            (cmp.compare(p, t) != Less).then(|| format!("the entry {} follows {}", tid(t), tid(p)))
        }
        (Some(p), None) => high.filter(|h| cmp.compare_keys(p, *h) != Less).map(|_| {
            format!(
                "the range's last entry {} is not below its high pivot",
                tid(p)
            )
        }),
        (None, None) => None,
    };
    if let Some(detail) = disorder {
        error::raise_with_detail(
            pgrx::PgSqlErrorCode::ERRCODE_INTERNAL_ERROR,
            format!(
                "index \"{}\": an entry for its leaves is out of its comparators' order (VERIFY_INDEX_ORDER)",
                btree::relation_name(index)
            ),
            detail,
        );
    }
    if let Some(t) = t {
        let image = t.image();
        prev.clear();
        prev.extend(image.chunks(8).map(|c| {
            let mut word = [0u8; 8];
            word[..c.len()].copy_from_slice(c);
            u64::from_ne_bytes(word)
        }));
    }
}

/// One job: the merge of range `r`'s runs (and the old index's entries from
/// `low` up to `high`, when there is an old index) into a subtree, with
/// `high` as its high key (the last range has none; the join takes it off
/// the last subtree when the ranges after it have no entries), and the
/// bytes held to read the runs (`Merge::window`).
/// A build the leader resolves hands its groups of equal keys to `sink`.
#[allow(clippy::too_many_arguments)]
fn build_range(
    region: shm::Region,
    build_no: usize,
    heap: &Rel,
    index: IndexRel,
    cmp: &KeyCompare,
    files: &RunFiles,
    local_i: usize,
    r: usize,
    low: Option<IndexTuple>,
    high: Option<IndexTuple>,
    sink: &mut GroupSink<'_>,
) -> (Vec<(BlockNumber, BlockNumber)>, usize, usize) {
    let b = build(region, build_no);
    let unique = (b.unique != 0).then(|| spool::unique_of(index));
    let budget = phase(region).merge_bytes as usize;
    let mut runs = files.merge_within(local_i, r..r + 1, cmp, unique, budget);
    if files.has_unranged_workers() {
        runs.set_bounds(low, high);
    }
    let old_locator = b.old_locator;
    // memcomparable keys: the bounds' keys, and the current old entry's key
    // and heap TID, which it compares with as a run's entry
    let mem = cmp.memkey_unavailable().is_none();
    let key_of = |t: Option<IndexTuple>| {
        let mut key = Vec::new();
        if let (true, Some(t)) = (mem, t) {
            cmp.memkey_of(t, false, &mut key);
        }
        key
    };
    let (low_key, high_key) = (key_of(low), key_of(high));
    let old_key = RefCell::new(Vec::new());
    // `t` against `bound` (its key in `bound_key`): Less when below it
    let against = |t: IndexTuple, bound: IndexTuple, bound_key: &[u8]| {
        if mem {
            let mut key = old_key.borrow_mut();
            cmp.memkey_of(t, true, &mut key);
            key.as_slice().cmp(bound_key)
        } else {
            cmp.compare_keys(t, bound)
        }
    };
    let in_range = |t: Option<IndexTuple>| match (t, high) {
        (Some(t), Some(h)) if against(t, h, &high_key) != std::cmp::Ordering::Less => None,
        (Some(t), None) if mem => {
            cmp.memkey_of(t, true, &mut old_key.borrow_mut());
            Some(t)
        }
        _ => t,
    };
    let (mut old, mut old_next) = if old_locator.relNumber != pgrx::pg_sys::Oid::INVALID {
        let below_low =
            |t| low.is_some_and(|lo| against(t, lo, &low_key) == std::cmp::Ordering::Less);
        let (old, first) = open_old(index, old_locator, cmp, low, below_low);
        (Some(old), in_range(first))
    } else {
        (None, None)
    };
    let mut run_next = runs.next_entry();
    // the two inputs merged: a run's entry first among equals, as pg_bulkload's
    // _bt_mergeload.  An entry stays valid until its input is advanced, so the
    // input that gave the last entry is advanced on the next call, not before.
    let mut gave: Option<bool> = None; // Some(true): the last entry was a run's
                                       // a build the leader resolves: the groups of equal keys (dups.rs), told
                                       // from the previous entry, kept as a copy since an input's entry lives
                                       // only until that input is advanced (as _bt_mergeload copies its entries)
    let resolve = b.resolve != 0;
    let nulls_not_distinct = index.nulls_not_distinct();
    let mut prev: Option<(IndexTuple, Option<usize>)> = None;
    let mut prev_keys: Vec<u8> = Vec::new();
    // the open group: empty between groups
    let mut group_new: Vec<(usize, ItemPointerData)> = Vec::new();
    let mut group_old: Vec<ItemPointerData> = Vec::new();
    let mut ordered_new = Vec::new();
    let mut emit = |new: &mut [(usize, ItemPointerData)], old: &[ItemPointerData]| {
        // TIDs increase within each worker's input, including across its runs.
        // Keep the B-tree's physical TID order; restore input order only for
        // the duplicate resolver, since workers can claim extents out of order.
        ppbl_ring::duplicates::input_order(new, &mut ordered_new);
        sink(build_no, &ordered_new, old);
    };
    let mut next = || {
        match gave {
            Some(true) => run_next = runs.next_entry(),
            Some(false) => old_next = in_range(old.as_mut().and_then(|o| o.next_item())),
            None => {}
        }
        // empty unless the keys are memcomparable
        let old_keys = old_key.borrow();
        let from_run = match (run_next, old_next) {
            (None, None) => {
                if !(group_new.is_empty() && group_old.is_empty()) {
                    emit(&mut group_new, &group_old);
                }
                if let Some((p, _)) = prev.take() {
                    p.free();
                }
                return None;
            }
            (Some(a), Some(b)) => {
                let b = Keyed {
                    tuple: b,
                    keys: &old_keys,
                };
                cmp.compare_keyed(a, b) != std::cmp::Ordering::Greater
            }
            (Some(_), None) => true,
            (None, Some(_)) => false,
        };
        gave = Some(from_run);
        let worker = (resolve && from_run).then(|| runs.worker());
        let e = if from_run {
            run_next.expect("an entry")
        } else {
            Keyed {
                tuple: old_next.expect("an entry"),
                keys: &old_keys,
            }
        };
        if resolve {
            if let Some((p, p_run)) = prev {
                let p_keyed = Keyed {
                    tuple: p,
                    keys: &prev_keys,
                };
                let equal = cmp
                    .equal_keyed(p_keyed, e)
                    .is_some_and(|hasnull| !hasnull || nulls_not_distinct);
                if equal {
                    if group_new.is_empty() && group_old.is_empty() {
                        if let Some(w) = p_run {
                            group_new.push((w, p.tid()));
                        } else {
                            group_old.push(p.tid());
                        }
                    }
                    if let Some(w) = worker {
                        group_new.push((w, e.tuple.tid()));
                    } else {
                        group_old.push(e.tuple.tid());
                    }
                } else if !(group_new.is_empty() && group_old.is_empty()) {
                    emit(&mut group_new, &group_old);
                    group_new.clear();
                    group_old.clear();
                }
                p.free();
            }
            prev_keys.clear();
            prev_keys.extend_from_slice(e.keys);
            prev = Some((e.tuple.copy(), worker));
        }
        Some(e.tuple)
    };
    let mut wstate = WriteState {
        heap,
        index,
        sink: ExtentWriter::open(region, build_no, btree::backend_of(index)),
        inskey: InsertKey::make(index),
    };
    // the page states live in this frame: an ERROR inside the load longjmps to
    // this try and is rethrown as a panic, so they are dropped on the way up
    let mut state = None;
    let isunique = index.is_unique();
    let verify = mem && phase(region).verify_order != 0;
    let mut prev_entry = Vec::new();
    let mut checked = || {
        let t = next();
        if verify {
            check_order(cmp, index, &mut prev_entry, t, low, high);
        }
        t
    };
    let loaded = try_pg(|| {
        wstate.load_from(&mut checked, isunique, &mut state);
        wstate.finish_subtree(&mut state, high)
    });
    let levels = match loaded {
        Ok(s) => s,
        Err(caught) => caught.rethrow(),
    };
    wstate.sink.close();
    if let Some(old) = old {
        old.close();
    }
    let (p, inputs) = (phase(region), runs.inputs() as u32);
    p.inputs_min.fetch_min(inputs, Ordering::Relaxed);
    p.inputs_max.fetch_max(inputs, Ordering::Relaxed);
    let (took, bytes) = runs.premerged();
    p.premerge_us
        .fetch_add(took.as_micros() as u64, Ordering::Relaxed);
    p.premerge_bytes.fetch_add(bytes, Ordering::Relaxed);
    (levels, runs.window(), runs.source_runs())
}

/// Every process closed its spools (a merge-only process has none and
/// counts at once): the loading workers' runs are complete.
pub fn all_loaded(region: shm::Region) -> bool {
    let p = phase(region);
    p.loaded.load(Ordering::Acquire) >= p.nprocesses
}

/// The leader of a pool: wait until `all_loaded`.
pub fn wait_loaded(region: shm::Region, check: impl Fn()) {
    while !all_loaded(region) {
        check();
        latch::wait_mine(Some(10));
    }
}

/// A worker: its runs are complete; then wait for `go`, and take the
/// leader's combo command IDs it gave.
pub fn loaded_and_wait(region: shm::Region, leader_latch: LatchAddr) {
    let p = phase(region);
    p.loaded.fetch_add(1, Ordering::AcqRel);
    latch::set(leader_latch);
    let combo_cids = p.go.pass(|| {
        latch::wait_mine(Some(10));
        pgrx::check_for_interrupts!();
    });
    let seg = crate::pg::dsm::Segment::attach(combo_cids).expect("the leader's combo CIDs");
    crate::pg::xact::restore_combo_cid_state(seg.data());
    seg.detach();
}
