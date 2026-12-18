//! The runs of sorted index entries (notes/T5.md 2, 4).  A process's sort
//! buffer is sorted and cut at the index's range pivots into a run, which
//! goes at the end of the process's file of that index: one seekzstdsep
//! file whose records are each a frame: the run's head (which of its ranges
//! hold entries, in how many records), then those ranges in key order (MAXALIGNed
//! images with their sort keys; `ppbl_ring::runfile`), each in records of
//! up to `RECORD_BYTES` (an entry larger a record of its own), compressed
//! by a thread of the file's own.  A load's runs
//! are in one directory of its own in RUN_DIR, or else in the temporary
//! directory fd.c would use (`temp_tablespaces`; a restart empties that
//! one), each file named for its writing process and its index
//! (`w<w>-i<index>`).  The
//! files count as fd.c's temporary files do: under `temp_file_limit` while
//! they are written (a sum of the run files alone, not with fd.c's of the
//! process's other temporary files; seekzstdsep writes them, so a file is
//! found past the limit once it has grown past it), in the statistics and
//! `log_temp_files` when they are removed.
//!
//! A merge opens its index's files, adds up what their runs hold of its
//! range, and decompresses the range's frames one after another into one
//! buffer of that size (notes/T5.md 5), a process's runs that follow one
//! another in key order (marked in their heads) one input.  Past its
//! budget (MERGE_RANGE_BYTES), it holds instead in that buffer a room of
//! each input, its largest record and an even share of what the inputs'
//! largest records leave of the budget (`room`), reading into it the
//! input whole when it fits, else the records that follow, as many as
//! fit, once its entries are taken; while
//! the inputs' largest records pass
//! the budget too, it merges first a writer's inputs of the fewest bytes
//! into a file of its own (`choose_premerge`) at zstd level -5, one input
//! then, its files removed once the range is read.  Besides that buffer, a
//! range past the budget keeps a thread reading the records that follow
//! ahead (`ReadAhead`) and the buffers it reads into, 32 at most
//! (`AHEAD_BYTES / AHEAD_ONE`), each an input's room or 256 KiB when
//! smaller, or its first record when larger: 32 times 256 KiB or the
//! range's largest record (an entry's sort keys are made of its values
//! decompressed, so it may pass 256 KiB), not with how many inputs or
//! bytes; each file
//! open keeps seekzstdsep's window, as large as the largest record read
//! from it, and its runs' heads; a file being written keeps a buffer that
//! goes with its bound (`RECORD_BYTES`, or its first run's largest record
//! when larger) and, once a record past the bound (an entry larger) made
//! the append take over, instead with the largest record written: never
//! with how many runs it holds.  The directory goes with the load, once the merge is
//! done, however it ends (an ERROR or a FATAL included): the pool's once its
//! workers are stopped, when the leader detaches its segment; the single
//! process's with its `LocalDir`.  RUN_REMOVE = MERGED removes it before,
//! right after the merge, and those removals then find nothing.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt::Display;
use std::fs;
use std::io;
use std::mem::size_of;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use ppbl_ring::merge_budget::{choose_premerge, room, share_left, RECORD_BYTES};
use ppbl_ring::read_ahead::{Ahead, ReadAhead};
use ppbl_ring::runfile::{self, Recency, RunFileName, RunFileWriter, RunReader};
use ppbl_ring::stage::{self, IndexNs, TrailerLayout};
use ppbl_ring::tempfiles::{self, Usage};

use crate::keycmp::{Entry, KeyCompare, Keyed};

#[cfg(feature = "probe")]
#[path = "../tests/support/run_metadata_probe.rs"]
pub(crate) mod retention_probe;
use crate::pg::btree::{self, IndexRel, IndexTuple};
use crate::pg::dsm::Segment;
use crate::pg::error;
use crate::pg::fd::ExternalFd;
use crate::pg::fileset::SharedFileSet;
use crate::pg::index::{self, INDEX_MAX_KEYS};
use crate::pg::memory::{self, Blocks, Context};
use crate::pg::page::maxalign;
use crate::pg::tempfile;
use crate::pg::tuple::{Datum, TupDesc};
use crate::shm::{self, Pod};

/// What a writing process spent on its runs, published when it finishes.
#[repr(C)]
#[derive(Default)]
struct Trailer {
    /// sorting its buffers; writing its sorted buffers' runs (`write_run_after`,
    /// from the sorted entries to their files written, the compression and
    /// the writes in it); the files' bytes and the runs' bytes before
    /// compression (for the stage line)
    sort_ns: u64,
    run_write_ns: u64,
    /// what the writer's process spent forming and buffering the entries
    /// (IndexSpools::spool and spool_with), sorting, compressing and writing
    /// included
    spool_ns: u64,
    bytes: u64,
    raw_bytes: u64,
    // followed by the IndexNs of the area's stat indexes (spool.rs)
}

/// What the writers spent on their runs, summed over the processes.
#[derive(Clone, Default)]
pub struct RunStats {
    pub sort_secs: f64,
    /// `write_run_after`, its compression and writes included
    pub run_write_secs: f64,
    /// forming and buffering the entries, the sort, the compression and the
    /// write included
    pub spool_secs: f64,
    pub bytes: u64,
    pub raw_bytes: u64,
    /// (sort, run write) seconds of each of the area's `stat_indexes` indexes
    pub index_secs: Vec<(f64, f64)>,
}

/// The stats of the `nprocesses` writers of the area, once they finished,
/// each keeping `stat_indexes` indexes apart.
pub fn stats(region: shm::Region, nprocesses: usize, stat_indexes: usize) -> RunStats {
    let mut s = RunStats::default();
    for w in 0..nprocesses {
        let t = shm::view::<Trailer>(trailer_region(region, w, stat_indexes).bytes());
        s.sort_secs += t.sort_ns as f64 / 1e9;
        s.run_write_secs += t.run_write_ns as f64 / 1e9;
        s.spool_secs += t.spool_ns as f64 / 1e9;
        s.bytes += t.bytes;
        s.raw_bytes += t.raw_bytes;
    }
    s.index_secs = stage::index_secs(
        stat_indexes,
        (0..nprocesses).map(|w| index_times(region, w, stat_indexes)),
    );
    s
}

// SAFETY: repr(C), all-zero valid (nothing spent yet).
unsafe impl Pod for Trailer {}

/// The bytes a run directory's path may take.
const DIR_BYTES: usize = 1024;

/// The zstd level of a merge's files of inputs merged first, whatever the
/// runs': written and read once by the job, compressed faster than it
/// merges them.
const PREMERGE_LEVEL: i32 = -5;

/// The directory of a load's runs, as the leader made it, and the zstd
/// level they are compressed at.
#[repr(C)]
struct RunDir {
    len: u64,
    path: [u8; DIR_BYTES],
    level: i32,
}

// SAFETY: repr(C), all-zero valid (an empty path, level 0).
unsafe impl Pod for RunDir {}

/// Bytes of the shared area of a pool of `nprocesses` writers, each keeping
/// `stat_indexes` indexes apart.
pub fn estimate_shared(nprocesses: usize, stat_indexes: usize) -> usize {
    maxalign(SharedFileSet::SIZE)
        + maxalign(size_of::<RunDir>())
        + nprocesses * layout(stat_indexes).bytes()
}

/// The leader, before the workers start: the run directory `dir` and the
/// runs' zstd `level` in the area, and with a pool's segment the file set
/// of its duplicates' logs.
pub fn init_shared(region: shm::Region, seg: Option<&Segment>, dir: &Path, level: i32) {
    if let Some(seg) = seg {
        SharedFileSet::init(region.sub(0, SharedFileSet::SIZE), seg);
    }
    let path = dir.as_os_str().as_encoded_bytes();
    assert!(path.len() <= DIR_BYTES, "a run directory's path fits");
    let d = shm::view_mut::<RunDir>(dir_region(region).bytes_mut());
    d.len = path.len() as u64;
    d.path[..path.len()].copy_from_slice(path);
    d.level = level;
}

