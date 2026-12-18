//! Runs the range planner without opening the merge's data buffers.
//! Included only by the loader's test probes.

use std::path::PathBuf;

use pgrx::pg_sys::Oid;

use super::{KeyCompare, RunFiles};
use crate::pg::index::OpenIndexes;
use crate::pg::relation::{Rel, ACCESS_SHARE_LOCK, NO_LOCK};
use crate::pg::srf::{Call, Datum};

pub(crate) fn retained_bytes(call: Call) -> Datum {
    let table: Oid = call.arg(0).expect("the test table");
    let expected = call.arg::<i32>(1).expect("the run count") as usize;
    let unranged: bool = call.arg(2).expect("whether the runs are unranged");
    // SAFETY: the integration test exports a function with the C ABI below.
    let live_bytes: extern "C" fn() -> usize = unsafe {
        let symbol = libc::dlsym(libc::RTLD_DEFAULT, c"ppbl_test_live_malloc_bytes".as_ptr());
        assert!(!symbol.is_null(), "the test allocator hook");
        std::mem::transmute(symbol)
    };
    let rel = Rel::open_table(table, ACCESS_SHARE_LOCK);
    let indexes = OpenIndexes::open(&rel);
    let cmp = KeyCompare::new(indexes.index(0).expect("the test index"));
    let files = RunFiles {
        dir: PathBuf::from("run-metadata-test"),
        unranged_workers: if unranged { vec![0] } else { Vec::new() },
        ..RunFiles::default()
    };
    let mut merge = files.merge_within(0, 0..1, &cmp, None, 1024 * 1024);
    if unranged {
        merge.set_bounds(None, None);
    }
    // Open the file and its existing seek table before measuring the planner.
    drop(files.opened(0));
    let before = live_bytes();
    let inputs = merge.list_inputs(0);
    let held = live_bytes().wrapping_sub(before);
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0].parts.len(), expected);
    assert_eq!(super::input_bytes(&inputs[0]), expected * 16);
    indexes.close();
    rel.close(NO_LOCK);
    Datum::from(held)
}
