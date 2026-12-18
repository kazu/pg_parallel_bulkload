//! A load whose range holds more of the runs than MERGE_RANGE_BYTES: its
//! merge reads each input a room at a time, so what it holds to read
//! them (the stage line's `window`) stays within the budget.  A TOAST
//! table's indexes have one range (no pivots), and the 80,400 chunks of
//! big_texts.csv.seek.zst's 400 values of 400,000 bytes (`1..400 | each
//! {|i| $"($i),('' | fill -c a -w 400000)"} | zstdsep save
//! --records-per-frame 10`, nushell's zstdsep plugin; the mock does not
//! compress a value) give each index's range more than the least budget.
//!
//! When the records of the inputs pass the budget too, the job merges a
//! writer's inputs first into a file of its own, an input then (the stage
//! line's `pre-merge`).  premerge.csv.seek.zst holds 1,000,001 to
//! 1,008,200 in its first frame, which the ranges are cut in, then 1 to
//! 262,400 in thirty-two frames of 8,200 rows, each below the one before
//! it, so that one process's runs of a frame each are thirty-two inputs of
//! range 0, each its records of 64 KiB (`let n = 8200; (1000001..1008200)
//! ++ (1..32 | each {|k| ((32 - $k) * $n + 1)..((33 - $k) * $n)} | flatten) | each
//! {|i| $"($i)"} | zstdsep save --records-per-frame $n`).  In
//! premerge_dup_in_group.csv.seek.zst the first row of the third frame is
//! the second's first, 254,201, as is the last frame's first in
//! premerge_dup_across.csv.seek.zst: the second and third frames' runs
//! are merged first together, the last one's never.

mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::index::{leaf_entries, leaf_entries_of};
use pg_mock::rel::Table;
use pg_mock::toast::{index_entry, TOAST_INDEXES};
use pgrx::pg_sys::Oid;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The calls of malloc and realloc for 32 to 64 KiB, a run's record
/// (RECORD_BYTES): ppbl.so's too, which the test's exported malloc and
/// realloc stand for (as a #[global_allocator] would not).
static RECORD_SIZED: AtomicUsize = AtomicUsize::new(0);

extern "C" {
    fn __libc_malloc(size: usize) -> *mut c_void;
    fn __libc_realloc(ptr: *mut c_void, size: usize) -> *mut c_void;
}

fn count_record_sized(size: usize) {
    if (32 << 10..=64 << 10).contains(&size) {
        RECORD_SIZED.fetch_add(1, Ordering::Relaxed);
    }
}

#[no_mangle]
unsafe extern "C" fn malloc(size: usize) -> *mut c_void {
    count_record_sized(size);
    // SAFETY: glibc's malloc, which malloc stands for.
    unsafe { __libc_malloc(size) }
}

/// The calls of pread64 on the thread a merge reads a streamed range's
/// records on, `ppbl read ahead`: ppbl.so's, which the test's exported
/// pread64 stands for.
static AHEAD_READS: AtomicUsize = AtomicUsize::new(0);

/// Those of a run file, not of a file merged first (`j<index>-r<range>/p<file>`).
static AHEAD_RUN_READS: AtomicUsize = AtomicUsize::new(0);

/// Whether `fd` is a file merged first, by its link in /proc.
fn merged_first(fd: i32) -> bool {
    let path = std::fs::read_link(format!("/proc/self/fd/{fd}")).unwrap_or_default();
    let dir = path.parent().and_then(|dir| dir.file_name()?.to_str());
    dir.is_some_and(|dir| dir.starts_with('j') && dir.contains("-r"))
}

extern "C" {
    fn __pread64(fd: i32, buf: *mut c_void, count: usize, offset: i64) -> isize;
}