/// The file set of the pool in the area (the duplicates' logs).
pub fn file_set(region: shm::Region, seg: &Segment) -> SharedFileSet {
    SharedFileSet::attach(region.sub(0, SharedFileSet::SIZE), seg)
}

fn dir_region(region: shm::Region) -> shm::Region {
    region.sub(maxalign(SharedFileSet::SIZE), size_of::<RunDir>())
}

/// The run directory the leader put in the area.
pub fn dir(region: shm::Region) -> PathBuf {
    let d = shm::view::<RunDir>(dir_region(region).bytes());
    let path = &d.path[..d.len as usize];
    PathBuf::from(std::str::from_utf8(path).expect("a run directory's path is UTF-8"))
}

/// The zstd level of the runs the leader put in the area.
fn run_level(region: shm::Region) -> i32 {
    shm::view::<RunDir>(dir_region(region).bytes()).level
}

/// The trailers of an area keeping `stat_indexes` indexes apart.
fn layout(stat_indexes: usize) -> TrailerLayout {
    TrailerLayout {
        head: size_of::<Trailer>(),
        stat_indexes,
    }
}

fn trailer_region(region: shm::Region, w: usize, stat_indexes: usize) -> shm::Region {
    let trailer = layout(stat_indexes).trailer(w);
    region.sub(
        maxalign(SharedFileSet::SIZE) + maxalign(size_of::<RunDir>()) + trailer.start,
        trailer.len(),
    )
}

/// The times of each index, within a `trailer`.
fn index_region(trailer: shm::Region, stat_indexes: usize) -> shm::Region {
    let times = layout(stat_indexes).index_times();
    trailer.sub(times.start, times.len())
}

fn index_times<'a>(region: shm::Region, w: usize, stat_indexes: usize) -> &'a [IndexNs] {
    let trailer = trailer_region(region, w, stat_indexes);
    shm::view_slice(index_region(trailer, stat_indexes).bytes(), stat_indexes)
}

/// A new directory for a load's runs of `kind` (its table's or its TOAST
/// table's indexes) in `parent` (RUN_DIR) or, without one, the temporary
/// directory fd.c would put a file in (`temp_tablespaces`), under a name no
/// other load has: an ERROR if it exists.  The pool removes it once its
/// workers are stopped (`Pool::after_stop`), a single process with its
/// `LocalDir`; with RUN_REMOVE = MERGED (the default) it goes before,
/// right after the merge (`Backing::remove_runs`).
pub fn create_dir(kind: &str, parent: Option<&Path>) -> PathBuf {
    static LOADS: AtomicU32 = AtomicU32::new(0);
    let parent = parent.map_or_else(tempfile::temp_dir, Path::to_path_buf);
    // as OpenTemporaryFileInTablespace, which makes it when it is missing
    if let Err(e) = fs::create_dir(&parent) {
        if e.kind() != io::ErrorKind::AlreadyExists {
            raise_io(
                e,
                format!("could not create directory \"{}\"", parent.display()),
            );
        }
    }
    let dir = parent.join(tempfiles::dir_name(
        std::process::id(),
        tempfile::backend_start(),
        LOADS.fetch_add(1, Ordering::Relaxed),
        kind,
    ));
    // the workers get the path from the shared area (`RunDir`)
    if dir.as_os_str().len() > DIR_BYTES {
        error::raise(
            pgrx::PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            format!("run directory \"{}\" is too long", dir.display()),
        );
    }
    if let Err(e) = fs::create_dir(&dir) {
        raise_io(
            e,
            format!("could not create directory \"{}\"", dir.display()),
        );
    }
    dir
}

/// A new directory in `dir` for job `index`'s files of range `range`: an
/// ERROR if it cannot be made.
pub fn create_job_dir(dir: &Path, index: usize, range: usize) -> PathBuf {
    let dir = dir.join(format!("j{index}-r{range}"));
    if let Err(e) = fs::create_dir(&dir) {
        raise_io(
            e,
            format!("could not create directory \"{}\"", dir.display()),
        );
    }
    dir
}

/// Remove the pool's run directory and what is in it, right after the merge
/// (RUN_REMOVE = MERGED) and from the segment's detach once the workers are
/// stopped (which then finds nothing left after a merge), each file counted as fd.c counts a
/// temporary file it deletes; in the statistics only when they are up (a
/// FATAL's exit detaches the segments after shutting them down).
pub fn remove_pool_dir(dir: &Path) {
    remove(dir, !tempfile::exiting(), false);
}

/// Remove `dir`; `own`: its files are this process's, in its `usage`.
fn remove(dir: &Path, stats: bool, own: bool) {
    let mut removed = |path: &Path, size| {
        if own {
            usage().shrink(size);
        }
        report_removed(path, size, stats);
    };
    if let Err(e) = tempfiles::remove_tree(dir, &mut removed) {
        pgrx::warning!("could not remove directory \"{}\": {e}", dir.display());
    }
}

/// The bytes of this process's run files, under `temp_file_limit`.
static USAGE: Mutex<Usage> = Mutex::new(Usage::new());

fn usage() -> std::sync::MutexGuard<'static, Usage> {
    USAGE.lock().unwrap_or_else(|e| e.into_inner())
}

/// fd.c's ReportTemporaryFileUsage for a run file removed.
fn report_removed(path: &Path, size: u64, stats: bool) {
    if stats {
        tempfile::report_stats(size);
    }
    if tempfiles::logged(size, tempfile::log_temp_files()) {
        tempfile::log_removed(path, size);
    }
}

/// The run directories this process removes itself (`LocalDir`), for the
/// exit of a FATAL, which no drop sees.
static LOCAL_DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// A run directory of one process (the single process's load, a probe, a
/// bench): removed when it is dropped, at the end of its use or by an ERROR
/// unwinding past it, or at the process's exit should a FATAL come first.
pub struct LocalDir {
    path: PathBuf,
}

