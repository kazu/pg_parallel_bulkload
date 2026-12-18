//! The runs of sorted index entries (notes/T5.md 2, 4).  A process's sort
//! buffer is sorted and cut at the index's range pivots, and each key range
//! of it is one run in a file of its own: the range's entries (MAXALIGNed
//! images in key order, with their sort keys) as lz4 blocks
//! (`ppbl_ring::runfile`), and nothing else; a process compresses all its
//! runs through one buffer.  A load's runs are in one directory of its own in
//! RUN_DIR, or else in the temporary directory fd.c would use
//! (`temp_tablespaces`; a restart empties that one), a subdirectory per index and range (`i<index>-r<range>`), each file
//! named for its writing process, its run's number, the number of the first
//! run of its chain (the runs that follow one another in key order), its
//! entries' bytes and its largest entry's
//! (`w<w>-k<k>-s<chain>-b<bytes>-e<largest>`).  The files count
//! as fd.c's temporary files do: under `temp_file_limit` while they are
//! written (a sum of the run files alone, not with fd.c's of the process's
//! other temporary files), in the statistics and `log_temp_files` when they
//! are removed.
//!
//! A merge lists its range's directory, adds up the runs' bytes their names
//! give, and decompresses the runs whole one after another into one buffer
//! of that size, so it holds its range's bytes and no more (notes/T5.md 5),
//! a process's runs of one chain one input.  Past its budget
//! (MERGE_RANGE_BYTES), it decompresses instead a block of each input at a
//! time into its part of that buffer, of `RECORD_BYTES` (or less, for a
//! smaller input; its largest entry at least), its file open only to read
//! one, counted in fd.c's budget; while those parts pass the budget too,
//! it merges first a writer's inputs of the fewest bytes into a run file
//! of its own (`choose_premerge`), one input then, its files removed once
//! the range is read.
//! Once its job is done, it removes the range's files and directory
//! (`remove_range`): it alone reads them, and no run is written by then.
//! The directory goes with the load, however it ends
//! (an ERROR or a FATAL included): the pool's once its workers are stopped,
//! when the leader detaches its segment; the single process's with its
//! `LocalDir`.

use std::cell::{Cell, RefCell};
use std::fmt::Display;
use std::fs;
use std::io::{self, Seek, Write};
use std::mem::size_of;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use ppbl_ring::merge_budget::choose_premerge;
use ppbl_ring::runfile::{self, RunCompressor, RunDecompressor, RunName};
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
    /// from the sorted entries to their files written), the compression in
    /// it and its files' writes alone; the files' bytes and the runs' bytes
    /// before compression (for the stage line)
    sort_ns: u64,
    run_write_ns: u64,
    compress_ns: u64,
    write_ns: u64,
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
    pub compress_secs: f64,
    pub write_secs: f64,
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
        s.compress_secs += t.compress_ns as f64 / 1e9;
        s.write_secs += t.write_ns as f64 / 1e9;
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

/// The directory of a load's runs, as the leader made it.
#[repr(C)]
struct RunDir {
    len: u64,
    path: [u8; DIR_BYTES],
}

// SAFETY: repr(C), all-zero valid (an empty path).
unsafe impl Pod for RunDir {}

/// Bytes of the shared area of a pool of `nprocesses` writers, each keeping
/// `stat_indexes` indexes apart.
pub fn estimate_shared(nprocesses: usize, stat_indexes: usize) -> usize {
    maxalign(SharedFileSet::SIZE)
        + maxalign(size_of::<RunDir>())
        + nprocesses * layout(stat_indexes).bytes()
}

/// The leader, before the workers start: the run directory `dir` in the
/// area, and with a pool's segment the file set of its duplicates' logs.
pub fn init_shared(region: shm::Region, seg: Option<&Segment>, dir: &Path) {
    if let Some(seg) = seg {
        SharedFileSet::init(region.sub(0, SharedFileSet::SIZE), seg);
    }
    let path = dir.as_os_str().as_encoded_bytes();
    assert!(path.len() <= DIR_BYTES, "a run directory's path fits");
    let d = shm::view_mut::<RunDir>(dir_region(region).bytes_mut());
    d.len = path.len() as u64;
    d.path[..path.len()].copy_from_slice(path);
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
/// `LocalDir`.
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

/// Remove the pool's run directory and what is in it, from the segment's
/// detach once the workers are stopped, each file counted as fd.c counts a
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
}

