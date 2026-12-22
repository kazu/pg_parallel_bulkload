//! Heap pages written straight to the relation's data file by a load worker,
//! the way pg_bulkload's DIRECT writer does it, but with the block range
//! handed out in extents from a counter in shared memory so that N workers
//! write disjoint ranges of the same relation, and with the leader's
//! transaction ID stamped into the tuples.
//!
//! Contract:
//!  - The leader initialises the allocator with the relation's current block
//!    count while holding AccessExclusiveLock on the relation.  Nothing else
//!    may extend the relation while the writers run.
//!  - Every claimed extent is written completely: unused pages at the end of
//!    a worker's last extent become empty initialised pages, so the file has
//!    no holes.  The relation ends at `BlockAllocator::end` when all writers
//!    are closed.
//!  - Of WAL only a no-op record and the first page the load adds are
//!    written, both by the leader (notes/T4.md 7.1), and every page it
//!    appended when a crash recovery could replay an earlier truncation over
//!    them, as images read back from the file (load.rs,
//!    `log_pages_replay_could_cut`); the pages carry no LSN otherwise.
//!  - Every extent is covered by the leader's loadstatus file before any of
//!    its pages reaches the data file, as pg_bulkload's are.  That of a load
//!    into a temporary relation covers nothing (load.rs says why where it
//!    makes them), and its extents wait for nothing
//!    (`BlockAllocator::cover_all`).
//!  - For a permanent nonlocal relation, the leader's XID is in flushed WAL
//!    (a no-op record) before any writer runs (load.rs, next to the
//!    allocator's init, says why).
//!  - The writers close their segment files without fsync: the leader
//!    fsyncs the files the load wrote (`load_segments`) before its
//!    loadstatus file goes (a failure only a WARNING, and none of them with
//!    the `fsync` setting off, nor of a temporary relation, as in md.c).
//!
//! Page assembly follows pg_bulkload's DirectWriterInsert/flush_pages
//! (lib/writer_direct.c): PageInit, PageAddItem, the fillfactor reserve,
//! xmin/cmin stamped from values the leader took, checksums when the cluster
//! has them, pwrite(2) into the segment files.  pg_bulkload fsyncs a segment
//! file as it closes it; here every writer would wait for the other writers'
//! pages of the same file, and the leader syncs them while the merge runs
//! (as above).

use std::ffi::CString;
use std::ops::Deref;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use pgrx::pg_sys::INVALID_PROC_NUMBER;
use pgrx::PgSqlErrorCode;

use crate::loadstatus::LoadStatusFile;
use crate::pg::error;
use crate::pg::fd::{self, Fd};
use crate::pg::latch::{self, LatchAddr};
use crate::pg::page::{maxalign, Block, BLCKSZ, MAX_HEAP_TUPLE_SIZE};
use crate::pg::relation::{main_fork_path, BlockNumber, Rel, RelFileLocator};
use crate::pg::tuple::{CommandId, TransactionId, Tuple};
use crate::pg::xlog;
use crate::shm::Pod;

/// `RELSEG_SIZE`: blocks per segment file.
const RELSEG_SIZE: BlockNumber = pgrx::pg_sys::RELSEG_SIZE;
/// Start each extent's write-back right after its pwrite (`sync_file_range`,
/// as `pg_flush_data`), so the dirty pages do not pile up for the segment's
/// fsync.  At 1 GiB on 8 workers that fsync went from 3.2 s to 0.06 s per
/// worker while stage 1 and the wall did not move (notes/T5.md 10.7).  Off:
/// at 8 GiB on 16 workers the call was the writers' longest wait, 34% of
/// their time until placed in the block layer's writeback throttling, while
/// nothing needs the pages on disk before the load's end (git_task 021).
const FLUSH_EXTENT_AFTER_WRITE: bool = false;

/// The segment files of a relation a load wrote: the path of its first
/// segment file, and the number of the one the load began in.
pub type Segments = (String, BlockNumber);