#[no_mangle]
unsafe extern "C" fn pread64(fd: i32, buf: *mut c_void, count: usize, offset: i64) -> isize {
    // the thread's name in the kernel: ppbl.so's std is not the test's
    let mut name = [0u8; 16];
    // SAFETY: the calling thread, its name into a buffer of the most bytes.
    let got =
        unsafe { libc::pthread_getname_np(libc::pthread_self(), name.as_mut_ptr().cast(), 16) };
    if got == 0 && name.starts_with(b"ppbl read ahead\0") {
        AHEAD_READS.fetch_add(1, Ordering::Relaxed);
        if !merged_first(fd) {
            AHEAD_RUN_READS.fetch_add(1, Ordering::Relaxed);
        }
    }
    // SAFETY: glibc's pread64, which pread64 stands for.
    unsafe { __pread64(fd, buf, count, offset) }
}

#[no_mangle]
unsafe extern "C" fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    count_record_sized(size);
    // SAFETY: glibc's realloc of a block of its malloc.
    unsafe { __libc_realloc(ptr, size) }
}

#[test]
fn a_job_holds_its_budget_to_read_its_runs() {
    a_range_past_the_budget_is_read_a_room_an_input();
    streamed_inputs_share_the_merges_buffer();
    streamed_records_are_read_on_a_thread_of_their_own();
    inputs_that_fit_their_rooms_are_read_whole_on_the_backends_thread();
    inputs_past_the_budget_are_merged_first();
    inputs_merged_first_take_level_minus_5();
    duplicates_remove_the_rows_they_would_unmerged();
}

/// The stage line's KiB a job held to read its runs at most (`window`),
/// and MiB the jobs merged first (`pre-merge`).
fn held_and_premerged(line: &str) -> (u64, u64) {
    let after = |what| line.split_once(what).unwrap_or_else(|| panic!("{line}")).1;
    let window = after(" window ").split(' ').next().unwrap();
    let premerged = after(" pre-merge ").split(", ").nth(1).unwrap();
    let premerged = premerged.split(' ').next().unwrap();
    (window.parse().unwrap(), premerged.parse().unwrap())
}

fn a_range_past_the_budget_is_read_a_room_an_input() {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(Table {
        // the mock lists the TOAST table's indexes only with the invalid one
        invalid_toast_index: Some(true),
        ..pg_mock::texts::table(0)
    });
    let dir = env!("CARGO_MANIFEST_DIR");
    let input = format!("INPUT={dir}/tests/data/big_texts.csv.seek.zst");
    pg_mock::elog::take_reports();
    pg_mock::call::ppbl_load(&[
        "OUTPUT=public.texts",
        input.as_str(),
        "TYPE=CSV",
        // a pool's: the single process holds an index that fits its buffer
        "PARALLEL_WORKERS=2",
        "MERGE_RANGE_BYTES=1048576",
    ])
    .expect("the load");
    let line = pg_mock::elog::stage_line();
    let (window, _) = held_and_premerged(&line);
    assert!(window <= 1024, "{line}");
    for oid in TOAST_INDEXES {
        let leaf = leaf_entries_of(index_entry(Oid::from(oid)).expect("a TOAST index"));
        assert_eq!(leaf.len(), 80_400, "index {oid} has every chunk");
        assert!(
            leaf.windows(2).all(|w| w[0].0 < w[1].0),
            "index {oid} is in (chunk_id, chunk_seq) order"
        );
    }
}

/// Inputs read a room at a time read it into their parts of the merge's
/// one buffer, not into a buffer each: premerge.csv.seek.zst's 32 inputs
/// of range 0 within 3 MiB (their largest records 2 MiB, the range more)
/// take fewer allocations of a record's size than there are inputs, and
/// their rooms, their largest records and an even share of what those
/// leave of the budget, fill it but for their 8-byte alignment.
fn streamed_inputs_share_the_merges_buffer() {
    let before = RECORD_SIZED.load(Ordering::Relaxed);
    let options = ["PARALLEL_WORKERS=1", "MERGE_RANGE_BYTES=3145728"];
    load(pg_mock::numbers::table(0), "premerge", &options).expect("the load");
    let allocated = RECORD_SIZED.load(Ordering::Relaxed) - before;
    let line = pg_mock::elog::stage_line();
    let (window, premerged) = held_and_premerged(&line);
    assert!((3071..=3072).contains(&window) && premerged == 0, "{line}");
    assert!(allocated < 32, "{allocated} allocations of a record's size");
}

