mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;

#[test]
fn index_expression_is_evaluated_once_per_input_row() {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(pg_mock::rel::Table {
        indexed: true,
        ..table(0)
    });
    pg_mock::index::expression_index(true);
    pg_mock::index::record_expression_evaluations();
    let result = pg_mock::numbers::load(&["PARALLEL_WORKERS=2"]);
    pg_mock::parallel::remove_segments();
    result.expect("the expression accepts every row");
    let counts = pg_mock::index::expression_evaluations();
    assert_eq!(counts.len(), 1000);
    for (row, count) in counts.iter().enumerate() {
        assert_eq!(*count, 1, "expression evaluation of input row {}", row + 1);
    }
}
