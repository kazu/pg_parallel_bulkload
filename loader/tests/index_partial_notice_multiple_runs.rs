mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;
use pg_mock::parallel::in_own_backend;

#[test]
fn saturation_keeps_merge_ranges_after_multiple_preceding_runs() {
    compare_merge_jobs(None, "RUN_RECORDS=32768", 4);
}

#[test]
fn equal_pivot_keys_across_run_records_are_all_indexed_once() {
    compare_merge_jobs(
        Some(|row| {
            // The later worker's first frame contains rows 131201..139400.
            // The repeated key covers its median. An earlier worker's second
            // run also holds 10,001 of these entries, spanning 64 KiB records.
            if (132_800..=137_800).contains(&row) || (220_000..=230_000).contains(&row) {
                135_300
            } else {
                row
            }
        }),
        "RUN_RECORDS=32768",
        4,
    );
}

#[test]
fn over_budget_key_range_reads_many_unranged_runs() {
    compare_merge_jobs(
        Some(|row| {
            // Force the pivot into a key shared by many one-frame runs.
            // This one key alone takes more than the 1 MiB merge budget.
            if (132_800..=137_800).contains(&row) || (148_000..=259_000).contains(&row) {
                135_300
            } else {
                row
            }
        }),
        "RUN_RECORDS=8200",
        10,
    );
}

fn compare_merge_jobs(key: Option<fn(i32) -> i32>, run_records: &'static str, min_runs: usize) {
    let quiet_jobs = merge_jobs(false, key, run_records, min_runs);
    assert!(
        quiet_jobs > 1,
        "the quiet load must retain multiple merge jobs"
    );
    assert_eq!(
        merge_jobs(true, key, run_records, min_runs),
        quiet_jobs,
        "the blocked worker's sample must still contribute to the ranges"
    );
}

fn merge_jobs(
    with_notices: bool,
    key: Option<fn(i32) -> i32>,
    run_records: &'static str,
    min_runs: usize,
) -> i32 {
    in_own_backend(move || {
        std::panic::catch_unwind(|| load_partial_index(with_notices, key, run_records, min_runs))
            .unwrap_or(0)
    })
}

fn load_partial_index(
    with_notices: bool,
    key: Option<fn(i32) -> i32>,
    run_records: &str,
    min_runs: usize,
) -> i32 {
    let _dir = DataDir::new();
    pg_mock::mq::remote_output();
    pg_mock::index::partial_predicate(2);
    if let Some(key) = key {
        pg_mock::index::expression_key_without_dedup(key);
    }
    if with_notices {
        // Worker 1 blocks on its second notice before publishing its sample.
        // Worker 0 starts with an excluded frame and emits at its last row.
        pg_mock::index::notice_on_expression_rows_with_backpressure(147_600, 139_400);
    }
    pg_mock::index::record_expression_evaluations_up_to(1_008_200);
    pg_mock::rel::set_table(pg_mock::rel::Table {
        indexed: true,
        ..table(0)
    });
    let input = format!(
        "INPUT={}/tests/data/premerge.csv.seek.zst",
        env!("CARGO_MANIFEST_DIR")
    );
    // Worker 0 has sixteen frames of 8,200 rows. Its late notice comes
    // after several runs have already flushed.
    let result = pg_mock::call::ppbl_load(&[
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "PARALLEL_WORKERS=2",
        "MERGE_RANGE_BYTES=1048576",
        run_records,
    ]);
    pg_mock::parallel::remove_segments();
    result.expect("the partial index load");

    let notices = pg_mock::mq::client_notices();
    if with_notices {
        let messages = [
            b"Mf: row 147600\0".as_slice(),
            b"Mf: row 139400\0".as_slice(),
            b"Mf: row 139400, second notice\0".as_slice(),
        ];
        let context = b"WPL/pgSQL function f(integer) line 1 at RAISE\0";
        assert_eq!(notices.len(), messages.len());
        for (wire, message) in notices.iter().zip(messages) {
            assert!(wire.windows(message.len()).any(|field| field == message));
            assert!(wire.windows(context.len()).any(|field| field == context));
        }
    } else {
        assert!(notices.is_empty());
    }

    let mut expected: Vec<_> = (1..=262_400)
        .map(|row| key.map_or(row, |key| key(row)))
        .collect();
    expected.sort_unstable();
    let entries = pg_mock::index::leaf_entries();
    assert!(
        entries.iter().map(|&(key, _)| key).eq(expected),
        "the partial index must contain every included key in order"
    );
    if key.is_some() {
        assert!(entries.windows(2).all(|pair| pair[0] < pair[1]));
        let tids: std::collections::HashSet<_> = entries.iter().map(|&(_, tid)| tid).collect();
        assert_eq!(tids.len(), entries.len(), "each heap TID must occur once");
    }
    for key in 1..=262_400 {
        assert_eq!(pg_mock::index::expression_count(key), 1, "key {key}");
    }
    for key in 1_000_001..=1_008_200 {
        assert_eq!(
            pg_mock::index::expression_count(key),
            0,
            "excluded key {key}"
        );
    }

    let stages = pg_mock::elog::stage_line();
    let (runs, jobs) = stages
        .split_once(", jobs ")
        .expect("merge jobs in the stage report");
    if with_notices {
        let (_, runs) = runs.rsplit_once("..").expect("merge run count");
        assert!(runs.parse::<usize>().unwrap() >= min_runs, "{stages}");
    }
    let jobs = jobs.split_whitespace().next().unwrap().parse().unwrap();
    eprintln!("multiple runs with notices = {with_notices}: {jobs} merge jobs");
    eprintln!("{stages}");
    assert!((1..=255).contains(&jobs));
    jobs
}