impl LocalDir {
    pub fn create(kind: &str, parent: Option<&Path>) -> LocalDir {
        static HOOKED: Once = Once::new();
        HOOKED.call_once(|| tempfile::at_exit(remove_local_dirs));
        let path = create_dir(kind, parent);
        local_dirs().push(path.clone());
        LocalDir { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Remove the directory before it is dropped; the drop then finds nothing.
    pub fn remove(&self) {
        remove(&self.path, true, true);
    }
}

impl Drop for LocalDir {
    fn drop(&mut self) {
        local_dirs().retain(|p| *p != self.path);
        self.remove();
    }
}

fn local_dirs() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    LOCAL_DIRS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The exit hook: the local directories left (before the statistics are
/// shut down).
fn remove_local_dirs() {
    for dir in std::mem::take(&mut *local_dirs()) {
        remove(&dir, true, true);
    }
}

fn raise_io(e: io::Error, message: String) -> ! {
    error::raise_file(e.raw_os_error().unwrap_or(0), message)
}

/// The ERROR of a run file that could not be made, written or read (`what`
/// it could not do): a file access error when a system call failed, as the
/// reads and writes of the run files were; an internal one when its
/// contents are wrong.
fn raise_run_file(errno: Option<i32>, detail: impl Display, what: &str, path: &Path) -> ! {
    let message = format!("could not {what} run file \"{}\"", path.display());
    match errno {
        Some(errno) => error::raise_file(errno, message),
        None => error::internal(format!("{message}: {detail}")),
    }
}

/// The ERROR of a failed read of the run file at `path`.
fn raise_read(errno: Option<i32>, detail: impl Display, path: &Path) -> ! {
    raise_run_file(errno, detail, "read", path)
}

/// A process's runs while they are written.
pub struct RunWriter {
    dir: PathBuf,
    w: usize,
    /// the zstd level of the runs
    level: i32,
    /// each index's runs
    indexes: Vec<IndexRuns>,
    /// the trailer's place (none: a probe's writer); `pooled`: the stats are
    /// published there for the leader (the single process keeps its runs)
    trailer: Option<shm::Region>,
    pooled: bool,
    /// what it spent, published by `finish`, and on each of the area's stat
    /// indexes
    stats: Trailer,
    index: Vec<IndexNs>,
}

/// A process's runs of one index: how many, and its file, being written
/// (its descriptor counted in fd.c's budget).
#[derive(Default)]
struct IndexRuns {
    runs: u32,
    writer: Option<(RunFileWriter, Arc<Written>, ExternalFd)>,
}

/// What a run file's thread has seen of it: the bytes written, and whether
/// they went past `temp_file_limit`, which stopped it.
#[derive(Default)]
struct Written {
    bytes: AtomicU64,
    over_limit: AtomicBool,
}

/// The `grown` of the run file at `path` (`RunFileWriter::create`): its
/// size since the last call counted under `temp_file_limit`, as fd.c's
/// FileWrite counts a write (`Usage::resize`: what is on the file stays
/// counted, as its removal takes the file's size off); past the limit the
/// writer is stopped (the ERROR the process's, once the writer reports a
/// failure: `raise_write`).
fn count_growth(path: PathBuf, written: Arc<Written>) -> impl FnMut() -> io::Result<()> + Send {
    let limit = tempfile::temp_file_limit();
    move || {
        let size = fs::metadata(&path)?.len();
        let seen = written.bytes.swap(size, Ordering::Relaxed);
        if !usage().resize(seen, size, limit) {
            written.over_limit.store(true, Ordering::Relaxed);
            return Err(io::Error::other("past temp_file_limit"));
        }
        Ok(())
    }
}

/// The ERROR of a run file at `path` whose writer failed (`detail`, with the
/// `errno` of the system call that failed, if it came through):
/// `temp_file_limit`'s when the file went past it, a file access error with
/// an errno, an internal one otherwise (zeekstd's writes give none, kazu
/// 2026-10-25).
fn raise_write(written: &Written, errno: Option<i32>, detail: impl Display, path: &Path) -> ! {
    if written.over_limit.load(Ordering::Relaxed) {
        let limit = tempfile::temp_file_limit();
        error::raise(
            pgrx::PgSqlErrorCode::ERRCODE_CONFIGURATION_LIMIT_EXCEEDED,
            format!("temporary file size exceeds \"temp_file_limit\" ({limit}kB)"),
        );
    }
    raise_run_file(errno, detail, "write to", path)
}

/// A new run file at `path`, written at zstd `level`, its compression's
/// frame the records' cap, or `largest` (a record, an entry past the cap)
/// when larger: its writer, what it wrote, and its descriptor.
fn create_run_file(
    path: &Path,
    largest: usize,
    level: i32,
) -> (RunFileWriter, Arc<Written>, ExternalFd) {
    // read too: the writer's append reads the seek table
    let opened = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) => raise_io(e, format!("could not create file \"{}\"", path.display())),
    };
    // kept open while it is written: fd.c closes its own files first
    let fd = ExternalFd::reserve();
    let written = Arc::new(Written::default());
    let grown = count_growth(path.to_path_buf(), Arc::clone(&written));
    let writer = match RunFileWriter::create(file, RECORD_BYTES.max(largest), level, grown) {
        Ok(writer) => writer,
        Err(e) => raise_io(
            e,
            format!("could not start the writer of file \"{}\"", path.display()),
        ),
    };
    (writer, written, fd)
}

impl RunWriter {
    /// Process `w`'s writer of the pool whose area the leader initialised
    /// with `stat_indexes` indexes kept apart.
    pub fn create(region: shm::Region, w: usize, stat_indexes: usize) -> RunWriter {
        let trailer = trailer_region(region, w, stat_indexes);
        RunWriter::over(
            dir(region),
            w,
            Some(trailer),
            true,
            stat_indexes,
            run_level(region),
        )
    }

    /// The single process's writer; its stats go to the area's first
    /// trailer.
    pub fn temporary(region: shm::Region, stat_indexes: usize) -> RunWriter {
        let trailer = trailer_region(region, 0, stat_indexes);
        RunWriter::over(
            dir(region),
            0,
            Some(trailer),
            false,
            stat_indexes,
            run_level(region),
        )
    }

    /// A probe's writer, in its directory `dir`, with no area.
    pub fn probe(dir: &Path) -> RunWriter {
        RunWriter::over(
            dir.to_path_buf(),
            0,
            None,
            false,
            0,
            runfile::default_level(),
        )
    }

    fn over(
        dir: PathBuf,
        w: usize,
        trailer: Option<shm::Region>,
        pooled: bool,
        stat_indexes: usize,
        level: i32,
    ) -> RunWriter {
        RunWriter {
            dir,
            w,
            level,
            indexes: Vec::new(),
            trailer,
            pooled,
            stats: Trailer::default(),
            index: vec![IndexNs::default(); stat_indexes],
        }
    }

    pub fn note_sort(&mut self, index: usize, took: Duration) {
        self.stats.sort_ns += took.as_nanos() as u64;
        stage::add_index_time(&mut self.index, index, took.as_nanos() as u64, 0);
    }

    pub fn note_spool(&mut self, took: Duration) {
        self.stats.spool_ns += took.as_nanos() as u64;
    }

    /// The path of index `index`'s run file.
    fn path(&self, index: usize) -> PathBuf {
        let name = RunFileName {
            worker: self.w,
            index,
        };
        self.dir.join(name.to_name())
    }

    /// Write the entries, in key order, as one run of `index` cut into
    /// ranges at `cuts` (the positions where ranges 1.. begin): its ranges
    /// marked in the run's head, each that holds entries in records cut
    /// between them at `RECORD_BYTES`, and whether it `continues` the one
    /// before it in key order (sortbuf.rs `follows_run`).
    pub fn write_run_after(
        &mut self,
        index: usize,
        entries: &[Entry],
        cuts: &[usize],
        continues: bool,
    ) {
        if entries.is_empty() {
            return;
        }
        let writing = Instant::now();
        let bounds: Vec<_> = runfile::range_bounds(cuts, entries.len()).collect();
        let mut records = Vec::new();
        let counts: Vec<u32> = bounds
            .iter()
            .map(|&(start, end)| {
                let lens = entries[start..end]
                    .iter()
                    .map(|e| runfile::entry_bytes(e.tuple.image().len(), e.keys));
                runfile::split_records(lens, RECORD_BYTES, &mut records)
            })
            .collect();
        let ranges = bounds.iter().map(|&(start, end)| {
            entries[start..end]
                .iter()
                .map(|e| (e.tuple.image(), e.keys))
        });
        self.append_run(index, &records, &counts, continues, ranges);
        let took = writing.elapsed().as_nanos() as u64;
        self.stats.run_write_ns += took;
        stage::add_index_time(&mut self.index, index, 0, took);
    }