impl Drop for LocalDir {
    fn drop(&mut self) {
        local_dirs().retain(|p| *p != self.path);
        remove(&self.path, true, true);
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

/// The ERROR of a run file that could not be read (`errno`: of the system
/// call that failed, if one did): a file access error then, as the reads of
/// the run files were; an internal one when its contents are wrong.
fn raise_read(errno: Option<i32>, detail: impl Display, path: &Path) -> ! {
    let message = format!("could not read run file \"{}\"", path.display());
    match errno {
        Some(errno) => error::raise_file(errno, message),
        None => error::internal(format!("{message}: {detail}")),
    }
}

/// The subdirectory of index `index`'s range `range`.
fn range_dir(dir: &Path, index: usize, range: usize) -> PathBuf {
    dir.join(runfile::range_dir_name(index, range))
}

/// A run file: its name's fields, and where it is.
struct RunPath {
    name: RunName,
    path: PathBuf,
}

/// A range's runs as listed: its index, the range, the runs.
type Listed = (usize, usize, Rc<[RunPath]>);

#[derive(Clone, Copy)]
struct RunView {
    start: runfile::BlockLocation,
    skip: usize,
    len: u64,
    cap: usize,
}

impl RunView {
    fn read_next(
        &mut self,
        file: &Path,
        reader: &mut RunDecompressor,
        dst: &mut [u8],
        scratch: &mut Vec<u64>,
    ) -> usize {
        let picked = if self.skip == 0 && self.len >= self.cap as u64 && dst.len() >= self.cap {
            read_run_block(file, reader, &mut self.start, &mut dst[..self.cap])
        } else {
            scratch.resize(self.cap.div_ceil(8), 0);
            let bytes = shm::view_slice_bytes_mut::<u64, 8>(scratch).as_flattened_mut();
            let len = read_run_block(file, reader, &mut self.start, &mut bytes[..self.cap]);
            let picked = (len - self.skip).min(self.len as usize);
            dst[..picked].copy_from_slice(&bytes[self.skip..self.skip + picked]);
            picked
        };
        self.skip = 0;
        self.len -= picked as u64;
        picked
    }
}

fn read_run_block(
    file: &Path,
    reader: &mut RunDecompressor,
    location: &mut runfile::BlockLocation,
    dst: &mut [u8],
) -> usize {
    let runfile::BlockLocation { offset, left, seed } = location;
    let (len, next) = reader
        .read_block(file, *offset, dst, *left, seed)
        .unwrap_or_else(|err| raise_read(runfile::errno_of(&err), format!("{err:#}"), file));
    *offset = next;
    *left -= len as u64;
    len
}

fn run_block_locations(run: &RunPath, bytes: u64, largest: u64) -> Vec<runfile::BlockLocation> {
    runfile::block_locations(&run.path, bytes, largest)
        .unwrap_or_else(|err| raise_read(runfile::errno_of(&err), format!("{err:#}"), &run.path))
}

fn run_range_bytes(
    run: &RunPath,
    cmp: &KeyCompare,
    low: Option<IndexTuple>,
    high: Option<IndexTuple>,
    reader: &mut RunDecompressor,
    scratch: &mut Vec<u64>,
) -> u64 {
    let bytes = run.name.bytes;
    let largest = run.name.largest;
    let cap = runfile::part_bytes(bytes, largest);
    let blocks = run_block_locations(run, bytes, largest);
    let position = |(block, skip): (usize, usize)| {
        blocks
            .get(block)
            .map_or(bytes, |location| bytes - location.left + skip as u64)
    };
    let (start, skip) = low.map_or((0, 0), |pivot| {
        lower_bound(&run.path, &blocks, cap, cmp, pivot, reader, scratch)
    });
    let end = high.map_or(bytes, |pivot| {
        position(lower_bound(
            &run.path, &blocks, cap, cmp, pivot, reader, scratch,
        ))
    });
    end - position((start, skip))
}

fn lower_bound(
    path: &Path,
    blocks: &[runfile::BlockLocation],
    cap: usize,
    cmp: &KeyCompare,
    pivot: IndexTuple,
    reader: &mut RunDecompressor,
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
            let span = runfile::entry_span(bytes, keyed).expect("a complete run entry");
            let start = maxalign(span.size) + 4;
            &bytes[start..start + span.keys] < pivot_key.as_slice()
        } else {
            cmp.compare_keys(IndexTuple::at(bytes), pivot) == std::cmp::Ordering::Less
        }
    };
    scratch.resize(cap.div_ceil(8), 0);
    let scratch = shm::view_slice_bytes_mut::<u64, 8>(scratch).as_flattened_mut();
    let mut read = |block: usize, dst: &mut [u8]| {
        let mut location = blocks[block];
        read_run_block(path, reader, &mut location, dst)
    };
    let (mut low, mut high) = (0, blocks.len());
    while low < high {
        let mid = low + (high - low) / 2;
        let len = read(mid, scratch);
        if before(&scratch[..len]) {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    if low > 0 {
        let block = low - 1;
        let len = read(block, scratch);
        let mut at = 0;
        while at < len {
            let rest = &scratch[at..len];
            if !before(rest) {
                return (block, at);
            }
            at += runfile::entry_span(rest, keyed)
                .expect("a complete run entry")
                .len;
        }
    }
    (low, 0)
}

/// One input of a range's merge: runs of one chain, at their positions in
/// a list of runs (`RunFiles::range_files`).
type Input = (Rc<[RunPath]>, Range<usize>);

/// A process's runs while they are written.
pub struct RunWriter {
    dir: PathBuf,
    w: usize,
    /// the runs' compression, its context made once
    compressor: RunCompressor,
    /// each index's runs: the number the next one takes, and the first run
    /// of the last one's chain
    runs: Vec<(u32, u32)>,
    /// the trailer's place (none: a probe's writer); `pooled`: the stats are
    /// published there for the leader (the single process keeps its runs)
    trailer: Option<shm::Region>,
    pooled: bool,
    /// what it spent, published by `finish`, and on each of the area's stat
    /// indexes
    stats: Trailer,
    index: Vec<IndexNs>,
}

/// A run file being written, as the `Write` its stream goes to, its
/// writes timed and counted, and refused past `temp_file_limit` as fd.c's
/// FileWrite refuses them.
struct Timed<'w> {
    file: fs::File,
    path: &'w Path,
    /// the bytes written to the file so far
    size: u64,
    ns: &'w mut u64,
    bytes: &'w mut u64,
}

impl Write for Timed<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let limit = tempfile::temp_file_limit();
        if !usage().grow(buf.len() as u64, limit) {
            error::raise(
                pgrx::PgSqlErrorCode::ERRCODE_CONFIGURATION_LIMIT_EXCEEDED,
                format!("temporary file size exceeds \"temp_file_limit\" ({limit}kB)"),
            );
        }
        let writing = Instant::now();
        if let Err(e) = self.file.write_all(buf) {
            // only what reached the file stays counted, as its removal takes
            // the file's size off
            let reached = self.file.stream_position().map_or(0, |at| at - self.size);
            usage().shrink(buf.len() as u64 - reached);
            raise_io(
                e,
                format!("could not write to file \"{}\"", self.path.display()),
            );
        }
        self.size += buf.len() as u64;
        *self.ns += writing.elapsed().as_nanos() as u64;
        *self.bytes += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Write `entries` (in key order) as a run file at `path` through
/// `compressor`, the file's writes timed into `write_ns` and counted into
/// `bytes`: the entries' bytes and the largest entry's, and what the
/// compression took (the writes left out).
fn write_run<'a>(
    compressor: &mut RunCompressor,
    path: &Path,
    entries: impl Iterator<Item = (&'a [u8], &'a [u8])>,
    write_ns: &mut u64,
    bytes: &mut u64,
) -> ((u64, u64), u64) {
    let file = match fs::File::create(path) {
        Ok(file) => file,
        Err(e) => raise_io(e, format!("could not create file \"{}\"", path.display())),
    };
    let written = *write_ns;
    let out = Timed {
        file,
        path,
        size: 0,
        ns: &mut *write_ns,
        bytes,
    };
    let compressing = Instant::now();
    let sizes = match compressor.compress_run(out, entries) {
        Ok(sizes) => sizes,
        Err(e) => error::internal(format!("could not compress a run: {e:#}")),
    };
    let compress_ns = compressing.elapsed().as_nanos() as u64 - (*write_ns - written);
    (sizes, compress_ns)
}

