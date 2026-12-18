//! `ppbl_load` called as PostgreSQL calls it, the loader linked as a library
//! and libpgbulkload.so loaded as it is (pg_mock): a load into an existing
//! table writes every row as pg_bulkload's DIRECT writer does
//! (pg_mock/numbers.rs).

mod pg_mock;

use pg_mock::numbers::{load_and_check, table};

#[test]
fn an_existing_table_is_loaded_as_pg_bulkload_loads_it() {
    load_and_check(table(0), &[]);
}
