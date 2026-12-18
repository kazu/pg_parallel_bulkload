mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;

#[test]
fn partial_index_uses_other_workers_samples_when_first_frame_has_no_matches() {
    let _dir = DataDir::new();
    pg_mock::index::partial_predicate(2);
    pg_mock::index::record_expression_evaluations_up_to(1_008_200);
    pg_mock::rel::set_table(pg_mock::rel::Table {
        indexed: true,
        ..table(0)
    });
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
    pg_mock::parallel::remove_segments();
    result.expect("the partial indexed load");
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
    eprintln!("first input frame excluded, sampled merge jobs {jobs}: {line}");
    assert!(
        jobs > 1,
        "another worker's sampled frame should still split the merge: {line}"
    );
    assert_eq!(pg_mock::index::leaf_entries().len(), 262_400);
    for row in 1_000_001..=1_008_200 {
        assert_eq!(
            pg_mock::index::expression_count(row),
            0,
            "excluded first-frame row {row} must not evaluate its expression"
        );
    }
}
