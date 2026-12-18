mod pg_mock;

use pg_mock::numbers::table;

#[test]
fn first_index_expression_error_is_reported() {
    let _dir = pg_mock::file::DataDir::new();
    pg_mock::index::fail_expression(true);
    pg_mock::rel::set_table(pg_mock::rel::Table {
        indexed: true,
        ..table(0)
    });
    let result = pg_mock::numbers::load(&["PARALLEL_WORKERS=2"]);
    pg_mock::index::fail_expression(false);
    pg_mock::parallel::remove_segments();

    let error = result.expect_err("the expression rejects rows 2 and 501");
    assert_eq!(error.message, "f: row 2");
    assert_eq!(
        error.context.as_deref(),
        Some("PL/pgSQL function f(integer) line 1 at RAISE")
    );
}