impl RunWriter {
    /// Process `w`'s writer of the pool whose area the leader initialised
    /// with `stat_indexes` indexes kept apart.
    pub fn create(region: shm::Region, w: usize, stat_indexes: usize) -> RunWriter {
        let trailer = trailer_region(region, w, stat_indexes);
        RunWriter::over(dir(region), w, Some(trailer), true, stat_indexes)
    }

    /// The single process's writer; its stats go to the area's first
    /// trailer.
    pub fn temporary(region: shm::Region, stat_indexes: usize) -> RunWriter {
        let trailer = trailer_region(region, 0, stat_indexes);
        RunWriter::over(dir(region), 0, Some(trailer), false, stat_indexes)
    }

    /// A probe's writer, in its directory `dir`, with no area.
    pub fn probe(dir: &Path) -> RunWriter {
        RunWriter::over(dir.to_path_buf(), 0, None, false, 0)
    }

    fn over(
        dir: PathBuf,
        w: usize,
        trailer: Option<shm::Region>,
        pooled: bool,
        stat_indexes: usize,
    ) -> RunWriter {
        RunWriter {
            dir,
            w,
            compressor: RunCompressor::default(),
            runs: Vec::new(),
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

    /// Index `index`'s next run: its number, and that of the first run of
    /// its chain (itself unless it `continues` the one before it).
    fn next_run(&mut self, index: usize, continues: bool) -> (u32, u32) {
        if self.runs.len() <= index {
            self.runs.resize(index + 1, (0, 0));
        }
        let (next, chain) = &mut self.runs[index];
        *chain = if continues { *chain } else { *next };
        *next += 1;
        (*next - 1, *chain)
    }

    /// Write the entries, in key order, as one run of `index` cut into
    /// ranges at `cuts` (the positions where ranges 1.. begin): a file a
    /// range that has entries, in the chain of the run before it when it
    /// `continues` that one in key order (sortbuf.rs `follows_run`).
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
        let (k, chain) = self.next_run(index, continues);
        for (range, start, end) in runfile::ranges(cuts, entries.len()) {
            let range_entries = entries[start..end]
                .iter()
                .map(|e| (e.tuple.image(), e.keys));
            self.stats.compress_ns += self.write_file(index, range, k, chain, range_entries);
        }
        let took = writing.elapsed().as_nanos() as u64;
        self.stats.run_write_ns += took;
        stage::add_index_time(&mut self.index, index, 0, took);
    }

    /// Write `entries` (in key order) as the run of index `index`'s range
    /// `range` numbered `k`, in the chain `chain`: its file, named once its
    /// bytes are known.  What the compression took, the writes left out.
    fn write_file<'a>(
        &mut self,
        index: usize,
        range: usize,
        k: u32,
        chain: u32,
        entries: impl Iterator<Item = (&'a [u8], &'a [u8])>,
    ) -> u64 {
        let sub = range_dir(&self.dir, index, range);
        // in the load's directory, never made again once it is gone
        match fs::create_dir(&sub) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => raise_io(
                e,
                format!("could not create directory \"{}\"", sub.display()),
            ),
            _ => {}
        }
        let part = sub.join(RunName::writing_name(self.w, k));
        let ((raw_bytes, largest), compress_ns) = write_run(
            &mut self.compressor,
            &part,
            entries,
            &mut self.stats.write_ns,
            &mut self.stats.bytes,
        );
        let name = RunName {
            worker: self.w,
            k,
            chain,
            bytes: raw_bytes,
            largest,
        };
        let name = sub.join(name.to_name());
        if let Err(e) = fs::rename(&part, &name) {
            raise_io(e, format!("could not rename file \"{}\"", part.display()));
        }
        self.stats.raw_bytes += raw_bytes;
        compress_ns
    }

    /// What compressing its runs took so far, and writing their files (a
    /// probe's figures, which no trailer takes).
    pub fn write_times(&self) -> (Duration, Duration) {
        (
            Duration::from_nanos(self.stats.compress_ns),
            Duration::from_nanos(self.stats.write_ns),
        )
    }

    /// The stats published (a pool) or kept (none); the single process's
    /// run directory for its own reader.
    pub fn finish(self) -> Option<PathBuf> {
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
    unranged_workers: Vec<usize>,
    /// the single process's indexes whose entries all fit their sort buffer:
    /// sorted in memory, with the context their tuples live in and the
    /// blocks their keys live in, no run written
    held: Vec<Option<(Vec<Entry>, Context, Blocks)>>,
    /// the runs are this process's own (the single process's): removing
    /// them takes their bytes off its `temp_file_limit` count
    written: bool,
    /// the time spent reading the runs' entries
    read_ns: Cell<u64>,
    /// the runs' decompression, its context made once
    reader: RefCell<RunDecompressor>,
    /// One aligned block, reused when cutting the edge of an unranged run.
    view_scratch: RefCell<Vec<u64>>,
    /// the compression of the files a merge merges inputs into first, its
    /// buffer made once
    compressor: RefCell<RunCompressor>,
    /// the range last listed (`range_files`)
    listed: RefCell<Option<Listed>>,
    /// Lower key of the range in `listed`, valid until that job ends.
    lower_key: Cell<Option<IndexTuple>>,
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

    /// Find the parts of the unranged runs in this job's key range.
    pub(crate) fn prepare_range(
        &self,
        index: usize,
        range: usize,
        cmp: &KeyCompare,
        low: Option<IndexTuple>,
        high: Option<IndexTuple>,
    ) {
        if self.unranged_workers.is_empty() {
            return;
        }
        let mut runs = self.list_range(index, range);
        runs.retain(|r| !self.unranged_workers.contains(&r.name.worker));
        self.lower_key.set(low);
        let mut reader = self.reader.borrow_mut();
        let mut scratch = Vec::new();
        for mut run in self.list_range(index, 0) {
            if !self.unranged_workers.contains(&run.name.worker) {
                continue;
            }
            let _fd = ExternalFd::reserve();
            let bytes = run_range_bytes(&run, cmp, low, high, &mut reader, &mut scratch);
            if bytes != 0 {
                run.name.bytes = bytes;
                runs.push(run);
            }
        }
        runs.sort_by_key(|r| (r.name.worker, r.name.k));
        *self.listed.borrow_mut() = Some((index, range, runs.into()));
    }

    /// Keep only the logical length in the run list. Find the first block
    /// again when a reader reaches this run, so unopened runs need no view.
    fn view(
        &self,
        run: &RunPath,
        cmp: &KeyCompare,
        reader: &mut RunDecompressor,
    ) -> Option<RunView> {
        if !self.unranged_workers.contains(&run.name.worker) {
            return None;
        }
        // A premerge output does not have a pool run's filename.
        let physical = RunName::parse(run.path.file_name()?.to_str()?)?;
        let cap = runfile::part_bytes(physical.bytes, physical.largest);
        let mut start = runfile::BlockLocation {
            offset: 0,
            left: physical.bytes,
            seed: 0,
        };
        let mut skip = 0;
        if let Some(low) = self
            .lower_key
            .get()
            .filter(|_| physical.bytes != run.name.bytes)
        {
            let _fd = ExternalFd::reserve();
            let blocks = run_block_locations(run, physical.bytes, physical.largest);
            let (block, inside) = lower_bound(
                &run.path,
                &blocks,
                cap,
                cmp,
                low,
                reader,
                &mut self.view_scratch.borrow_mut(),
            );
            start = blocks[block];
            skip = inside;
        }
        Some(RunView {
            start,
            skip,
            len: run.name.bytes,
            cap,
        })
    }

    /// The single process's own runs, and the indexes it holds in memory.
    pub fn local(dir: PathBuf, held: Vec<Option<(Vec<Entry>, Context, Blocks)>>) -> RunFiles {
        RunFiles {
            dir,
            held,
            written: true,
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

    /// The runs of index `index`'s range `range`, by writer, then in their
    /// order; listed once for a job's calls on the same range in a row, as
    /// nothing is written to it in between.
    fn range_files(&self, index: usize, range: usize) -> Rc<[RunPath]> {
        if let Some((i, r, runs)) = &*self.listed.borrow() {
            if (*i, *r) == (index, range) {
                return Rc::clone(runs);
            }
        }
        let runs: Rc<[RunPath]> = self.list_range(index, range).into();
        *self.listed.borrow_mut() = Some((index, range, Rc::clone(&runs)));
        runs
    }

    fn list_range(&self, index: usize, range: usize) -> Vec<RunPath> {
        let sub = range_dir(&self.dir, index, range);
        let entries = match fs::read_dir(&sub) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => raise_io(e, format!("could not open directory \"{}\"", sub.display())),
        };
        let mut runs = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => raise_io(e, format!("could not read directory \"{}\"", sub.display())),
            };
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str().and_then(RunName::parse) else {
                continue; // a run still being written
            };
            runs.push(RunPath {
                name,
                path: entry.path(),
            });
        }
        runs.sort_by_key(|r| (r.name.worker, r.name.k));
        runs
    }

    /// How many runs have entries in index `index`'s range `range` (the
    /// held index counted for range 0), and their bytes.
    pub fn slices(&self, index: usize, range: usize) -> (usize, u64) {
        let runs = self.range_files(index, range);
        let held = usize::from(range == 0 && self.held(index).is_some());
        (runs.len() + held, runs.iter().map(|r| r.name.bytes).sum())
    }

    /// Remove index `index`'s range `range`'s runs and directory once its job
    /// merged them; each file counted as fd.c counts a temporary file it
    /// deletes, and what cannot be removed a warning, as the load's
    /// directories are removed at its end.
    pub fn remove_range(&self, index: usize, range: usize) {
        for run in self.range_files(index, range).iter() {
            if self.unranged_workers.contains(&run.name.worker) {
                continue;
            }
            let mut removed = |path: &Path, size| {
                if self.written {
                    usage().shrink(size);
                }
                report_removed(path, size, true);
            };
            if let Err(e) = tempfiles::remove_file(&run.path, &mut removed) {
                pgrx::warning!("could not remove file \"{}\": {e}", run.path.display());
            }
        }
        self.listed.take();
        self.lower_key.set(None);
        // Other range jobs can still be reading the same unranged file.
        if range == 0 && !self.unranged_workers.is_empty() {
            return;
        }
        let sub = range_dir(&self.dir, index, range);
        match fs::remove_dir(&sub) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                pgrx::warning!("could not remove directory \"{}\": {e}", sub.display())
            }
            _ => {}
        }
    }

    /// The entries of index `index` over `ranges`, in key order.  With
    /// `unique`, two entries with equal keys (NULLs apart unless
    /// `nulls_not_distinct`) are an ERROR, as tuplesort's enforceUnique.
    /// A range whose runs hold more than maintenance_work_mem is read a
    /// part an input at a time (`merge_within`), some inputs merged first
    /// when those parts pass it too.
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
            buf: Vec::new(),
            cursors: Vec::new(),
            queue: Vec::new(),
            last: None,
            temps: None,
            premerge: Default::default(),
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