/// A range read a room an input at a time has its records read on a thread
/// while it merges, not on the backend's: premerge.csv.seek.zst's 32 inputs
/// of range 0 within 3 MiB, each read there at least once.
fn streamed_records_are_read_on_a_thread_of_their_own() {
    let before = AHEAD_READS.load(Ordering::Relaxed);
    let options = ["PARALLEL_WORKERS=1", "MERGE_RANGE_BYTES=3145728"];
    load(pg_mock::numbers::table(0), "premerge", &options).expect("the load");
    let reads = AHEAD_READS.load(Ordering::Relaxed) - before;
    assert!(reads >= 32, "{reads} reads on the thread reading ahead");
}

/// An input of a range past the budget that fits its room is read whole
/// into it on the backend's thread: premerge_one_record.csv.seek.zst,
/// premerge.csv.seek.zst's layout in two hundred frames of 1,000 rows (`let
/// n = 1000; (1000001..1001000 | each {|i| $i}) ++ (1..200 | each {|k| ((200 -
/// $k) * $n + 1)..((201 - $k) * $n) | each {|i| $i}} | flatten) | each {|i|
/// $"($i)"} | zstdsep save --records-per-frame $n`), is two hundred inputs
/// of range 0 of a record each; within 1 MiB it merges inputs first, and
/// those of the run files left fit their rooms, so the thread reading ahead
/// reads only the files merged first.
fn inputs_that_fit_their_rooms_are_read_whole_on_the_backends_thread() {
    let reads = || {
        let ahead = AHEAD_READS.load(Ordering::Relaxed);
        (ahead, AHEAD_RUN_READS.load(Ordering::Relaxed))
    };
    let before = reads();
    let options = ["PARALLEL_WORKERS=1", "MERGE_RANGE_BYTES=1048576"];
    let leaf = load(pg_mock::numbers::table(0), "premerge_one_record", &options);
    let keys: Vec<i32> = (1..=200_000).chain(1_000_001..=1_001_000).collect();
    assert_eq!(leaf.expect("the load").0, keys, "every key in order");
    let (_, premerged) = held_and_premerged(&pg_mock::elog::stage_line());
    let (ahead, runs) = (reads().0 - before.0, reads().1 - before.1);
    assert!(
        premerged > 0 && ahead > 0,
        "{premerged} MiB merged first, {ahead} reads ahead"
    );
    assert_eq!(runs, 0, "reads ahead of the run files");
}

fn inputs_past_the_budget_are_merged_first() {
    let leaf = load_numbers("premerge", &[]).expect("the load");
    let line = pg_mock::elog::stage_line();
    let keys: Vec<i32> = (1..=262_400).chain(1_000_001..=1_008_200).collect();
    assert_eq!(leaf, keys, "every key in order");
    let (window, premerged) = held_and_premerged(&line);
    assert!(window <= 1024, "{line}");
    assert!(premerged > 0, "{line}");
    // equal keys of two inputs merged first together, and of one of those
    // and one merged after them
    for input in ["premerge_dup_in_group", "premerge_dup_across"] {
        let error = load_numbers(input, &[]).expect_err("a unique violation");
        assert!(error.contains("unique index"), "{input}: {error}");
    }
}

/// The files merged first are written at zstd level -5, whatever the runs'
/// RUN_COMPRESSION_LEVEL: as large at 1 and 19 as at -5, by the sizes their
/// removal logs (log_temp_files is 0 in the mock).
fn inputs_merged_first_take_level_minus_5() {
    let merged_first = |level| {
        load_numbers("premerge", &[level]).expect("the load");
        let sizes: Vec<u64> = pg_mock::elog::take_reports()
            .into_iter()
            .filter(|r| r.message.contains("-r0/p"))
            .map(|r| r.message.rsplit_once(", size ").unwrap().1.parse().unwrap())
            .collect();
        assert!(!sizes.is_empty(), "{level}: no file merged first");
        sizes.iter().sum::<u64>()
    };
    let fast = merged_first("RUN_COMPRESSION_LEVEL=-5");
    for level in ["RUN_COMPRESSION_LEVEL=1", "RUN_COMPRESSION_LEVEL=19"] {
        assert_eq!(merged_first(level), fast, "{level}");
    }
}

