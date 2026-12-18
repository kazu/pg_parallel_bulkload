//! Loads whose runs follow one another in key order (sortbuf.rs
//! `follows_run`): a merge reads a process's runs that do as one input,
//! which the stage line counts (`inputs`, beside the `runs` it merges).
//! Runs that do not follow stay inputs of their own, and a unique index's
//! runs do not follow at equal keys, which the merge then finds between
//! its inputs.
//!
//! The inputs hold the numbers 1 to 1000: numbers.csv.seek.zst in key
//! order (pg_mock/numbers.rs), and in frames of 50 rows (`zstdsep save
//! --records-per-frame 50`, nushell's zstdsep plugin) interleaved.csv.seek.zst
//! the even ones and then the odd ones, each in key order (`(seq 2 2 1000)
//! ++ (seq 1 2 999)`), descending.csv.seek.zst the same in descending
//! order (`(seq 1000 -2 2) ++ (seq 999 -2 1)`), and seam.csv.seek.zst
//! with 50 twice, ending the first frame and starting the second (`(seq 1
//! 50) ++ (seq 50 999)`).

mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::index::leaf_entries;
use pg_mock::numbers::table;
use pg_mock::rel::Table;

/// The `<min>..<max>` after `what` in the stage line.
fn span(line: &str, what: &str) -> (u32, u32) {
    let at = line
        .find(&format!(" {what} "))
        .unwrap_or_else(|| panic!("no {what} in {line}"));
    let (min, rest) = line[at + what.len() + 2..].split_once("..").unwrap();
    let max = rest.split(|c: char| !c.is_ascii_digit()).next().unwrap();
    (min.parse().unwrap(), max.parse().unwrap())
}

/// A load of tests/data's `input` into the numbers table with its B-tree
/// index, `unique` or not, by `workers`, a run a frame: the index holds
/// every key in order, and the stage line's fewest and most runs and
/// inputs of a range's job; or the load's ERROR.
fn load(input: &str, unique: bool, workers: &str) -> Result<[(u32, u32); 2], String> {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(Table {
        indexed: true,
        unique,
        ..table(0)
    });
    let dir = env!("CARGO_MANIFEST_DIR");
    let input = format!("INPUT={dir}/tests/data/{input}.csv.seek.zst");
    pg_mock::elog::take_reports();
    let loaded = pg_mock::call::ppbl_load(&[
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "RUN_RECORDS=1",
        workers,
    ]);
    pg_mock::parallel::remove_segments();
    loaded.map_err(|error| error.message)?;
    let leaf: Vec<i32> = leaf_entries().into_iter().map(|(key, _)| key).collect();
    assert_eq!(leaf, (1..=1000).collect::<Vec<_>>(), "every key in order");
    let line = pg_mock::elog::stage_line();
    Ok([span(&line, "runs"), span(&line, "inputs")])
}

#[test]
fn a_process_runs_in_key_order_are_one_input() {
    let (one, two) = ("PARALLEL_WORKERS=1", "PARALLEL_WORKERS=2");
    // in key order: one process's runs one input, at distinct keys of a
    // unique index too
    for unique in [false, true] {
        let [runs, inputs] = load("numbers", unique, one).unwrap();
        assert!(runs.1 > 1, "runs {runs:?}");
        assert_eq!(inputs, (1, 1), "unique {unique}");
    }

    // each process's rows in key order, over every key: a range's job
    // merges an input of each
    let [runs, inputs] = load("interleaved", false, two).unwrap();
    assert!(runs.1 > 2, "runs {runs:?}");
    assert_eq!(inputs.1, 2);

    // no run follows the one before
    let [runs, inputs] = load("descending", false, two).unwrap();
    assert_eq!(inputs, runs);

    // the first run ends with the key the second starts with
    let error = load("seam", true, one).expect_err("a unique violation");
    assert!(error.contains("unique index"), "{error}");
}