/// One input's part of its range in the merge's buffer, a run's or those
/// of runs of one chain, the entries taken from `pos` up to `end`; a tuple
/// returned stays valid until the merge reads its next range.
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
    /// sum their names give, read whole before the merge starts; for a
    /// range past `budget`, a part of each input (`StreamCursor`)
    buf: Vec<u64>,
    cursors: Vec<Cursor>,
    /// cursor numbers whose current entry is the next to return, in
    /// descending key order (the smallest last), each with that entry as
    /// a sort buffer's (its first key column taken once, when it was read)
    queue: Vec<(usize, Entry)>,
    /// the cursor whose entry was returned last: advanced on the next call
    last: Option<usize>,
    /// the range's files of inputs merged first (`premerge_inputs`): their
    /// directory, and how many it holds
    temps: Option<(PathBuf, usize)>,
    /// merging inputs first: the time, the entries' bytes written, and the
    /// most a group's merge held to read them
    premerge: (Duration, u64, usize),
}

/// One input of a merge: runs in files, read whole or a part at a time, or
/// the index held in memory (its position).
enum Cursor {
    Run(RunCursor),
    Stream(StreamCursor),
    Held(usize),
}

/// An input of a range past the merge's budget, decompressed a block at a
/// time into its `bytes` of the merge's buffer (`input_bytes`:
/// `RECORD_BYTES` or the input, its largest entry at least): the runs of
/// `runs` from the one being read on, where that one's next block starts,
/// the entries' bytes it has left and the checksum of those before them,
/// and the entries taken up to `run`'s end.  No file stays open between
/// its blocks.
struct StreamCursor {
    runs: Rc<[RunPath]>,
    rest: Range<usize>,
    at: u64,
    left: u64,
    sum: u32,
    view: Option<RunView>,
    bytes: Range<usize>,
    run: RunCursor,
}