/// The segment files of the loads into each relation, none temporary, that
/// began at the block given, to be fsynced one at a time
/// (`ppbl_ring::sync::each_segment`): from the one holding that block to the
/// last that exists; none with the `fsync` setting off
/// (`ppbl_ring::sync::segments_to_sync`).
pub fn load_segments(
    started: impl IntoIterator<Item = (RelFileLocator, BlockNumber)>,
) -> Vec<Segments> {
    let started = started
        .into_iter()
        .map(|(locator, block)| (relation_path(locator, INVALID_PROC_NUMBER), block));
    ppbl_ring::sync::segments_to_sync(started, RELSEG_SIZE, fd::fsync_enabled())
}

/// Open segment file `name` write-only, with fd.c on the backend's thread.
pub fn open_segment(name: &str) -> Result<Fd, i32> {
    let name = CString::new(name).expect("no NUL in the path");
    fd::basic_open_perm(&name, libc::O_WRONLY, 0)
}

/// Open segment file `name` write-only, with open(2) on a thread other than
/// the backend's.
pub fn open_segment_plain(name: &str) -> Result<Fd, i32> {
    let name = CString::new(name).expect("no NUL in the path");
    fd::open_plain(&name, libc::O_WRONLY)
}

/// The path of `locator`'s first segment file, as md.c names it.
pub fn relation_path(locator: RelFileLocator, backend: pgrx::pg_sys::ProcNumber) -> String {
    main_fork_path(locator, backend)
        .to_string_lossy()
        .into_owned()
}

const FIRST_PAGE_NOT_NEEDED: u32 = 0; // local or unlogged relation: pg_bulkload logs nothing
const FIRST_PAGE_PENDING: u32 = 1;
const FIRST_PAGE_REQUESTED: u32 = 2; // the image is in first_page
const FIRST_PAGE_LOGGED: u32 = 3; // first_page_lsn is set

/// The extents, and what pg_bulkload's recovery and WAL need of them (see
/// notes/T4.md 7.1): only the leader writes the loadstatus file, so a writer
/// flushes an extent only once `covered` reaches its end, waking the leader
/// when it claims one; and the first page the load adds goes to WAL as
/// pg_bulkload's does, by the leader: the writer of that extent leaves the
/// image in `first_page` and waits for its LSN.  Lives in shared memory.
#[repr(C)]
pub struct BlockAllocator {
    /// index of the next extent to hand out
    next_extent: AtomicU64,
    /// blocks after first_block the loadstatus file covers
    covered: AtomicU64,
    first_page_lsn: AtomicU64,
    /// first block the load may write
    first_block: BlockNumber,
    extent_blocks: u32,
    leader_latch: LatchAddr,
    first_page_state: AtomicU32,
    /// what the writers spent on their extents, summed (`write_stats`)
    extents_written: AtomicU64,
    cover_wait_ns: AtomicU64,
    pwrite_ns: AtomicU64,
    /// the first page's image, in 8-byte words (written by its writer, read by the leader)
    first_page: [AtomicU64; BLCKSZ / 8],
}

/// What the writers spent on the extents they wrote, summed over the
/// processes: waiting for the loadstatus coverage (and the first page's LSN)
/// and in pwrite(2).  Reported in the stage line (notes/T5.md 10.7).
#[derive(Clone, Copy, Default)]
pub struct WriteStats {
    pub extents: u64,
    pub cover_wait_secs: f64,
    pub pwrite_secs: f64,
}

// SAFETY: repr(C), all-zero valid, every cross-process field atomic.
unsafe impl Pod for BlockAllocator {}

impl BlockAllocator {
    /// A backend-local allocator uses the same extent and WAL protocol as
    /// the shared allocator, without a shared-memory segment.
    pub fn local(
        first_block: BlockNumber,
        extent_blocks: u32,
        log_first_page: bool,
    ) -> Arc<BlockAllocator> {
        assert!(extent_blocks > 0);
        // SAFETY: BlockAllocator is Pod and its atomics, latch address, and
        // page image all accept zero as their initial representation.
        let mut alloc: BlockAllocator = unsafe { std::mem::zeroed() };
        alloc.init(first_block, extent_blocks, latch::mine(), log_first_page);
        Arc::new(alloc)
    }