    /// Append a run of `counts.len()` ranges (each in `counts` records of
    /// `records` bytes in order, and the entries, in key order), marked when
    /// it `continues` the one before it, to index `index`'s file, made at
    /// the index's first run.
    fn append_run<'a, E>(
        &mut self,
        index: usize,
        records: &[u32],
        counts: &[u32],
        continues: bool,
        ranges: impl Iterator<Item = E>,
    ) where
        E: Iterator<Item = (&'a [u8], &'a [u8])>,
    {
        if self.indexes.len() <= index {
            self.indexes.resize_with(index + 1, IndexRuns::default);
        }
        let path = self.path(index);
        if self.indexes[index].writer.is_none() {
            // the first run's largest record; a larger one later goes on by append
            let largest = runfile::largest_record(records, counts);
            self.indexes[index].writer = Some(create_run_file(&path, largest, self.level));
        }
        let at = &mut self.indexes[index];
        let (writer, written, _) = at.writer.as_mut().expect("a file being written");
        let raw_bytes = match writer.append_run(records, counts, continues, ranges) {
            Ok(raw) => raw,
            Err(e) => raise_write(written, runfile::errno_of(&e), format!("{e:#}"), &path),
        };
        at.runs += 1;
        self.stats.raw_bytes += raw_bytes;
    }

    /// Index `index`'s file being written finished: its last frame ended and
    /// its seek table written, its bytes counted.
    fn finish_index(&mut self, index: usize) {
        let path = self.path(index);
        // its descriptor counted until the file is closed, here
        let Some((writer, written, _fd)) = self.indexes[index].writer.take() else {
            return;
        };
        if let Err(e) = writer.finish() {
            raise_write(&written, runfile::errno_of(&e), format!("{e:#}"), &path);
        }
        self.stats.bytes += written.bytes.load(Ordering::Relaxed);
    }

    /// Its files finished and its stats published (a pool) or kept (none);
    /// the single process's run directory for its own reader.
    pub fn finish(mut self) -> Option<PathBuf> {
        for index in 0..self.indexes.len() {
            self.finish_index(index);
        }
        if let Some(trailer) = self.trailer {
            *shm::view_mut::<Trailer>(trailer.bytes_mut()) = self.stats;
            let n = self.index.len();
            shm::view_slice_mut::<IndexNs>(index_region(trailer, n).bytes_mut(), n)
                .copy_from_slice(&self.index);
        }
        (!self.pooled).then_some(self.dir)
    }
}

/// The runs of a load, open for merging.
#[derive(Default)]
pub struct RunFiles {
    dir: PathBuf,
    /// These workers wrote every run as one physical range before pivots were available.
    unranged_workers: Vec<usize>,
    /// the single process's indexes whose entries all fit their sort buffer:
    /// sorted in memory, with the context their tuples live in and the
    /// blocks their keys live in, no run written
    held: Vec<Option<(Vec<Entry>, Context, Blocks)>>,
    /// the time spent reading the runs' entries
    read_ns: Cell<u64>,
    /// each index's run files, opened at the index's first use (`opened`)
    /// and kept for the process's later calls on it
    opened: RefCell<Vec<Option<Vec<OpenRuns>>>>,
    /// the indexes `opened` was called for, the one used the longest ago first
    used: RefCell<Recency>,
    /// a merge's buffer of its range's runs, kept for the process's next merge
    buf: RefCell<Vec<u64>>,
}

/// A run file open for merging: its writer, and where it is; its
/// descriptor counted in fd.c's budget.
struct OpenRuns {
    worker: usize,
    unranged: bool,
    path: PathBuf,
    /// none while it is lent to a thread of the merge's
    reader: Option<RunReader>,
    _fd: ExternalFd,
}

impl OpenRuns {
    fn reader(&self) -> &RunReader {
        self.reader.as_ref().expect("a reader not read ahead")
    }
}

impl RunFiles {
    /// The pool's runs, after every process finished.
    pub fn open_shared(region: shm::Region) -> RunFiles {
        RunFiles {
            dir: dir(region),
            ..RunFiles::default()
        }
    }

    pub(crate) fn open_shared_with_unranged(
        region: shm::Region,
        unranged_workers: Vec<usize>,
    ) -> RunFiles {
        RunFiles {
            unranged_workers,
            ..Self::open_shared(region)
        }
    }

    pub(crate) fn has_unranged_workers(&self) -> bool {
        !self.unranged_workers.is_empty()
    }

    /// The single process's own runs, and the indexes it holds in memory.
    pub fn local(dir: PathBuf, held: Vec<Option<(Vec<Entry>, Context, Blocks)>>) -> RunFiles {
        RunFiles {
            dir,
            held,
            ..RunFiles::default()
        }
    }

    /// What reading the runs' entries took so far.
    pub fn read_time(&self) -> Duration {
        Duration::from_nanos(self.read_ns.get())
    }

    fn held(&self, index: usize) -> Option<&[Entry]> {
        self.held.get(index)?.as_ref().map(|(e, _, _)| e.as_slice())
    }

    /// Index `index`'s run files open, by writer (their runs in the order
    /// they were written); opened at the index's first
    /// call and kept for all the process's jobs on it, as nothing is
    /// written to them in between.  Only when fd.c has no room for one
    /// are the files of the index used the longest ago closed, to be
    /// opened again when a job needs them.
    fn opened(&self, index: usize) -> std::cell::RefMut<'_, Vec<OpenRuns>> {
        let mut opened = self.opened.borrow_mut();
        if opened.len() <= index {
            opened.resize_with(index + 1, || None);
        }
        let mut used = self.used.borrow_mut();
        used.touch(index);
        if opened[index].is_none() {
            let mut files = Vec::new();
            for (name, path) in self.list(index) {
                let fd = loop {
                    if let Some(fd) = ExternalFd::acquire() {
                        break fd;
                    }
                    match used.take_oldest(|i| opened[i].is_some()) {
                        Some(old) => opened[old] = None,
                        None => break ExternalFd::reserve(),
                    }
                };
                files.push(match RunReader::open(&path) {
                    Ok(reader) => OpenRuns {
                        worker: name.worker,
                        unranged: self.unranged_workers.contains(&name.worker),
                        path,
                        reader: Some(reader),
                        _fd: fd,
                    },
                    Err(e) => {
                        raise_run_file(runfile::errno_of(&e), format!("{e:#}"), "read", &path)
                    }
                });
            }
            opened[index] = Some(files);
        }
        std::cell::RefMut::map(opened, |o| o[index].as_mut().expect("opened"))
    }

    /// Index `index`'s run files, by writer.
    fn list(&self, index: usize) -> Vec<(RunFileName, PathBuf)> {
        let dir = &self.dir;
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => raise_io(e, format!("could not open directory \"{}\"", dir.display())),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => raise_io(e, format!("could not read directory \"{}\"", dir.display())),
            };
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str().and_then(RunFileName::parse) else {
                continue;
            };
            if name.index == index {
                names.push((name, entry.path()));
            }
        }
        names.sort_by_key(|(n, _)| n.worker);
        names
    }

    /// How many runs have entries in index `index`'s range `range` (the
    /// held index counted for range 0), and their bytes.
    pub fn slices(&self, index: usize, range: usize) -> (usize, u64) {
        let held = usize::from(range == 0 && self.held(index).is_some());
        let (mut runs, mut bytes) = (held, 0);
        for file in self.opened(index).iter() {
            for run in 0..file.reader().runs() {
                let b = file.reader().bytes(run, range);
                runs += usize::from(b > 0);
                bytes += b;
            }
        }
        (runs, bytes)
    }

    /// The entries of index `index` over `ranges`, in key order.  With
    /// `unique`, two entries with equal keys (NULLs apart unless
    /// `nulls_not_distinct`) are an ERROR, as tuplesort's enforceUnique.
    /// A range whose runs hold more than maintenance_work_mem is read a
    /// room an input at a time (`merge_within`), some inputs merged first
    /// when their largest records pass it too.
    pub fn merge<'a>(
        &'a self,
        index: usize,
        ranges: Range<usize>,
        cmp: &'a KeyCompare,
        unique: Option<Unique>,
    ) -> Merge<'a> {
        Merge {
            files: self,
            index,
            ranges,
            cmp,
            unique,
            budget: memory::maintenance_work_mem_bytes(),
            buf: self.buf.take(),
            cursors: Vec::new(),
            queue: Vec::new(),
            last: None,
            temps: None,
            premerge: Default::default(),
            ahead: None,
            bounds: None,
            source_runs: 0,
        }
    }

    pub fn close(self) {
        for (_, cx, blocks) in self.held.into_iter().flatten() {
            blocks.free();
            cx.delete();
        }
    }
}

