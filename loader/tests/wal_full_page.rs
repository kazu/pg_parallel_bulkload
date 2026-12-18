//! WAL_FULL_PAGE is gone: `ppbl_load` refuses it as it refuses a keyword it
//! never knew, with the same message and SQLSTATE (pg_bulkload's ParseOptions).

mod pg_mock;

#[test]
fn wal_full_page_is_an_invalid_keyword() {
    let error = pg_mock::call::ppbl_load(&["WAL_FULL_PAGE=YES"]).expect_err("an ERROR");
    let unknown = pg_mock::call::ppbl_load(&["NO_SUCH_OPTION=YES"]).expect_err("an ERROR");
    assert_eq!(unknown.message, "invalid keyword \"NO_SUCH_OPTION\"");
    assert_eq!(error.message, "invalid keyword \"WAL_FULL_PAGE\"");
    assert_eq!(error.code, unknown.code);
}
