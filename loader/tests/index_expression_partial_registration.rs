mod pg_mock;

use pg_mock::numbers::table;

#[test]
fn first_expression_error_survives_one_unregistered_worker() {
    let _dir = pg_mock::file::DataDir::new();
    pg_mock::parallel::set_room(Some(31));
    pg_mock::index::fail_expression(true);
    pg_mock::rel::set_table(pg_mock::rel::Table {
        indexed: true,
        ..table(0)
    });
    let result = pg_mock::numbers::load(&["PARALLEL_WORKERS=32"]);
    pg_mock::parallel::set_room(None);
    pg_mock::parallel::remove_segments();
    pg_mock::index::fail_expression(false);

    assert_eq!(pg_mock::parallel::registered(), 31);
    let error = result.expect_err("the expression raises PostgreSQL ERROR");
    assert_eq!(error.message, "f: row 2");
    assert_eq!(
        error.context.as_deref(),
        Some("PL/pgSQL function f(integer) line 1 at RAISE")
    );
}
