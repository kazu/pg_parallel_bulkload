//! Catalog lookups and built-in functions the option parsing and the FILTER
//! placement call.

use std::ffi::{CStr, CString};

use pgrx::pg_sys;

use super::srf::Call;
use super::tuple::{Datum, TupDesc, Tuple};
use super::xact::Oid;

/// `DEFAULT_COLLATION_OID`.
pub const DEFAULT_COLLATION_OID: Oid = pg_sys::DEFAULT_COLLATION_OID;

/// `func_parallel(funcid) == PROPARALLEL_SAFE`.
pub fn func_is_parallel_safe(funcid: Oid) -> bool {
    // SAFETY: plain call.
    unsafe { pg_sys::func_parallel(funcid) as u8 == b's' }
}

/// `func_volatile(funcid) == PROVOLATILE_VOLATILE`.
pub fn func_is_volatile(funcid: Oid) -> bool {
    // SAFETY: plain call.
    unsafe { pg_sys::func_volatile(funcid) as u8 == b'v' }
}

/// `superuser()`.
pub fn superuser() -> bool {
    // SAFETY: plain call.
    unsafe { pg_sys::superuser() }
}

/// `get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE`: the row type to return.
pub fn call_result_rowtype(call: Call) -> Option<TupDesc> {
    let mut desc: pg_sys::TupleDesc = std::ptr::null_mut();
    // SAFETY: the call PostgreSQL made; `desc` is an out-pointer.
    let class =
        unsafe { pg_sys::get_call_result_type(call.raw(), std::ptr::null_mut(), &mut desc) };
    (class == pg_sys::TypeFuncClass::TYPEFUNC_COMPOSITE).then(|| TupDesc::from_raw(desc))
}

/// `HeapTupleGetDatum(tuple)`.
pub fn tuple_datum(tuple: Tuple) -> Datum {
    // SAFETY: a live tuple formed over the result row type.
    unsafe { pg_sys::HeapTupleHeaderGetDatum((*tuple.raw()).t_data) }
}

/// `untransformRelOptions(options)`: the `KEY=VALUE` entries of the text[]
/// as (keyword, value); `None` as the value of an entry without `=`.
pub fn untransform_rel_options(options: Datum) -> Vec<(String, Option<String>)> {
    // SAFETY: the Datum is the text[] argument; the list's cells are DefElems
    // whose arg is a String node or NULL.
    unsafe {
        let list = pg_sys::untransformRelOptions(options);
        if list.is_null() {
            return Vec::new();
        }
        let n = (*list).length as usize;
        let cells = (*list).elements;
        (0..n)
            .map(|i| {
                let def = &*((*cells.add(i)).ptr_value as *const pg_sys::DefElem);
                let keyword = CStr::from_ptr(def.defname).to_string_lossy().into_owned();
                let value = if def.arg.is_null() {
                    None
                } else {
                    let s = &*(def.arg as *const pg_sys::String);
                    Some(CStr::from_ptr(s.sval).to_string_lossy().into_owned())
                };
                (keyword, value)
            })
            .collect()
    }
}

/// `DatumGetBool(DirectFunctionCall1(boolin, CStringGetDatum(value)))`.
pub fn boolin(value: &str) -> bool {
    let c = CString::new(value).expect("no NUL in an option value");
    // SAFETY: a NUL-terminated string for boolin.
    unsafe {
        pg_sys::DirectFunctionCall1Coll(
            Some(super::raw::boolin),
            Oid::INVALID,
            Datum::from(c.as_ptr() as *const std::ffi::c_void),
        )
        .value()
            != 0
    }
}

/// `pg_strtoint64(value)`.
pub fn strtoint64(value: &str) -> i64 {
    let c = CString::new(value).expect("no NUL in an option value");
    // SAFETY: a NUL-terminated string.
    unsafe { pg_sys::pg_strtoint64(c.as_ptr()) }
}

/// `get_database_name(MyDatabaseId)`.
pub fn current_database_name() -> String {
    // SAFETY: plain call; the result is palloc'd.
    unsafe {
        let p = pg_sys::get_database_name(pg_sys::MyDatabaseId);
        cstring_owned(p)
    }
}

/// `get_namespace_name(get_rel_namespace(relid))`.
pub fn rel_namespace_name(relid: Oid) -> String {
    // SAFETY: plain calls.
    unsafe { cstring_owned(pg_sys::get_namespace_name(pg_sys::get_rel_namespace(relid))) }
}

/// `get_rel_name(relid)`.
pub fn rel_name(relid: Oid) -> String {
    // SAFETY: plain call.
    unsafe { cstring_owned(pg_sys::get_rel_name(relid)) }
}

unsafe fn cstring_owned(p: *mut std::ffi::c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

/// `canonicalize_path(path)`.
pub fn canonicalize_path(path: &str) -> String {
    let mut buf = CString::new(path)
        .expect("no NUL in a path")
        .into_bytes_with_nul();
    // SAFETY: canonicalize_path only shortens the string, in place.
    unsafe { pg_sys::canonicalize_path(buf.as_mut_ptr().cast()) };
    CStr::from_bytes_until_nul(&buf)
        .expect("NUL-terminated")
        .to_string_lossy()
        .into_owned()
}

/// `timestamptz_out` of a `TimestampTz`.
pub fn timestamptz_out(ts: pg_sys::TimestampTz) -> String {
    // SAFETY: plain call; the result is a palloc'd C string.
    unsafe {
        let p = pg_sys::DirectFunctionCall1Coll(
            Some(super::raw::timestamptz_out),
            Oid::INVALID,
            Datum::from(ts),
        );
        cstring_owned(p.cast_mut_ptr())
    }
}

/// `PGRUsage` as `pg_rusage_init` fills it: `getrusage(RUSAGE_SELF)` and `gettimeofday`.
pub struct RUsage {
    tv: libc::timeval,
    ru: libc::rusage,
}

impl RUsage {
    pub fn now() -> RUsage {
        // SAFETY: zeroed structs the kernel fills.
        unsafe {
            let mut tv: libc::timeval = std::mem::zeroed();
            let mut ru: libc::rusage = std::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut ru);
            libc::gettimeofday(&mut tv, std::ptr::null_mut());
            RUsage { tv, ru }
        }
    }

    /// Wall-clock seconds since the epoch, with microseconds.
    pub fn wall(&self) -> (i64, i64) {
        (self.tv.tv_sec, self.tv.tv_usec)
    }

    /// `ru_stime` as (seconds, microseconds).
    pub fn system(&self) -> (i64, i64) {
        (self.ru.ru_stime.tv_sec, self.ru.ru_stime.tv_usec)
    }

    /// `ru_utime` as (seconds, microseconds).
    pub fn user(&self) -> (i64, i64) {
        (self.ru.ru_utime.tv_sec, self.ru.ru_utime.tv_usec)
    }
}
