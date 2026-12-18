mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;
use pg_mock::parallel::in_own_backend;

#[test]
fn ordered_notices_keep_merge_ranges_when_a_later_worker_blocks() {
    for with_notices in [false, true] {
        assert_eq!(
            in_own_backend(|| {
                i32::from(
                    std::panic::catch_unwind(|| check_partial_index_load(with_notices, Some(4)))
                        .is_err(),
                )
            }),
            0,
            "partial index load with notices = {with_notices}"
        );
    }
}

#[test]
fn diagnostic_wait_published_after_the_leader_wakes_is_rechecked() {
    assert_eq!(
        in_own_backend(|| {
            i32::from(
                std::panic::catch_unwind(|| {
                    pg_mock::mq::delay_backpressure_wait_event();
                    check_partial_index_load(true, None);
                })
                .is_err(),
            )
        }),
        0,
    );
}

fn check_partial_index_load(with_notices: bool, expected_jobs: Option<usize>) {
    let _dir = DataDir::new();
    pg_mock::mq::remote_output();
    pg_mock::index::partial_predicate(2);
    if with_notices {
        // The preceding worker ends at frame 15. The later one starts in frame 16.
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
    let result = pg_mock::call::ppbl_load(&[
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "PARALLEL_WORKERS=2",
        "MERGE_RANGE_BYTES=1048576",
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
    assert_eq!(pg_mock::index::expression_count(147_600), 1);
    assert_eq!(pg_mock::index::expression_count(139_400), 1);
    assert_eq!(pg_mock::index::leaf_entries().len(), 262_400);

    let stages = pg_mock::elog::stage_line();
    let jobs: usize = stages
        .split_once(", jobs ")
        .expect("merge jobs in the stage report")
        .1
        .split(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    eprintln!("partial index load with notices = {with_notices}: {jobs} merge jobs");
    if let Some(expected) = expected_jobs {
        assert_eq!(jobs, expected, "{stages}");
    }
}