    /// `InitBlockAllocator`.
    pub fn init(
        &mut self,
        first_block: BlockNumber,
        extent_blocks: u32,
        leader_latch: LatchAddr,
        log_first_page: bool,
    ) {
        self.next_extent.store(0, Ordering::Relaxed);
        self.first_block = first_block;
        self.extent_blocks = extent_blocks;
        self.covered.store(0, Ordering::Relaxed);
        self.leader_latch = leader_latch;
        self.first_page_state.store(
            if log_first_page {
                FIRST_PAGE_PENDING
            } else {
                FIRST_PAGE_NOT_NEEDED
            },
            Ordering::Relaxed,
        );
        self.first_page_lsn.store(0, Ordering::Relaxed);
        self.extents_written.store(0, Ordering::Relaxed);
        self.cover_wait_ns.store(0, Ordering::Relaxed);
        self.pwrite_ns.store(0, Ordering::Relaxed);
    }

    pub fn extent_blocks(&self) -> u32 {
        self.extent_blocks
    }

    pub fn write_stats(&self) -> WriteStats {
        WriteStats {
            extents: self.extents_written.load(Ordering::Relaxed),
            cover_wait_secs: self.cover_wait_ns.load(Ordering::Relaxed) as f64 / 1e9,
            pwrite_secs: self.pwrite_ns.load(Ordering::Relaxed) as f64 / 1e9,
        }
    }

    /// A load whose loadstatus file, if any, covers nothing: no extent waits
    /// for its coverage, and `serve` never extends the file.
    pub fn cover_all(&self) {
        self.covered.store(u64::MAX, Ordering::Release);
    }

    /// Leader: bring the loadstatus file up to the extents claimed so far and
    /// log the first page once its writer leaves the image.  Returns whether
    /// it did anything; the caller then wakes the writers.
    pub fn serve(&self, lsf: &LoadStatusFile, locator: RelFileLocator) -> bool {
        let claimed = self.next_extent.load(Ordering::Acquire) * self.extent_blocks as u64;
        self.serve_until(lsf, locator, claimed)
    }

    /// The local writer's last extent may contain fewer than extent_blocks
    /// pages. Its loadstatus file covers only the pages it actually writes.
    fn serve_until(&self, lsf: &LoadStatusFile, locator: RelFileLocator, claimed: u64) -> bool {
        let mut served = false;
        if claimed > self.covered.load(Ordering::Acquire) {
            lsf.extend(claimed as BlockNumber);
            self.covered.store(claimed, Ordering::Release);
            served = true;
        }
        if self.first_page_state.load(Ordering::Acquire) == FIRST_PAGE_REQUESTED {
            let mut page = self.load_first_page();
            let lsn = xlog::log_newpage(locator, self.first_block, &mut page.0);
            xlog::flush(lsn);
            self.first_page_lsn.store(lsn, Ordering::Release);
            self.first_page_state
                .store(FIRST_PAGE_LOGGED, Ordering::Release);
            served = true;
        }
        served
    }

    /// `ClaimExtent`: the first block of the next extent; the leader is woken
    /// so the loadstatus file covers it.
    pub fn claim_extent(&self) -> BlockNumber {
        let extent = self.next_extent.fetch_add(1, Ordering::AcqRel);
        latch::set(self.leader_latch);
        self.first_block + (extent * self.extent_blocks as u64) as BlockNumber
    }

    /// `BlockAllocatorEnd`: the relation's size once every writer is closed.
    pub fn end(&self) -> BlockNumber {
        self.first_block
            + (self.next_extent.load(Ordering::Acquire) * self.extent_blocks as u64) as BlockNumber
    }

    fn store_first_page(&self, page: &Block) {
        for (word, bytes) in self.first_page.iter().zip(page.0.as_chunks::<8>().0) {
            word.store(u64::from_ne_bytes(*bytes), Ordering::Relaxed);
        }
    }