/// The unique check of a sort or merge: the index (for the message) and its NULL rule.
#[derive(Clone, Copy)]
pub struct Unique {
    pub index: IndexRel,
    pub nulls_not_distinct: bool,
    pub desc: TupDesc,
}

impl Unique {
    /// tuplesort's enforceUnique on two neighbours in key order: equal keys
    /// are an ERROR unless a NULL is among them and NULLs are distinct.
    pub fn check(&self, cmp: &KeyCompare, a: Keyed, b: Keyed) {
        if let Some(hasnull) = cmp.equal_keyed(a, b) {
            if !hasnull || self.nulls_not_distinct {
                unique_violation(self.index, self.desc, a.tuple);
            }
        }
    }
}

/// One input of a range's merge in the files (`Merge::list_inputs`): a
/// run's part of the range, or those of runs that follow one another, as
/// (run, bytes) in the `file`th of the index's (`RunFiles::opened`); in a
/// range past the budget, also the frames of each part's records and the
/// bytes of the largest (`Merge::premerge_inputs`), found once.
#[derive(Default)]
struct Input {
    file: usize,
    parts: Vec<(usize, usize)>,
    records: Vec<Records>,
    largest: usize,
}

/// The records of a run part, excluding the bytes outside its key range at either edge.
struct Records {
    // The seek table's frame count and each run record's payload length are u32.
    frames: Range<u32>,
    first_skip: u32,
    last_trim: u32,
}

impl Records {
    fn whole(frames: Range<usize>) -> Self {
        Self::trimmed(frames, 0, 0)
    }

    fn trimmed(frames: Range<usize>, first_skip: usize, last_trim: usize) -> Self {
        Self {
            frames: frames.start as u32..frames.end as u32,
            first_skip: first_skip as u32,
            last_trim: last_trim as u32,
        }
    }

    fn frames(&self) -> Range<usize> {
        self.frames.start as usize..self.frames.end as usize
    }

    fn len(&self, reader: &RunReader) -> usize {
        self.frames()
            .map(|frame| reader.record_bytes(frame))
            .sum::<usize>()
            - self.first_skip as usize
            - self.last_trim as usize
    }

    fn read(&self, file: &mut OpenRuns, mut dst: &mut [u8], scratch: &mut Vec<u64>) {
        let mut frames = self.frames();
        let first_skip = self.first_skip as usize;
        let last_trim = self.last_trim as usize;
        if first_skip != 0 {
            let first = read_record(file, frames.next().expect("the first record"), scratch);
            let end = first.len() - if frames.is_empty() { last_trim } else { 0 };
            let (out, rest) = dst.split_at_mut(end - first_skip);
            out.copy_from_slice(&first[first_skip..end]);
            dst = rest;
        }
        let last = if last_trim != 0 && !frames.is_empty() {
            frames.next_back()
        } else {
            None
        };
        let reader = file.reader.as_mut().expect("a reader not read ahead");
        let last_len = last.map_or(0, |frame| reader.record_bytes(frame) - last_trim);
        let interior_len = dst.len() - last_len;
        let (interior, tail) = dst.split_at_mut(interior_len);
        match reader.read_records(&mut frames, interior) {
            Ok(len) => assert_eq!(len, interior.len()),
            Err(err) => raise_read(runfile::errno_of(&err), format!("{err:#}"), &file.path),
        }
        if let Some(frame) = last {
            tail.copy_from_slice(&read_record(file, frame, scratch)[..last_len]);
        }
    }
}

/// An aligned copy of one record, valid until the caller reuses the scratch buffer.
fn read_record<'a>(file: &mut OpenRuns, frame: usize, scratch: &'a mut Vec<u64>) -> &'a [u8] {
    let reader = file.reader.as_mut().expect("a reader not read ahead");
    let len = reader.record_bytes(frame);
    scratch.resize(len.div_ceil(8), 0);
    let bytes = shm::view_slice_bytes_mut::<u64, 8>(scratch).as_flattened_mut();
    match reader.read_records(&mut (frame..frame + 1), &mut bytes[..len]) {
        Ok(read) => {
            assert_eq!(read, len);
            &bytes[..len]
        }
        Err(err) => raise_read(runfile::errno_of(&err), format!("{err:#}"), &file.path),
    }
}

fn lower_bound(
    file: &mut OpenRuns,
    frames: Range<usize>,
    cmp: &KeyCompare,
    pivot: IndexTuple,
    scratch: &mut Vec<u64>,
) -> (usize, usize) {
    let mut pivot_key = Vec::new();
    let mem = cmp.memkey_unavailable().is_none();
    if mem {
        cmp.memkey_of(pivot, false, &mut pivot_key);
    }
    let keyed = cmp.has_sort_keys();
    let before = |bytes: &[u8]| {
        if mem {
            let part = runfile::entry_span(bytes, keyed).expect("a complete run entry");
            let from = maxalign(part.size) + 4;
            &bytes[from..from + part.keys] < pivot_key.as_slice()
        } else {
            cmp.compare_keys(IndexTuple::at(bytes), pivot) == std::cmp::Ordering::Less
        }
    };

    // The previous record can already contain keys equal to the first key here.
    let (mut low, mut high) = (frames.start, frames.end);
    while low < high {
        let mid = low + (high - low) / 2;
        if before(read_record(file, mid, scratch)) {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    if low > frames.start {
        let frame = low - 1;
        let bytes = read_record(file, frame, scratch);
        let mut at = 0;
        while at < bytes.len() {
            let rest = &bytes[at..];
            if !before(rest) {
                return (frame, at);
            }
            let size = runfile::entry_span(rest, keyed)
                .expect("a complete run entry")
                .len;
            assert!(size != 0, "an empty run entry");
            at += size;
        }
    }
    (low, 0)
}

fn clipped_records(
    file: &mut OpenRuns,
    run: usize,
    cmp: &KeyCompare,
    (low, high): (Option<IndexTuple>, Option<IndexTuple>),
    scratch: &mut Vec<u64>,
) -> Records {
    let physical = file.reader().find_records(run, 0);
    let (start, first_skip) = low.map_or((physical.start, 0), |pivot| {
        lower_bound(file, physical.clone(), cmp, pivot, scratch)
    });
    let (last, end) = high.map_or((physical.end, 0), |pivot| {
        lower_bound(file, physical, cmp, pivot, scratch)
    });
    let last_trim = if end == 0 {
        0
    } else {
        file.reader().record_bytes(last) - end
    };
    Records::trimmed(start..last + usize::from(end != 0), first_skip, last_trim)
}

/// The bytes of `input`'s parts.
fn input_bytes(input: &Input) -> usize {
    input.parts.iter().map(|&(_, len)| len).sum()
}

/// One input's part of its range in the merge's buffer, a run's or those
/// of runs that follow one another, the entries taken from `pos` up to
/// `end`; a tuple returned stays valid until the merge reads its next range.
struct RunCursor {
    worker: usize,
    pos: usize,
    end: usize,
}

impl RunCursor {
    /// The next entry of the part in `buf` (with its sort keys when
    /// `keyed`), or `None` at its end.
    fn next(&mut self, buf: &[u8], keyed: bool) -> Option<Keyed<'static>> {
        const HEADER: usize = size_of::<pgrx::pg_sys::IndexTupleData>();
        let bytes = &buf[self.pos..self.end];
        if bytes.len() < HEADER {
            return None;
        }
        let Some(span) = runfile::entry_span(bytes, keyed) else {
            error::internal("a run ends inside an entry");
        };
        let tuple = IndexTuple::at(bytes);
        let keys = if keyed {
            IndexTuple::keys_at(&bytes[maxalign(span.size) + 4..], span.keys)
        } else {
            &[]
        };
        self.pos += span.len;
        Some(Keyed { tuple, keys })
    }
}

/// The merge of one index's runs over a span of ranges (`RunFiles::merge`).
pub struct Merge<'a> {
    files: &'a RunFiles,
    index: usize,
    ranges: Range<usize>,
    cmp: &'a KeyCompare,
    unique: Option<Unique>,
    /// the most a range's runs are read whole (`RunFiles::merge_within`)
    budget: usize,
    /// the range's runs, one after another, 8-byte aligned: its size the
    /// sum their files give, read whole before the merge starts (the
    /// buffer of `files`, handed back when the merge is dropped); for a
    /// range past `budget`, a room of each input (`StreamCursor`)
    buf: Vec<u64>,
    cursors: Vec<Cursor>,
    /// cursor numbers whose current entry is the next to return, in
    /// descending key order (the smallest last), each with that entry as
    /// a sort buffer's (its first key column taken once, when it was read)
    queue: Vec<(usize, Entry)>,
    /// the cursor whose entry was returned last: advanced on the next call
    last: Option<usize>,
    /// the range's files of inputs merged first (`premerge_inputs`): their
    /// directory, and how many of the index's files (`RunFiles::opened`)
    /// come before them
    temps: Option<(PathBuf, usize)>,
    /// merging inputs first: the time, the entries' bytes written, and the
    /// most a group's merge held to read them
    premerge: (Duration, u64, usize),
    /// a range past `budget`: its inputs' records read a room at a time
    /// read on a thread
    ahead: Option<Aheads>,
    bounds: Option<(Option<IndexTuple>, Option<IndexTuple>)>,
    source_runs: usize,
}