impl StreamCursor {
    /// Read the next block of its runs, the next run's first once one ends,
    /// into its bytes of `buf`, the run's file open only for that and
    /// counted in fd.c's budget meanwhile.  False when none was left.
    fn refill(&mut self, buf: &mut [u64], files: &RunFiles, cmp: &KeyCompare) -> bool {
        let reading = Instant::now();
        while self.left == 0 {
            if self.rest.len() == 1 {
                return false;
            }
            self.rest.start += 1;
            let run = &self.runs[self.rest.start];
            (self.at, self.left, self.sum) = (0, run.name.bytes, 0);
            self.view = files.view(run, cmp, &mut files.reader.borrow_mut());
        }
        let run = &self.runs[self.rest.start];
        let bytes = shm::view_slice_bytes_mut::<u64, 8>(buf).as_flattened_mut();
        let dst = &mut bytes[self.bytes.clone()];
        let _fd = ExternalFd::reserve();
        let mut reader = files.reader.borrow_mut();
        let len = if let Some(view) = &mut self.view {
            view.read_next(
                &run.path,
                &mut reader,
                dst,
                &mut files.view_scratch.borrow_mut(),
            )
        } else {
            let (len, next) =
                match reader.read_block(&run.path, self.at, dst, self.left, &mut self.sum) {
                    Ok(read) => read,
                    Err(err) => raise_read(runfile::errno_of(&err), format!("{err:#}"), &run.path),
                };
            self.at = next;
            len
        };
        self.left -= len as u64;
        (self.run.pos, self.run.end) = (0, len);
        files
            .read_ns
            .set(files.read_ns.get() + reading.elapsed().as_nanos() as u64);
        true
    }
}

