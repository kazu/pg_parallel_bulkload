//! `$libdir/ppbl`: parallel bulk loading as a PostgreSQL module.
//! The SQL entry point is `ppbl_load(text[])`.
//!
//! `unsafe` lives at the .so boundary only: the extern declarations
//! (`pg::raw`), the thin wrappers over PostgreSQL that uphold one invariant
//! each (`pg`, `bl`), the place a byte
//! range of shared memory becomes a typed view (`shm`), and the exported
//! entry points here.  The loader's logic has none.

use pgrx::pg_sys;
use pgrx::prelude::pg_guard;

// Unit tests link this crate directly, outside a PostgreSQL backend. Reuse
// the integration tests' PostgreSQL symbol mocks in that test executable.
#[cfg(test)]
#[path = "../tests/pg_mock/mod.rs"]
mod pg_mock;

#[cfg(feature = "probe")]
mod bench;
pub mod bl;
pub mod btbuild;
pub mod direct;
pub mod dups;
mod input;
pub mod keycmp;
pub mod link;
pub mod load;
pub mod loadstatus;
pub mod merge;
pub mod options;
pub mod pg;
#[cfg(feature = "probe")]
mod probe;
pub mod runs;
pub mod sample;
pub mod shm;
#[cfg(feature = "probe")]
mod sort_bench;
pub mod sortbuf;
pub mod spool;
pub mod toast_writer;
#[cfg(feature = "unit_probe")]
mod unit_probe;
pub mod worker_pool;

pgrx::pg_module_magic!(name, version);

/// `PG_FUNCTION_INFO_V1(name)`: the finfo record of a V1 function.
macro_rules! pg_function_info_v1 {
    ($finfo:ident) => {
        #[no_mangle]
        pub extern "C" fn $finfo() -> &'static pg_sys::Pg_finfo_record {
            const V1: pg_sys::Pg_finfo_record = pg_sys::Pg_finfo_record { api_version: 1 };
            &V1
        }
    };
}

/// `ppbl_load(text[])`, the V1 function `CREATE FUNCTION ... AS '$libdir/ppbl', 'ppbl_load'` binds.
#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn ppbl_load(fcinfo: pg_sys::FunctionCallInfo) -> pg_sys::Datum {
    // one try around the whole call: a PostgreSQL ERROR unwinds the Rust frames
    match pg::pgtry::try_pg(|| options::ppbl_load(pg::srf::Call::from_raw(fcinfo))) {
        Ok(datum) => datum,
        Err(caught) => caught.rethrow(),
    }
}
pg_function_info_v1!(pg_finfo_ppbl_load);

/// Background worker entry point, registered by `worker_pool::Pool::launch`.
#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn LoadWorkerMain(main_arg: pg_sys::Datum) {
    worker_pool::worker_main(main_arg.value() as u32)
}

/// Pool entry point of the load, found by name through `load_external_function`.
/// No guard: an error unwinds as a Rust panic into the pool's try block,
/// which records it for the leader before the worker exits.
///
/// # Safety
/// `ctx` is the context the pool built for this call, valid for its duration.
#[no_mangle]
pub unsafe extern "C-unwind" fn LoadCsvWorkerMain(ctx: *mut pg::bgworker::WorkerContext) {
    // SAFETY: the pool passes the context it built for this call.
    load::worker_main(unsafe { &mut *ctx })
}

#[cfg(feature = "probe")]
mod probe_exports {
    use super::*;
    use crate::pg::bgworker::WorkerContext;

    #[cfg(feature = "unit_probe")]
    include!("unit_probe/exports.rs");

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_run_metadata(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        runs::retention_probe::retained_bytes(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_run_metadata);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_load_workers(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::load_workers(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_load_workers);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_nextval_in_parallel_mode(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::nextval_in_parallel_mode(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_nextval_in_parallel_mode);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_direct_load(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::direct_load(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_direct_load);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_index_order(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::index_order(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_index_order);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_memkey_check(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::memkey_check(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_memkey_check);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_memkey_sorted(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::memkey_sorted(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_memkey_sorted);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_memkey_check_order(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::memkey_check_order(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_memkey_check_order);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_sample_boundaries(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::sample_boundaries(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_sample_boundaries);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_fraction_below(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::fraction_below(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_fraction_below);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_runs_roundtrip(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::runs_roundtrip(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_runs_roundtrip);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_stage2(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::stage2(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_stage2);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_index_runs(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        crate::bench::index_runs(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_index_runs);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_sort_compare(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        crate::sort_bench::run(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_sort_compare);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_extent_boundary(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::extent_boundary(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_extent_boundary);

    #[pg_guard]
    #[no_mangle]
    pub unsafe extern "C-unwind" fn probe_leave_chunk_ids(
        fcinfo: pg_sys::FunctionCallInfo,
    ) -> pg_sys::Datum {
        probe::leave_chunk_ids(crate::pg::srf::Call::from_raw(fcinfo))
    }
    pg_function_info_v1!(pg_finfo_probe_leave_chunk_ids);

    /// Pool entry point, found by name through `load_external_function`.
    /// No guard: an error unwinds as a Rust panic into the pool's try block,
    /// which records it for the leader before the worker exits.
    #[no_mangle]
    pub unsafe extern "C-unwind" fn ProbeLoadWorker(ctx: *mut WorkerContext) {
        // SAFETY: the pool passes the context it built for this call.
        probe::worker(unsafe { &mut *ctx })
    }
}
