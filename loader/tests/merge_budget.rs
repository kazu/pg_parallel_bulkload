//! A load whose range holds more of the runs than MERGE_RANGE_BYTES: its
//! merge reads each input a part at a time, so what it holds to read them
//! (the stage line's `window`) stays within the budget.  A TOAST table's
//! indexes have one range (no pivots), and the 80,400 chunks of
//! big_texts.csv.seek.zst's 400 values of 400,000 bytes (`1..400 | each
//! {|i| $"($i),('' | fill -c a -w 400000)"} | zstdsep save
//! --records-per-frame 10`, nushell's zstdsep plugin; the mock does not
//! compress a value) give each index's range more than the least budget.
//!
//! An input read a part at a time opens its file only to read a block,
//! counted in fd.c's budget meanwhile.  When the parts of the inputs pass
//! the budget too, it merges a writer's inputs first into a file of its
//! own, an input then (the stage line's `pre-merge`).  One process's runs of
//! premerge.csv.seek.zst are thirty-three inputs of range 0 over 8 MiB,
//! each read in parts of 64 KiB: it holds 1,000,001 to 1,008,200 in its
//! first frame, which the ranges are cut in, then 1 to 262,400 in
//! thirty-two frames of 8,200 rows, each below the one before it (`let n =
//! 8200; (1000001..1008200) ++ (1..32 | each {|k| ((32 - $k) * $n +
//! 1)..((33 - $k) * $n)} | flatten) | each {|i| $"($i)"} | zstdsep save
//! --records-per-frame $n`).  In premerge_dup_in_group.csv.seek.zst the
//! first row of the third frame is the second's first, 254,201, as is the
//! last frame's first in premerge_dup_across.csv.seek.zst: the second and
//! third frames' runs are merged first together, the last one's never.

mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::index::{leaf_entries, leaf_entries_of};
use pg_mock::rel::Table;
use pg_mock::toast::{index_entry, TOAST_INDEXES};
use pgrx::pg_sys::Oid;

#[test]
fn a_job_holds_its_budget_to_read_its_runs() {
    a_range_past_the_budget_is_read_a_part_an_input();
    inputs_past_the_budget_are_merged_first();
    inputs_past_the_files_fd_c_lets_open_are_not_merged_first();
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

fn a_range_past_the_budget_is_read_a_part_an_input() {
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
    assert_eq!(pg_mock::file::external_fds(), 0, "the leader's files");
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

/// Inputs whose parts fit the budget are not merged first however many
/// they are, more than fd.c grants the job to keep open (AcquireExternalFD)
/// included: an input holds no file between its reads, so the merge holds
/// one file at a time, not one an input.
fn inputs_past_the_files_fd_c_lets_open_are_not_merged_first() {
    pg_mock::file::set_external_fd_limit(8);
    pg_mock::file::take_most_external_fds();
    let numbers = pg_mock::numbers::table(0);
    let options = ["PARALLEL_WORKERS=1", "MERGE_RANGE_BYTES=4194304"];
    let loaded = load(numbers, "premerge", &options);
    pg_mock::file::set_external_fd_limit(usize::MAX);
    let most = pg_mock::file::take_most_external_fds();
    let (leaf, _) = loaded.expect("the load");
    let line = pg_mock::elog::stage_line();
    let keys: Vec<i32> = (1..=262_400).chain(1_000_001..=1_008_200).collect();
    assert_eq!(leaf, keys, "every key in order");
    let (_, premerged) = held_and_premerged(&line);
    assert_eq!(premerged, 0, "{most} files at most: {line}");
    assert_eq!(most, 1, "files at most");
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
/// load's ERROR.  Either way no file is left in the temporary directory,
/// and the leader's files read a part at a time are given back to fd.c.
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
    assert_eq!(pg_mock::file::external_fds(), 0, "the leader's files");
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
