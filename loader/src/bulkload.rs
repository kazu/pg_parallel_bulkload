//! libpgbulkload: the declarations bindgen generates from its public headers
//! (build.rs).  This is the .so boundary to pg_bulkload; every
//! function here is `unsafe extern "C"` and is called only from the thin
//! wrappers of this crate's boundary modules.
//!
//! The allows cover the C names bindgen keeps as they are, nothing else.
#![allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code
)]

include!(concat!(env!("OUT_DIR"), "/bulkload.rs"));