/// Duplicates of the unique index (DUPLICATE_ERRORS) remove the same rows
/// whether the job merged inputs first or not, by one process and by two.
/// premerge_dup_rows.csv.seek.zst holds premerge.csv.seek.zst's keys as
/// texts rows told apart by their number, the first rows of frames 16, 17,
/// 11 and 18 taking the first keys of frames 2, 3, 8 and 1 (`let d = {'16':
/// 246001, '17': 237801, '11': 196801, '18': 254201}; <premerge's keys> |
/// enumerate | each {|r| let f = $r.index // $n | into string; let k = if
/// $r.index mod $n == 0 and $f in $d { $d | get $f } else { $r.item };
/// $"($k),r($r.index)"} | zstdsep save --records-per-frame $n`).
fn duplicates_remove_the_rows_they_would_unmerged() {
    for workers in ["PARALLEL_WORKERS=1", "PARALLEL_WORKERS=2"] {
        let removed = |budget| {
            let options = [workers, budget, "DUPLICATE_ERRORS=4"];
            let texts = pg_mock::texts::table(0);
            let (_, removed) = load(texts, "premerge_dup_rows", &options).expect("the load");
            let (_, premerged) = held_and_premerged(&pg_mock::elog::stage_line());
            let mut rows: Vec<String> = removed.lines().map(str::to_owned).collect();
            rows.sort();
            (premerged, rows)
        };
        let (premerged, merged_first) = removed("MERGE_RANGE_BYTES=1048576");
        assert!(premerged > 0, "{workers}: no input merged first");
        let (premerged, unmerged) = removed("MERGE_RANGE_BYTES=1073741824");
        assert_eq!(premerged, 0, "{workers}");
        assert_eq!(merged_first.len(), 4, "{workers}: {merged_first:?}");
        assert_eq!(merged_first, unmerged, "{workers}");
    }
}

/// A load of tests/data's `input` into `table` with a unique index, a run a
/// frame, and `options`: the keys of the index's leaves and the rows its
/// duplicates removed (DUPLICATE_BADFILE), its reports left to take; or the
/// load's ERROR.  Either way no file is left in the temporary directory.
fn load(table: Table, input: &str, options: &[&str]) -> Result<(Vec<i32>, String), String> {
    let _dir = DataDir::new();
    let output = format!("OUTPUT=public.{}", table.name);
    pg_mock::rel::set_table(Table {
        indexed: true,
        unique: true,
        ..table
    });
    let dir = env!("CARGO_MANIFEST_DIR");
    let input = format!("INPUT={dir}/tests/data/{input}.csv.seek.zst");
    let badfile = std::env::current_dir().unwrap().join("load.dup");
    let badfile_option = format!("DUPLICATE_BADFILE={}", badfile.display());
    pg_mock::elog::take_reports();
    let base = [
        output.as_str(),
        input.as_str(),
        "TYPE=CSV",
        "RUN_RECORDS=1",
        badfile_option.as_str(),
    ];
    let loaded = pg_mock::call::ppbl_load(&[&base[..], options].concat());
    pg_mock::parallel::remove_segments();
    let left: Vec<_> = std::fs::read_dir("base/pgsql_tmp").unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
    loaded.map_err(|error| error.message)?;
    let removed = std::fs::read_to_string(badfile).unwrap_or_default();
    let leaf = leaf_entries().into_iter().map(|(key, _)| key).collect();
    Ok((leaf, removed))
}

/// `load` into the numbers table by one process within the least budget.
fn load_numbers(input: &str, options: &[&str]) -> Result<Vec<i32>, String> {
    let least = ["PARALLEL_WORKERS=1", "MERGE_RANGE_BYTES=1048576"];
    let options = [&least[..], options].concat();
    load(pg_mock::numbers::table(0), input, &options).map(|(leaf, _)| leaf)
}