/// The bytes the runs of an input hold, and those of the part it is read
/// in at a time past the budget (`runfile::part_bytes`).
fn input_bytes((runs, at): &Input) -> (u64, usize) {
    let runs = &runs[at.clone()];
    let bytes = runs.iter().map(|r| r.name.bytes).sum();
    let largest = runs.iter().map(|r| r.name.largest).max().unwrap_or(0);
    (bytes, runfile::part_bytes(bytes, largest))
}

impl Drop for Merge<'_> {
    fn drop(&mut self) {
        self.drop_premerged();
    }
}

impl Merge<'_> {
    /// Open the runs of the next range that has any; false when none is left.
    fn open_next_range(&mut self) -> bool {
        self.drop_premerged();
        while let Some(range) = self.ranges.next() {
            let inputs = self.list_inputs(range);
            let inputs = self.premerge_inputs(range, inputs);
            self.open_inputs(range, &inputs);
            if !self.queue.is_empty() {
                return true;
            }
        }
        false
    }

    /// Range `range`'s inputs in its directory, as runs of those it lists
    /// (`RunFiles::range_files`): a process's runs of one chain one, which
    /// follow one another there (in its runs' order).
    fn list_inputs(&self, range: usize) -> Vec<Input> {
        let runs = self.files.range_files(self.index, range);
        let mut at = 0;
        runs.chunk_by(|a, b| (a.name.worker, a.name.chain) == (b.name.worker, b.name.chain))
            .map(|chain| {
                at += chain.len();
                (Rc::clone(&runs), at - chain.len()..at)
            })
            .collect()
    }

    /// Range `range`'s `inputs`, past the budget while the parts they are
    /// read in (`input_bytes`) pass it too, a writer's of the fewest bytes
    /// merged first (`choose_premerge`), each group then one input.
    fn premerge_inputs(&mut self, range: usize, mut inputs: Vec<Input>) -> Vec<Input> {
        if inputs.iter().map(|i| input_bytes(i).0).sum::<u64>() <= self.budget as u64 {
            return inputs;
        }
        loop {
            let size = |input: &Input| {
                let (len, part) = input_bytes(input);
                (input.0[input.1.start].name.worker, part as u64, len)
            };
            let sizes: Vec<_> = inputs.iter().map(size).collect();
            let groups = choose_premerge(&sizes, self.budget as u64);
            if groups.is_empty() {
                return inputs;
            }
            let began = Instant::now();
            for group in groups {
                let group: Vec<Input> = group
                    .iter()
                    .map(|&i| (Rc::clone(&inputs[i].0), std::mem::take(&mut inputs[i].1)))
                    .collect();
                inputs.push(self.merge_group(range, &group));
            }
            inputs.retain(|(_, at)| !at.is_empty());
            self.premerge.0 += began.elapsed();
        }
    }

    /// A writer's `group` of range `range`'s inputs merged into a run file
    /// of the job's own, read as one input of that writer.
    fn merge_group(&mut self, range: usize, group: &[Input]) -> Input {
        let (files, index) = (self.files, self.index);
        let (dir, written) = self
            .temps
            .get_or_insert_with(|| (create_job_dir(&files.dir, index, range), 0));
        let path = dir.join(format!("p{written}"));
        *written += 1;
        let mut merge = files.merge_within(index, range..range, self.cmp, self.unique, self.budget);
        // the merge's buffer for the group's, which may be read whole
        merge.buf = std::mem::take(&mut self.buf);
        merge.open_inputs(range, group);
        let entries = std::iter::from_fn(|| merge.next_entry().map(|k| (k.tuple.image(), k.keys)));
        let (mut ns, mut wrote) = (0, 0);
        let mut compressor = files.compressor.borrow_mut();
        let ((bytes, largest), _) = write_run(&mut compressor, &path, entries, &mut ns, &mut wrote);
        self.premerge.1 += bytes;
        self.premerge.2 = self.premerge.2.max(merge.window());
        self.buf = std::mem::take(&mut merge.buf);
        let name = RunName {
            worker: group[0].0[group[0].1.start].name.worker,
            k: 0,
            chain: 0,
            bytes,
            largest,
        };
        let run: Rc<[RunPath]> = Rc::new([RunPath { name, path }]);
        (run, 0..1)
    }

    /// The range's files of inputs merged first removed.
    fn drop_premerged(&mut self) {
        if let Some((dir, _)) = self.temps.take() {
            remove(&dir, true, true);
        }
    }

    /// Range `range`'s `inputs` read whole into the buffer one after
    /// another, a cursor each (after the held index's), or, past the
    /// budget, each to be read a part at a time; and their first entries
    /// queued.
    fn open_inputs(&mut self, range: usize, inputs: &[Input]) {
        self.cursors.clear();
        if range == 0 && self.files.held(self.index).is_some() {
            self.cursors.push(Cursor::Held(0));
        }
        let files = self.files;
        let total = inputs.iter().map(|i| input_bytes(i).0).sum::<u64>() as usize;
        let streamed = total > self.budget;
        if !streamed {
            // what it held before is read over
            self.buf.resize(total.div_ceil(8), 0);
        }
        let bytes = shm::view_slice_bytes_mut::<u64, 8>(&mut self.buf).as_flattened_mut();
        let mut at = 0;
        let mut parts = 0;
        let reading = Instant::now();
        for i @ (runs, input) in inputs {
            let mut cursor = RunCursor {
                worker: runs[input.start].name.worker,
                pos: at,
                end: at,
            };
            if streamed {
                let (_, part) = input_bytes(i);
                self.cursors.push(Cursor::Stream(StreamCursor {
                    runs: Rc::clone(runs),
                    rest: input.clone(),
                    at: 0,
                    left: runs[input.start].name.bytes,
                    sum: 0,
                    view: files.view(&runs[input.start], self.cmp, &mut files.reader.borrow_mut()),
                    bytes: parts..parts + part,
                    run: cursor,
                }));
                parts += part;
                continue;
            }
            let mut reader = files.reader.borrow_mut();
            for run in &runs[input.clone()] {
                // entries are MAXALIGNed, so each run's part starts 8-byte aligned
                let end = at + run.name.bytes as usize;
                if let Some(mut view) = files.view(run, self.cmp, &mut reader) {
                    let _fd = ExternalFd::reserve();
                    let mut scratch = files.view_scratch.borrow_mut();
                    while at < end {
                        at += view.read_next(
                            &run.path,
                            &mut reader,
                            &mut bytes[at..end],
                            &mut scratch,
                        );
                    }
                } else if let Err(err) = reader.read_run(&run.path, &mut bytes[at..end]) {
                    raise_read(runfile::errno_of(&err), format!("{err:#}"), &run.path);
                }
                at = end;
            }
            cursor.end = at;
            self.cursors.push(Cursor::Run(cursor));
        }
        files
            .read_ns
            .set(files.read_ns.get() + reading.elapsed().as_nanos() as u64);
        if streamed {
            self.buf.resize(parts / 8, 0);
        }
        for c in 0..self.cursors.len() {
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
            // its block read over only once its last entry was returned
            Cursor::Stream(s) => loop {
                let buf = shm::view_slice_bytes::<u64, 8>(&self.buf).as_flattened();
                if let Some(k) = s.run.next(&buf[s.bytes.clone()], self.cmp.has_sort_keys()) {
                    break Some(self.cmp.entry(k.tuple, k.keys));
                }
                if !s.refill(&mut self.buf, self.files, self.cmp) {
                    break None;
                }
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
    /// The inputs of the range read last: its runs (one for runs that follow
    /// one another), and the held index.
    pub fn inputs(&self) -> usize {
        self.cursors.len()
    }

    /// The bytes it holds to read the range read last, or held to merge
    /// its inputs first when more.
    pub fn window(&self) -> usize {
        (self.buf.len() * 8).max(self.premerge.2)
    }

    /// What merging inputs first took, and the entries' bytes it wrote.
    pub fn premerged(&self) -> (Duration, u64) {
        (self.premerge.0, self.premerge.1)
    }
}
