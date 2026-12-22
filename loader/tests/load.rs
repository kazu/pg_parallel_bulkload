//! `ppbl_load` called through pg_mock's PostgreSQL entry point: a load into
//! an existing table writes every row through the DIRECT writer
//! (pg_mock/numbers.rs).

mod pg_mock;

use pg_mock::numbers::{load_and_check, table};

#[test]
fn an_existing_table_is_loaded_as_pg_bulkload_loads_it() {
    load_and_check(table(0), &[]);
}
