mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;

#[test]
fn later_worker_notice_keeps_ranges_when_first_sample_is_empty() {
    let _dir = DataDir::new();
    pg_mock::mq::remote_output();
    pg_mock::index::partial_predicate(2);
    // Worker 1 starts at frame 16, whose first row is 139400.
    pg_mock::index::notice_on_expression_row(139_400);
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
    pg_mock::mq::client_notices();
    let result = pg_mock::call::ppbl_load(&[
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "PARALLEL_WORKERS=2",
        "MERGE_RANGE_BYTES=1048576",
    ]);
    pg_mock::parallel::remove_segments();
    result.expect("the partial indexed load with one NOTICE");
    let notices = pg_mock::mq::client_notices();
    assert_eq!(notices.len(), 1);
    assert!(notices[0]
        .windows(b"f: row 139400".len())
        .any(|field| field == b"f: row 139400"));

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
    eprintln!("later-worker NOTICE, sampled merge jobs {jobs}: {line}");
    assert!(
        jobs > 1,
        "the later worker has enough keys for ranges: {line}"
    );
    assert_eq!(pg_mock::index::leaf_entries().len(), 262_400);
    assert_eq!(pg_mock::index::expression_count(139_400), 1);
    for row in 1_000_001..=1_008_200 {
        assert_eq!(pg_mock::index::expression_count(row), 0);
    }
}
