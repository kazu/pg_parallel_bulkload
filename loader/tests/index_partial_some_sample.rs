mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;

#[test]
fn partial_index_keeps_ranges_when_some_first_frame_rows_match() {
    let _dir = DataDir::new();
    pg_mock::index::partial_predicate(1);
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
    eprintln!("partial sampled merge jobs {jobs}: {line}");
    assert!(
        jobs > 1,
        "the matching first-frame rows should split the merge"
    );
    assert_eq!(pg_mock::index::leaf_entries().len(), 135_300);
    for row in 1_000_001..=1_008_200 {
        assert_eq!(
            pg_mock::index::expression_count(row),
            u32::from(row % 2 == 0),
            "expression evaluation of first-frame row {row}"
        );
    }
}