/// The most bytes an input's records are read ahead into at a time (its
/// first record's when larger, which the buffer keeps once it is given
/// back), and all inputs' at once in those of 256 KiB: beside the merge's
/// buffer, they go with the range's largest record, not the budget or the
/// inputs' number or bytes.
const AHEAD_ONE: usize = 256 << 10;
const AHEAD_BYTES: usize = 8 << 20;

/// A range's inputs read a room at a time, their records read on a thread
/// given the index's files (`ReadAhead`) while the merge returns entries,
/// each copied into its input's room once that is read: the input whose
/// room's last entry is the smallest, the first to read its room out,
/// asked for first (Knuth's forecasting), a buffer kept for one asked for
/// when read.
struct Aheads {
    thread: ReadAhead,
    /// cursors whose rooms were not filled yet, asked for before
    unfilled: VecDeque<usize>,
    /// cursors not asked for, each with its room's last entry, in
    /// descending key order (the smallest last)
    due: Vec<(usize, Entry)>,
    /// each cursor's ask
    asks: Vec<Ask>,
    /// buffers to ask with, and how many more may be made
    free: Vec<Vec<u8>>,
    more: usize,
}

enum Ask {
    None,
    Asked,
    Read(Ahead),
}

impl Aheads {
    /// Ask for the records of `s` (cursor `c`) after its room's; false when
    /// it has none left.
    fn ask(&mut self, c: usize, s: &mut StreamCursor) -> bool {
        while s.records.frames.is_empty() {
            match s.parts.next() {
                Some(part) => s.records = part,
                None => return false,
            }
        }
        let mut buf = self.free.pop().unwrap_or_else(|| {
            self.more -= 1;
            Vec::new()
        });
        buf.resize(s.bytes.len().min(AHEAD_ONE), 0);
        self.thread.ask(c, s.file, s.records.frames(), buf);
        self.asks[c] = Ask::Asked;
        true
    }

    /// What was read for cursor `c`, once it is (those asked before it kept).
    fn take(&mut self, c: usize) -> Ahead {
        loop {
            if let Ask::Read(got) = std::mem::replace(&mut self.asks[c], Ask::None) {
                return got;
            }
            match self.thread.next() {
                Some(got) => {
                    let key = got.key;
                    self.asks[key] = Ask::Read(got);
                }
                None => error::internal("a merge's thread reading runs ahead panicked"),
            }
        }
    }
}

/// One input of a merge: a run in a file, read whole or a room at a time,
/// or the index held in memory (its position).
enum Cursor {
    Run(RunCursor),
    Stream(StreamCursor),
    Held(usize),
}

/// An input of a range past the merge's budget, read a room at a time:
/// its file (`RunFiles::opened`'s), the frames of its parts' records still
/// to read (the part's being read in `frames`, the next parts' in
/// `parts`), and the records of one part read last into its `bytes` of the
/// merge's buffer (its `room`), their entries taken up to `run`'s end.
struct StreamCursor {
    file: usize,
    parts: std::vec::IntoIter<Records>,
    records: Records,
    bytes: Range<usize>,
    run: RunCursor,
}

impl Drop for Merge<'_> {
    fn drop(&mut self) {
        // read on, the files are not given back (the thread is joined)
        if !std::thread::panicking() {
            self.stop_ahead();
        }
        self.files.buf.replace(std::mem::take(&mut self.buf));
        self.drop_premerged();
    }
}