    fn load_first_page(&self) -> Block {
        let mut page = Block::ZERO;
        for (word, bytes) in self.first_page.iter().zip(page.0.as_chunks_mut::<8>().0) {
            *bytes = word.load(Ordering::Relaxed).to_ne_bytes();
        }
        page
    }
}

/// The leader's transaction ID and command ID, stamped into every tuple.
#[derive(Clone, Copy)]
pub struct Stamp {
    pub xid: TransactionId,
    pub cid: CommandId,
}

/// Parallel writers borrow leader state; a local writer owns the same state.
enum WriterStateRef<'a, T> {
    Borrowed(&'a T),
    Owned(Arc<T>),
}

impl<'a, T> Clone for WriterStateRef<'a, T> {
    fn clone(&self) -> Self {
        match self {
            Self::Borrowed(value) => Self::Borrowed(*value),
            Self::Owned(value) => Self::Owned(value.clone()),
        }
    }
}

impl<T> Deref for WriterStateRef<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        match self {
            Self::Borrowed(value) => value,
            Self::Owned(value) => value.as_ref(),
        }
    }
}

/// The loadstatus file is shared by reference with a parallel leader, or
/// owned by one backend. It is never shared between threads.
enum LoadStatusRef<'a> {
    Borrowed(&'a LoadStatusFile),
    Owned(Box<LoadStatusFile>),
}

impl Deref for LoadStatusRef<'_> {
    type Target = LoadStatusFile;

    fn deref(&self) -> &LoadStatusFile {
        match self {
            Self::Borrowed(value) => value,
            Self::Owned(value) => value.as_ref(),
        }
    }
}

/// One process's writer: the extent being filled, page by page.
pub struct DirectWriter<'a> {
    /// the leader's view of the relation's storage: a worker's own relcache
    /// would not see a relfilenumber the leader's uncommitted TRUNCATE assigned
    locator: RelFileLocator,
    backend: pgrx::pg_sys::ProcNumber,
    stamp: Stamp,
    alloc: WriterStateRef<'a, BlockAllocator>,
    /// fillfactor reserve, as pg_bulkload
    target_free: usize,
    /// alloc.extent_blocks pages
    buffer: Vec<Block>,
    /// None: no extent claimed
    extent_start: Option<BlockNumber>,
    /// page of the extent being filled
    cur: usize,
    /// the open segment file and its number
    fd: Option<(Fd, BlockNumber)>,
    /// the leader's own writer serves the allocator itself
    lsf: Option<LoadStatusRef<'a>>,
    /// Local DIRECT matches pg_bulkload's partial last flush; parallel
    /// workers keep writing complete extents so their ranges have no holes.
    exact_final_extent: bool,
}

