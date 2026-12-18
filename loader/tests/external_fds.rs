//! A load whose run files fd.c has no room for (AcquireExternalFD refusing
//! every one): the descriptors the loader gives back to fd.c are the ones
//! it counted, so fd.c's count of the leader's is 0 again after the load.
//! premerge.csv.seek.zst's one range of 8 MiB passes MERGE_RANGE_BYTES.

mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::rel::Table;

#[test]
fn a_file_fd_c_refuses_is_not_given_back_to_it() {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(Table {
        indexed: true,
        unique: true,
        ..pg_mock::numbers::table(0)
    });
    let dir = env!("CARGO_MANIFEST_DIR");
    let input = format!("INPUT={dir}/tests/data/premerge.csv.seek.zst");
    pg_mock::file::set_external_fd_limit(0);
    let loaded = pg_mock::call::ppbl_load(&[
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "RUN_RECORDS=1",
        "PARALLEL_WORKERS=1",
        "MERGE_RANGE_BYTES=4194304",
    ]);
    pg_mock::file::set_external_fd_limit(usize::MAX);
    if let Err(error) = loaded {
        panic!("the load failed: {}", error.message);
    }
    assert_eq!(pg_mock::file::external_fds(), 0, "the leader's files");
}