impl Merge<'_> {
    /// Open the runs of the next range that has any; false when none is left.
    fn open_next_range(&mut self) -> bool {
        self.stop_ahead();
        self.drop_premerged();
        while let Some(range) = self.ranges.next() {
            let inputs = self.list_inputs(range);
            if self.bounds.is_some() {
                self.source_runs = inputs.iter().map(|input| input.parts.len()).sum::<usize>()
                    + usize::from(range == 0 && self.files.held(self.index).is_some());
            }
            let inputs = self.premerge_inputs(range, inputs);
            self.open_inputs(range, inputs);
            if !self.queue.is_empty() {
                return true;
            }
        }
        false
    }

    /// Range `range`'s inputs in the files: the runs that hold entries of
    /// it, a run that continues the one before it in key order (or the run
    /// before that, which had none of the range) in that one's input.
    fn list_inputs(&self, range: usize) -> Vec<Input> {
        let mut inputs: Vec<Input> = Vec::new();
        let mut scratch = Vec::new();
        for (f, file) in self.files.opened(self.index).iter_mut().enumerate() {
            let mut chained = false;
            for run in 0..file.reader().runs() {
                chained &= file.reader().continues(run);
                let len = if file.unranged {
                    let bounds = self.bounds.expect("the range's bounds");
                    clipped_records(file, run, self.cmp, bounds, &mut scratch).len(file.reader())
                } else {
                    file.reader().bytes(run, range) as usize
                };
                if len == 0 {
                    continue;
                }
                if !chained {
                    inputs.push(Input {
                        file: f,
                        ..Input::default()
                    });
                }
                let input = inputs.last_mut().expect("the range input");
                input.parts.push((run, len));
                chained = true;
            }
        }
        inputs
    }

    /// Range `range`'s `inputs`, while the records they hold at a time (the
    /// largest of each) pass the budget, a writer's of the fewest bytes
    /// merged first (`choose_premerge`), each group then one input.
    fn premerge_inputs(&mut self, range: usize, mut inputs: Vec<Input>) -> Vec<Input> {
        // read whole: their records' buffers fit, as the range does
        if inputs.iter().map(input_bytes).sum::<usize>() <= self.budget {
            return inputs;
        }
        let mut scratch = Vec::new();
        loop {
            let sizes: Vec<_> = {
                let mut opened = self.files.opened(self.index);
                let size = |input: &mut Input| {
                    let file = &mut opened[input.file];
                    if input.records.is_empty() {
                        let parts = input.parts.iter();
                        input.records = parts
                            .map(|&(run, _)| {
                                if file.unranged {
                                    let bounds = self.bounds.expect("the range's bounds");
                                    clipped_records(file, run, self.cmp, bounds, &mut scratch)
                                } else {
                                    Records::whole(file.reader().find_records(run, range))
                                }
                            })
                            .collect();
                        let records = input.records.iter().flat_map(Records::frames);
                        input.largest = records
                            .map(|f| file.reader().record_bytes(f))
                            .max()
                            .unwrap_or(0);
                    }
                    (file.worker, input.largest as u64, input_bytes(input) as u64)
                };
                inputs.iter_mut().map(size).collect()
            };
            let groups = choose_premerge(&sizes, self.budget as u64);
            if groups.is_empty() {
                return inputs;
            }
            let began = Instant::now();
            for group in groups {
                let largest = group.iter().map(|&i| sizes[i].1 as usize).max();
                let group: Vec<_> = group
                    .iter()
                    .map(|&i| std::mem::take(&mut inputs[i]))
                    .collect();
                let merged = self.merge_group(range, group, largest.unwrap_or(0));
                inputs.push(merged);
            }
            inputs.retain(|input| !input.parts.is_empty());
            self.premerge.0 += began.elapsed();
        }
    }

    /// A writer's `group` of range `range`'s inputs merged into a file of
    /// the job's own, its records past the cap up to `largest` (the group's
    /// largest record): read as one input of that writer.
    fn merge_group(&mut self, range: usize, group: Vec<Input>, largest: usize) -> Input {
        let (files, index) = (self.files, self.index);
        let file = files.opened(index).len();
        let (dir, _) = self
            .temps
            .get_or_insert_with(|| (create_job_dir(&files.dir, index, range), file));
        let path = dir.join(format!("p{file}"));
        let worker = files.opened(index)[group[0].file].worker;
        let (mut writer, written, fd) = create_run_file(&path, largest, PREMERGE_LEVEL);
        // the merge's buffer for the group's, which may be read whole
        files.buf.replace(std::mem::take(&mut self.buf));
        let mut merge = files.merge_within(index, range..range, self.cmp, self.unique, self.budget);
        merge.open_inputs(range, group);
        let entries = std::iter::from_fn(|| merge.next_entry().map(|k| (k.tuple.image(), k.keys)));
        let bytes = match writer.append_records(entries, RECORD_BYTES) {
            Ok(bytes) => bytes,
            Err(e) => raise_write(&written, runfile::errno_of(&e), format!("{e:#}"), &path),
        };
        if let Err(e) = writer.finish() {
            raise_write(&written, runfile::errno_of(&e), format!("{e:#}"), &path);
        }
        self.premerge.1 += bytes;
        self.premerge.2 = self.premerge.2.max(merge.window());
        drop(merge);
        self.buf = files.buf.take();
        let reader = match RunReader::open_records(&path, range) {
            Ok(reader) => reader,
            Err(e) => raise_read(runfile::errno_of(&e), format!("{e:#}"), &path),
        };
        let opened = OpenRuns {
            worker,
            unranged: false,
            path,
            reader: Some(reader),
            _fd: fd,
        };
        files.opened(index).push(opened);
        Input {
            file,
            parts: vec![(0, bytes as usize)],
            ..Input::default()
        }
    }

    /// The files read ahead given back.
    fn stop_ahead(&mut self) {
        if let Some(ahead) = self.ahead.take() {
            let Some(readers) = ahead.thread.finish() else {
                error::internal("a merge's thread reading runs ahead panicked")
            };
            let mut opened = self.files.opened(self.index);
            for (file, reader) in opened.iter_mut().zip(readers) {
                file.reader = Some(reader);
            }
        }
    }

    /// Ask for the next records of the inputs whose rooms are read out
    /// first while a buffer is left beside the one kept.
    fn ask_ahead(&mut self) {
        let Some(a) = &mut self.ahead else {
            return;
        };
        while a.free.len() + a.more > 1 {
            let Some(c) = a
                .unfilled
                .pop_front()
                .or_else(|| a.due.pop().map(|(c, _)| c))
            else {
                break;
            };
            if let (true, Cursor::Stream(s)) =
                (matches!(a.asks[c], Ask::None), &mut self.cursors[c])
            {
                a.ask(c, s);
            }
        }
    }

    /// The range's files of inputs merged first closed and removed.
    fn drop_premerged(&mut self) {
        if let Some((dir, runs)) = self.temps.take() {
            self.files.opened(self.index).truncate(runs);
            remove(&dir, true, true);
        }
    }

    /// Range `range`'s `inputs` read whole into the buffer one after
    /// another, a cursor each (after the held index's), or, past the
    /// budget, each in its part of the buffer (`room`), read whole when it
    /// fits, a room at a time otherwise; and their first entries queued.
    fn open_inputs(&mut self, range: usize, inputs: Vec<Input>) {
        self.cursors.clear();
        if range == 0 && self.files.held(self.index).is_some() {
            self.cursors.push(Cursor::Held(0));
        }
        let files = self.files;
        let total: usize = inputs.iter().map(input_bytes).sum();
        let streamed = total > self.budget;
        let share = share_left(inputs.iter().map(|i| i.largest), self.budget);
        let held = if streamed {
            inputs.iter().map(|i| room(i.largest, share)).sum()
        } else {
            total
        };
        // what it held before is read over
        self.buf.resize(held.div_ceil(8), 0);
        let bytes = shm::view_slice_bytes_mut::<u64, 8>(&mut self.buf).as_flattened_mut();
        let mut at = 0;
        let mut scratch = Vec::new();
        let reading = Instant::now();
        let mut opened = files.opened(self.index);
        for input in inputs {
            let file = &mut opened[input.file];
            // past the budget, an input that fits its room is read whole into it
            if streamed && input_bytes(&input) > room(input.largest, share) {
                let end = at + room(input.largest, share);
                self.cursors.push(Cursor::Stream(StreamCursor {
                    file: input.file,
                    parts: input.records.into_iter(),
                    records: Records::whole(0..0),
                    bytes: at..end,
                    run: RunCursor {
                        worker: file.worker,
                        pos: 0,
                        end: 0,
                    },
                }));
                at = end;
                continue;
            }
            let pos = at;
            for (i, &(run, len)) in input.parts.iter().enumerate() {
                // entries are MAXALIGNed, so each run's part starts 8-byte aligned
                let end = at + len;
                if file.unranged {
                    if let Some(records) = input.records.get(i) {
                        records.read(file, &mut bytes[at..end], &mut scratch);
                    } else {
                        let bounds = self.bounds.expect("the range's bounds");
                        let records = clipped_records(file, run, self.cmp, bounds, &mut scratch);
                        records.read(file, &mut bytes[at..end], &mut scratch);
                    }
                } else {
                    let reader = file.reader.as_mut().expect("a reader not read ahead");
                    if let Err(err) = reader.read(run, range, &mut bytes[at..end]) {
                        raise_read(runfile::errno_of(&err), format!("{err:#}"), &file.path);
                    }
                }
                at = end;
            }
            self.cursors.push(Cursor::Run(RunCursor {
                worker: file.worker,
                pos,
                end: at,
            }));
        }
        // streamed inputs' records read on a thread given the files
        let n = self.cursors.len();
        let streams: VecDeque<usize> = (0..n)
            .filter(|&c| matches!(self.cursors[c], Cursor::Stream(_)))
            .collect();
        if !streams.is_empty() {
            let readers = opened
                .iter_mut()
                .map(|f| f.reader.take().expect("a reader"));
            let thread = match ReadAhead::start(readers.collect()) {
                Ok(thread) => thread,
                Err(e) => raise_io(e, "could not start a thread to read runs".into()),
            };
            self.ahead = Some(Aheads {
                thread,
                unfilled: streams,
                due: Vec::new(),
                asks: (0..n).map(|_| Ask::None).collect(),
                free: Vec::new(),
                more: AHEAD_BYTES / AHEAD_ONE,
            });
        }
        drop(opened);
        files
            .read_ns
            .set(files.read_ns.get() + reading.elapsed().as_nanos() as u64);
        for c in 0..self.cursors.len() {
            self.ask_ahead();
            if let Some(t) = self.advance(c) {
                self.enqueue(c, t);
            }
        }
    }

    /// Cursor `c`'s next entry.
    fn advance(&mut self, c: usize) -> Option<Entry> {
        let buf = shm::view_slice_bytes::<u64, 8>(&self.buf).as_flattened();
        match &mut self.cursors[c] {
            Cursor::Run(r) => r
                .next(buf, self.cmp.has_sort_keys())
                .map(|k| self.cmp.entry(k.tuple, k.keys)),
            // its records read over only once their last entry was returned
            Cursor::Stream(s) => loop {
                let buf = shm::view_slice_bytes::<u64, 8>(&self.buf).as_flattened();
                if let Some(k) = s.run.next(&buf[s.bytes.clone()], self.cmp.has_sort_keys()) {
                    break Some(self.cmp.entry(k.tuple, k.keys));
                }
                let ahead = self.ahead.as_mut().expect("a streamed range reads ahead");
                if matches!(ahead.asks[c], Ask::None) && !ahead.ask(c, s) {
                    return None;
                }
                let reading = Instant::now();
                let got = ahead.take(c);
                let len = *got.read.as_ref().unwrap_or_else(|err| {
                    raise_read(
                        runfile::errno_of(err),
                        format!("{err:#}"),
                        &self.files.opened(self.index)[s.file].path,
                    )
                });
                // its last entry, read over, no longer told apart
                if let Some(at) = ahead.due.iter().position(|&(d, _)| d == c) {
                    ahead.due.remove(at);
                }
                let buf = shm::view_slice_bytes_mut::<u64, 8>(&mut self.buf).as_flattened_mut();
                let start = std::mem::take(&mut s.records.first_skip) as usize;
                let end = len
                    - if got.frames.is_empty() {
                        s.records.last_trim as usize
                    } else {
                        0
                    };
                let room = &mut buf[s.bytes.start..][..end - start];
                room.copy_from_slice(&got.buf[start..end]);
                (s.run.pos, s.run.end) = (0, room.len());
                s.records.frames = got.frames.start as u32..got.frames.end as u32;
                ahead.free.push(got.buf);
                let keyed = self.cmp.has_sort_keys();
                let mut scan = RunCursor { pos: 0, ..s.run };
                if let Some(k) = std::iter::from_fn(|| scan.next(room, keyed)).last() {
                    let last = self.cmp.entry(k.tuple, k.keys);
                    let at = ahead.due.partition_point(|(_, q)| {
                        self.cmp.compare_entries(q, &last) == std::cmp::Ordering::Greater
                    });
                    ahead.due.insert(at, (c, last));
                }
                let took = reading.elapsed().as_nanos() as u64;
                self.files.read_ns.set(self.files.read_ns.get() + took);
            },
            Cursor::Held(pos) => {
                let e = self
                    .files
                    .held(self.index)
                    .expect("the held index")
                    .get(*pos)?;
                *pos += 1;
                Some(*e)
            }
        }
    }

    fn enqueue(&mut self, c: usize, t: Entry) {
        let at = self.queue.partition_point(|(_, q)| {
            self.cmp.compare_entries(q, &t) == std::cmp::Ordering::Greater
        });
        self.queue.insert(at, (c, t));
    }

    /// tuplesort's enforceUnique between the entry about to go out and the
    /// next smallest one (equal keys inside one run were caught by its sort).
    fn check_unique(&self, t: Keyed) {
        if let (Some(u), Some((_, next))) = (&self.unique, self.queue.last()) {
            u.check(self.cmp, t, next.keyed());
        }
    }

    /// The process that wrote the run of the last entry.
    pub fn worker(&self) -> usize {
        match &self.cursors[self.last.expect("an entry was returned")] {
            Cursor::Run(r) => r.worker,
            Cursor::Stream(s) => s.run.worker,
            Cursor::Held(_) => 0,
        }
    }

    /// The next entry in key order, with its sort keys, valid until the
    /// next call; `None` at the end.
    pub fn next_entry(&mut self) -> Option<Keyed<'static>> {
        if let Some(c) = self.last.take() {
            if let Some(t) = self.advance(c) {
                self.enqueue(c, t);
            }
            self.ask_ahead();
        }
        if self.queue.is_empty() && !self.open_next_range() {
            return None;
        }
        let (c, e) = self.queue.pop().expect("a queued entry");
        let t = e.keyed();
        self.check_unique(t);
        self.last = Some(c);
        Some(t)
    }
}

