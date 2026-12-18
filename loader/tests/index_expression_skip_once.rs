mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;

#[test]
fn skip_inside_first_frame_evaluates_each_loaded_row_once() {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(pg_mock::rel::Table {
        indexed: true,
        ..table(0)
    });
    pg_mock::index::expression_index(true);
    pg_mock::index::record_expression_evaluations();
    let result = pg_mock::numbers::load(&["PARALLEL_WORKERS=2", "SKIP=10"]);
    pg_mock::parallel::remove_segments();
    result.expect("the indexed load with SKIP");
    let counts = pg_mock::index::expression_evaluations();
    assert_eq!(counts.len(), 1000);
    for (index, count) in counts.iter().enumerate() {
        let expected = u32::from(index >= 10);
        assert_eq!(
            *count,
            expected,
            "expression evaluation of row {}",
            index + 1
        );
    }
}