impl<'a> DirectWriter<'a> {
    /// `OpenDirectWriter`.
    pub fn open(
        rel: &Rel,
        locator: RelFileLocator,
        stamp: Stamp,
        alloc: &'a BlockAllocator,
    ) -> DirectWriter<'a> {
        Self::open_with_allocator(rel, locator, stamp, WriterStateRef::Borrowed(alloc))
    }

    fn open_with_allocator(
        rel: &Rel,
        locator: RelFileLocator,
        stamp: Stamp,
        alloc: WriterStateRef<'a, BlockAllocator>,
    ) -> DirectWriter<'a> {
        let extent_blocks = alloc.extent_blocks as usize;
        DirectWriter {
            locator,
            backend: rel.get_backend(),
            stamp,
            alloc,
            target_free: rel.target_page_free_space(),
            buffer: vec![Block::ZERO; extent_blocks],
            extent_start: None,
            cur: 0,
            fd: None,
            lsf: None,
            exact_final_extent: false,
        }
    }

    /// The leader's own writer: serve the allocator instead of waiting for the leader.
    pub fn set_loadstatus(&mut self, lsf: &'a LoadStatusFile) {
        self.lsf = Some(LoadStatusRef::Borrowed(lsf));
    }

    /// Close the segment file without fsync: the leader syncs it
    /// (`load_segments`), as the module doc says.
    fn close_segment(&mut self) {
        let Some((fd, _)) = self.fd.take() else {
            return;
        };
        // WARNING, as pg_bulkload's close_data_file
        if let Err(errno) = fd.close() {
            error::warn_file(errno, "could not close data file");
        }
    }

    /// Write blocks [blkno, blkno + buf.len()) segment by segment.
    fn write_blocks(&mut self, mut blkno: BlockNumber, mut blocks: &[Block]) {
        while !blocks.is_empty() {
            let segno = blkno / RELSEG_SIZE;
            let count = (blocks.len() as BlockNumber).min(RELSEG_SIZE - blkno % RELSEG_SIZE);
            let offset = (blkno % RELSEG_SIZE) as u64 * BLCKSZ as u64;
            if self.fd.map(|(_, s)| s) != Some(segno) {
                self.close_segment();
                let name = ppbl_ring::sync::segment_name(
                    &relation_path(self.locator, self.backend),
                    segno,
                );
                let cname = CString::new(name.as_str()).expect("no NUL in the path");
                match fd::basic_open_perm(
                    &cname,
                    libc::O_CREAT | libc::O_WRONLY,
                    libc::S_IRUSR | libc::S_IWUSR,
                ) {
                    Ok(fd) => self.fd = Some((fd, segno)),
                    Err(errno) => {
                        error::raise_file(errno, format!("could not open data file \"{name}\""))
                    }
                }
            }
            let (fd, _) = self.fd.expect("an open segment file");
            let (now, rest) = blocks.split_at(count as usize);
            if let Err(errno) = fd.pwrite_all(blocks_bytes(now), offset) {
                error::raise_file(errno, "could not write data file");
            }
            if FLUSH_EXTENT_AFTER_WRITE {
                // WARNING as pg_flush_data
                if let Err(errno) = fd.flush_range(offset, count as u64 * BLCKSZ as u64) {
                    error::warn_file(errno, "could not flush data file");
                }
            }
            blkno += count;
            blocks = rest;
        }
    }

    /// Write the current extent. Parallel writers initialize and write its
    /// unused pages so their disjoint ranges have no holes. The local writer
    /// writes only occupied pages in its final extent, as pg_bulkload does.
    fn flush_extent(&mut self, final_extent: bool) {
        let alloc = self.alloc.clone();
        let extent_start = self.extent_start.expect("an extent to flush");
        let nblocks = if final_extent && self.exact_final_extent {
            self.cur + 1
        } else {
            alloc.extent_blocks as usize
        };
        let end = (extent_start + nblocks as BlockNumber - alloc.first_block) as u64;
        let first = extent_start == alloc.first_block;
        for page in &mut self.buffer[self.cur + 1..nblocks] {
            page.init();
        }
        if first && alloc.first_page_state.load(Ordering::Acquire) == FIRST_PAGE_PENDING {
            alloc.store_first_page(&self.buffer[0]);
            alloc
                .first_page_state
                .store(FIRST_PAGE_REQUESTED, Ordering::Release);
            latch::set(alloc.leader_latch);
        }
        // the loadstatus file must cover the extent, and the first page be logged, before it is written
        let waited = Instant::now();
        while alloc.covered.load(Ordering::Acquire) < end
            || alloc.first_page_state.load(Ordering::Acquire) == FIRST_PAGE_REQUESTED
        {
            match &self.lsf {
                Some(lsf) => {
                    if final_extent && self.exact_final_extent {
                        alloc.serve_until(lsf, self.locator, end);
                    } else {
                        alloc.serve(lsf, self.locator);
                    }
                }
                None => latch::wait_mine(Some(10)),
            }
        }
        let covered = Instant::now();
        alloc
            .cover_wait_ns
            .fetch_add((covered - waited).as_nanos() as u64, Ordering::Relaxed);
        if first && alloc.first_page_state.load(Ordering::Acquire) == FIRST_PAGE_LOGGED {
            self.buffer[0].set_lsn(alloc.first_page_lsn.load(Ordering::Acquire));
        }
        if xlog::data_checksums_enabled() {
            for (i, page) in self.buffer[..nblocks].iter_mut().enumerate() {
                page.set_checksum_inplace(extent_start + i as BlockNumber);
            }
        }
        let blocks = std::mem::take(&mut self.buffer);
        let writing = Instant::now();
        self.write_blocks(extent_start, &blocks[..nblocks]);
        alloc
            .pwrite_ns
            .fetch_add(writing.elapsed().as_nanos() as u64, Ordering::Relaxed);
        alloc.extents_written.fetch_add(1, Ordering::Relaxed);
        self.buffer = blocks;
    }

    fn start_page(&mut self) {
        match self.extent_start {
            Some(_) if self.cur + 1 < self.alloc.extent_blocks as usize => self.cur += 1,
            Some(_) => {
                self.flush_extent(false);
                self.extent_start = Some(self.alloc.claim_extent());
                self.cur = 0;
            }
            None => {
                self.extent_start = Some(self.alloc.claim_extent());
                self.cur = 0;
            }
        }
        self.buffer[self.cur].init();
    }

    /// `DirectWriterAdd`: place the tuple, stamp xmin/cmin and set its `t_self`.
    pub fn add(&mut self, tuple: Tuple) {
        let len = tuple.size();
        if maxalign(len) > MAX_HEAP_TUPLE_SIZE {
            error::raise(
                PgSqlErrorCode::ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!("row is too big: size {len}, maximum size {MAX_HEAP_TUPLE_SIZE}"),
            );
        }
        if self.extent_start.is_none()
            || self.buffer[self.cur].free_space() < maxalign(len) + self.target_free
        {
            self.start_page();
        }
        tuple.stamp(self.stamp.xid, self.stamp.cid);
        let page = &mut self.buffer[self.cur];
        let offnum = page.add_heap_item(tuple.image());
        tuple.set_tid(
            self.extent_start.expect("an extent") + self.cur as BlockNumber,
            offnum,
        );
        page.set_item_ctid(offnum, tuple.tid());
    }

    /// Finish the last extent and close the segment. This can be retried as
    /// abort after a caught PostgreSQL error because the writer remains owned.
    pub fn finish(&mut self) {
        if self.extent_start.is_some() {
            self.flush_extent(true);
            self.extent_start = None;
        }
        self.close_segment();
    }

    /// The block after the last tuple-bearing page, before a final flush.
    pub fn written_end(&self) -> BlockNumber {
        self.extent_start
            .map(|start| start + self.cur as BlockNumber + 1)
            .unwrap_or_else(|| self.alloc.end())
    }

    /// Discard a partial extent after an error. Earlier flushed extents still
    /// need their segment files synced before the loadstatus file is removed.
    pub fn abort(&mut self) {
        self.extent_start = None;
        self.close_segment();
    }

    /// `CloseDirectWriter`: flush the last extent and close its segment.
    pub fn close(mut self) {
        self.finish();
    }
}

impl DirectWriter<'static> {
    /// The single backend owns both objects while the writer is active.
    pub fn open_owned(
        rel: &Rel,
        locator: RelFileLocator,
        stamp: Stamp,
        alloc: Arc<BlockAllocator>,
    ) -> DirectWriter<'static> {
        let mut writer =
            Self::open_with_allocator(rel, locator, stamp, WriterStateRef::Owned(alloc));
        writer.exact_final_extent = true;
        writer
    }

    pub fn set_owned_loadstatus(&mut self, lsf: Box<LoadStatusFile>) {
        self.lsf = Some(LoadStatusRef::Owned(lsf));
    }

    pub fn owned_loadstatus(&self) -> &LoadStatusFile {
        self.lsf.as_ref().expect("local loadstatus file")
    }
}

/// Consecutive blocks as one byte run, for pwrite.
fn blocks_bytes(blocks: &[Block]) -> &[u8] {
    crate::shm::view_slice_bytes::<Block, BLCKSZ>(blocks).as_flattened()
}
