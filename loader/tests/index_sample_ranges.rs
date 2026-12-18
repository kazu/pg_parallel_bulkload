mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;

/// The default DIRECT path uses its first-frame sample to split an indexed
/// load into more than one merge job.  The input has enough index entries
/// for several 1 MiB ranges.
#[test]
fn normal_indexed_load_keeps_sampled_merge_ranges() {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(pg_mock::rel::Table {
        indexed: true,
        ..table(0)
    });
    pg_mock::index::expression_index(true);
    let input = format!(
        "INPUT={}/tests/data/premerge.csv.seek.zst",
        env!("CARGO_MANIFEST_DIR")
    );
    pg_mock::elog::take_reports();
    let result = pg_mock::call::ppbl_load(&[
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "PARALLEL_WORKERS=2",
        "MERGE_RANGE_BYTES=1048576",
    ]);
    pg_mock::index::expression_index(false);
    pg_mock::parallel::remove_segments();
    result.expect("the normal indexed load");
    let line = pg_mock::elog::stage_line();
    let jobs: usize = line
        .split_once(", jobs ")
        .unwrap_or_else(|| panic!("no merge jobs in {line}"))
        .1
        .split(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    eprintln!("sampled merge jobs {jobs}: {line}");
    assert!(
        jobs > 1,
        "the first-frame sample should split the merge: {line}"
    );
}
