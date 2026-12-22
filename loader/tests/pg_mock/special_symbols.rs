//! Function input symbols needed by RTLD_NOW before the mock stops at lookup.
//!
//! `FunctionSource::open` reaches `func_match_argtypes` before any of these
//! functions. That lookup is not modeled by include_merge's mock, so reaching
//! one of these symbols must fail loudly instead of returning a fabricated
//! pg_proc row or type. Model the lookup first if a test advances this far.

use std::ffi::c_int;

use pgrx::pg_sys;

#[no_mangle]
pub extern "C-unwind" fn SearchSysCache1(
    _cache_id: c_int,
    _key: pg_sys::Datum,
) -> pg_sys::HeapTuple {
    super::missing("SearchSysCache1")
}

#[no_mangle]
pub extern "C-unwind" fn get_func_rettype(_funcid: pg_sys::Oid) -> pg_sys::Oid {
    super::missing("get_func_rettype")
}

#[no_mangle]
pub extern "C-unwind" fn get_func_signature(
    _funcid: pg_sys::Oid,
    _argtypes: *mut *mut pg_sys::Oid,
    _nargs: *mut c_int,
) -> pg_sys::Oid {
    super::missing("get_func_signature")
}

#[no_mangle]
pub extern "C-unwind" fn get_func_variadictype(_funcid: pg_sys::Oid) -> pg_sys::Oid {
    super::missing("get_func_variadictype")
}
