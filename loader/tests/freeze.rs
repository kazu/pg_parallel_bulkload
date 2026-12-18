//! A load into a table new in its subtransaction, TRUNCATE=YES or created in
//! the same transaction, writes its pages as pg_bulkload's DIRECT writer
//! does: nothing frozen, no PD_ALL_VISIBLE, no visibility map or free space
//! map (pg_mock/numbers.rs).

mod pg_mock;

use pg_mock::numbers::{load_and_check, table};

#[test]
fn a_new_table_is_loaded_as_pg_bulkload_loads_it() {
    // TRUNCATE=YES gives the table a new relfilenumber in this subtransaction
    load_and_check(table(0), &["TRUNCATE=YES"]);
    // CREATE TABLE in the same transaction
    load_and_check(table(pg_mock::xact::SUBXID), &[]);
}
