//! Count retained allocator bytes while the merge's run list is alive,
//! before any buffers for reading the run entries are opened.
#![cfg(feature = "probe")]

mod pg_mock;

use std::cell::Cell;
use std::ffi::c_void;
use std::fs;
use std::path::Path;

use pgrx::pg_sys::Datum;

thread_local! {
    static LIVE_BYTES: Cell<usize> = const { Cell::new(0) };
}

extern "C" {
    fn __libc_malloc(size: usize) -> *mut c_void;
    fn __libc_calloc(count: usize, size: usize) -> *mut c_void;
    fn __libc_realloc(ptr: *mut c_void, size: usize) -> *mut c_void;
    fn __libc_free(ptr: *mut c_void);
}

// Interpose the module's allocations as well as this executable's, the same
// way merge_budget.rs observes malloc. Usable bytes include allocator rounding,
// and freed blocks are subtracted even when the allocator caches their pages.
fn usable(ptr: *mut c_void) -> usize {
    if ptr.is_null() {
        0
    } else {
        // SAFETY: each caller supplies a live block of the system allocator.
        unsafe { libc::malloc_usable_size(ptr) }
    }
}

fn account(before: usize, after: usize) {
    let _ = LIVE_BYTES.try_with(|bytes| {
        bytes.set(bytes.get().wrapping_sub(before).wrapping_add(after));
    });
}

#[no_mangle]
extern "C" fn ppbl_test_live_malloc_bytes() -> usize {
    LIVE_BYTES.with(Cell::get)
}

#[no_mangle]
unsafe extern "C" fn malloc(size: usize) -> *mut c_void {
    // SAFETY: forward malloc's arguments to the system allocator.
    let ptr = unsafe { __libc_malloc(size) };
    account(0, usable(ptr));
    ptr
}

#[no_mangle]
unsafe extern "C" fn calloc(count: usize, size: usize) -> *mut c_void {
    // SAFETY: forward calloc's arguments to the system allocator.
    let ptr = unsafe { __libc_calloc(count, size) };
    account(0, usable(ptr));
    ptr
}

#[no_mangle]
unsafe extern "C" fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    let before = usable(ptr);
    // SAFETY: forward realloc's arguments to the system allocator.
    let new = unsafe { __libc_realloc(ptr, size) };
    if !new.is_null() || size == 0 {
        account(before, usable(new));
    }
    new
}

#[no_mangle]
unsafe extern "C" fn free(ptr: *mut c_void) {
    account(usable(ptr), 0);
    // SAFETY: forward free's argument to the system allocator.
    unsafe { __libc_free(ptr) };
}

#[test]
fn unranged_planning_retains_no_per_run_allocation() {
    let _dir = pg_mock::file::DataDir::new();
    let table = pg_mock::rel::Table {
        indexed: true,
        ..pg_mock::numbers::table(0)
    };
    let oid = table.oid;
    pg_mock::rel::set_table(table);
    let mut samples = [(0, 0); 2];
    for (slot, count) in samples.iter_mut().zip([8, 256]) {
        write_runs(count);
        let held = |unranged| {
            pg_mock::call::probe(
                c"probe_run_metadata",
                &[
                    Datum::from(oid),
                    Datum::from(count as i32),
                    Datum::from(unranged),
                ],
            )
            .expect("planning the test range")
            .value() as isize
        };
        *slot = (held(false), held(true));
    }
    let [(ordinary_few, unranged_few), (ordinary_many, unranged_many)] = samples;
    eprintln!("retained bytes for 8 and 256 runs (ordinary, unranged): {samples:?}");
    assert!(
        ordinary_many > ordinary_few,
        "the ordinary run list must grow"
    );
    assert_eq!(
        unranged_many - ordinary_many,
        unranged_few - ordinary_few,
        "unranged planning kept extra allocation as the run count grew",
    );
}

fn write_runs(count: usize) {
    let mut image = [0u8; 16];
    image[6..8].copy_from_slice(&16u16.to_ne_bytes());
    use ppbl_ring::runfile::{range_dir_name, RunCompressor, RunName};

    let dir = Path::new("run-metadata-test").join(range_dir_name(0, 0));
    fs::create_dir_all(&dir).unwrap();
    let mut compressor = RunCompressor::default();
    for k in 0..count {
        let mut block = Vec::new();
        let (bytes, largest) = compressor
            .compress_run(&mut block, std::iter::once((image.as_slice(), &[][..])))
            .unwrap();
        let name = RunName {
            worker: 0,
            k: k as u32,
            chain: 0,
            bytes,
            largest,
        };
        fs::write(dir.join(name.to_name()), block).unwrap();
    }
}
