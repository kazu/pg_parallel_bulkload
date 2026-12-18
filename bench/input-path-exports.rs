#[cfg(feature = "probe")]
mod input_path;
#[cfg(feature = "probe")]
mod input_path_adapter;

#[cfg(feature = "probe")]
#[pg_guard]
#[no_mangle]
pub unsafe extern "C-unwind" fn bench_input_path(fcinfo: pg_sys::FunctionCallInfo) -> pg_sys::Datum {
    input_path::run(pg::srf::Call::from_raw(fcinfo))
}
#[cfg(feature = "probe")]
pg_function_info_v1!(pg_finfo_bench_input_path);

/// # Safety
/// The worker pool supplies its live worker context, as for LoadCsvWorkerMain.
#[cfg(feature = "probe")]
#[no_mangle]
pub unsafe extern "C-unwind" fn InputPathWorker(ctx: *mut pg::bgworker::WorkerContext) {
    // SAFETY: the pool's valid context for the duration of this call.
    input_path::worker(unsafe { &mut *ctx });
}