/// tuplesort's ERROR for two equal keys of a unique index.
pub fn unique_violation(index: IndexRel, desc: TupDesc, t: IndexTuple) -> ! {
    let mut values = [Datum::from(0usize); INDEX_MAX_KEYS as usize];
    let mut isnull = [false; INDEX_MAX_KEYS as usize];
    t.deform(desc, &mut values, &mut isnull);
    let key = index::value_description(index, &values, &isnull);
    let name = btree::relation_name(index);
    let detail = if key.is_empty() {
        "Duplicate keys exist.".to_string()
    } else {
        format!("Key {key} is duplicated.")
    };
    error::raise_with_detail(
        pgrx::PgSqlErrorCode::ERRCODE_UNIQUE_VIOLATION,
        format!("could not create unique index \"{name}\""),
        detail,
    )
}

impl RunFiles {
    /// `merge` with `budget`, the bytes (MERGE_RANGE_BYTES) up to which a
    /// range's runs are read whole.
    pub fn merge_within<'a>(
        &'a self,
        index: usize,
        ranges: Range<usize>,
        cmp: &'a KeyCompare,
        unique: Option<Unique>,
        budget: usize,
    ) -> Merge<'a> {
        let mut merge = self.merge(index, ranges, cmp, unique);
        merge.budget = budget;
        merge
    }
}

impl Merge<'_> {
    pub(crate) fn set_bounds(&mut self, low: Option<IndexTuple>, high: Option<IndexTuple>) {
        self.bounds = Some((low, high));
    }

    pub(crate) fn source_runs(&self) -> usize {
        self.source_runs
    }

    /// The inputs of the range read last: its runs (one for runs that follow
    /// one another), and the held index.
    pub fn inputs(&self) -> usize {
        self.cursors.len()
    }

    /// The bytes it holds to read the range read last, or held to merge
    /// its inputs first when more: not the buffers read ahead.
    pub fn window(&self) -> usize {
        (self.buf.len() * 8).max(self.premerge.2)
    }

    /// What merging inputs first took, and the entries' bytes it wrote.
    pub fn premerged(&self) -> (Duration, u64) {
        (self.premerge.0, self.premerge.1)
    }
}
