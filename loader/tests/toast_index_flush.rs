//! The sweep of the OID ring reads the TOAST index through shared buffers
//! (toast_writer.rs `ToastIndexIds`) and flushes none of them, as pg_bulkload
//! flushes none for it: a load flushes the TOAST index once, at the build's
//! switch of it to a new file (load.rs `prepare_builds`), whether it puts no
//! TOAST value, values into an empty index, or values into one with some.
//! A load without a TOAST value does not look at the index before its build
//! either: the build alone asks its size.

mod pg_mock;

use pg_mock::index::take_flushed;
use pg_mock::rel::{take_sized, Table};
use pg_mock::toast::TOAST_INDEX;

/// The calls on the TOAST index among `calls`.
fn on_toast_index(calls: Vec<pgrx::pg_sys::Oid>) -> usize {
    calls.iter().filter(|r| r.to_u32() == TOAST_INDEX).count()
}

#[test]
fn a_load_flushes_the_toast_index_only_at_its_switch() {
    // one process, then a pool of two workers (pg_mock/parallel.rs)
    for workers in ["PARALLEL_WORKERS=1", "PARALLEL_WORKERS=2"] {
        // the numbers as text (`Table::toasted`): none goes to the TOAST table
        let short = Table {
            toasted: true,
            ..pg_mock::numbers::table(0)
        };
        take_sized();
        let dir = pg_mock::numbers::load_and_check(short, &[workers]);
        assert_eq!(on_toast_index(take_flushed()), 1, "no TOAST value");
        assert_eq!(on_toast_index(take_sized()), 1, "its size, the build's");
        drop(dir);
        let dir = pg_mock::file::DataDir::new();
        pg_mock::rel::set_table(pg_mock::texts::table(0));
        // TOAST values into the empty index, then into the first load's
        for load in ["the first", "the second"] {
            if let Err(error) = pg_mock::texts::load(&[workers]) {
                panic!("{load} load failed: {}", error.message);
            }
            assert_eq!(on_toast_index(take_flushed()), 1, "{load} load's");
        }
        drop(dir);
    }
    pg_mock::parallel::remove_segments();
}
