mod pg_mock;

use pg_mock::numbers::table;

#[test]
fn emitted_pg_error_is_not_logged_twice_by_its_worker() {
    let _dir = pg_mock::file::DataDir::new();
    pg_mock::mq::record_error_outcomes();
    pg_mock::index::fail_expression(true);
    pg_mock::rel::set_table(pg_mock::rel::Table {
        indexed: true,
        ..table(0)
    });
    let result = pg_mock::numbers::load(&["PARALLEL_WORKERS=2"]);
    pg_mock::parallel::remove_segments();
    pg_mock::index::fail_expression(false);

    let error = result.expect_err("the expression raises PostgreSQL ERROR");
    assert!(error.message.starts_with("f: row "), "{error:?}");
    let outcomes = pg_mock::mq::error_outcomes(2);
    assert!(outcomes.iter().any(|&(emitted, _, _)| emitted > 0));
    for (worker, &(emitted, raised, exited)) in outcomes.iter().enumerate() {
        if emitted > 0 {
            assert_eq!(emitted, 1, "worker {worker}: {outcomes:?}");
            assert_eq!(raised, 0, "worker {worker}: {outcomes:?}");
            assert_eq!(exited, 1, "worker {worker}: {outcomes:?}");
        }
    }
}
