//! stringinfo.c, numutils.c and path.c, as far as pg_bulkload's options, log
//! and dump of parameters use them.  appendStringInfo is variadic in C; see
//! elog.rs for the fixed arguments standing for the variadic ones.

use std::ffi::{c_char, c_int, CStr};

use pgrx::pg_sys;
use pgrx::PgSqlErrorCode;

fn reserve(s: &mut pg_sys::StringInfoData, more: usize) {
    let need = s.len as usize + more + 1;
    if need > s.maxlen as usize {
        let maxlen = need.next_power_of_two().max(1024);
        // SAFETY: the string's own block.
        s.data = unsafe { libc::realloc(s.data.cast(), maxlen) }.cast();
        s.maxlen = maxlen as c_int;
    }
}

fn append(s: &mut pg_sys::StringInfoData, bytes: &[u8]) {
    reserve(s, bytes.len());
    // SAFETY: room for the bytes and the NUL.
    unsafe {
        let end = s.data.cast::<u8>().add(s.len as usize);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), end, bytes.len());
        *end.add(bytes.len()) = 0;
    }
    s.len += bytes.len() as c_int;
}

#[no_mangle]
pub unsafe extern "C-unwind" fn initStringInfo(s: *mut pg_sys::StringInfoData) {
    // SAFETY: a StringInfoData to set up.
    unsafe {
        *s = std::mem::zeroed();
        reserve(&mut *s, 0);
        *(*s).data = 0;
    }
}

#[no_mangle]
pub extern "C-unwind" fn makeStringInfo() -> pg_sys::StringInfo {
    // SAFETY: room for a StringInfoData.
    unsafe {
        let s = libc::calloc(1, size_of::<pg_sys::StringInfoData>()).cast();
        initStringInfo(s);
        s
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn enlargeStringInfo(s: pg_sys::StringInfo, needed: c_int) {
    // SAFETY: an initialised StringInfo.
    reserve(unsafe { &mut *s }, needed as usize)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn appendBinaryStringInfo(
    s: pg_sys::StringInfo,
    data: *const c_char,
    datalen: c_int,
) {
    // SAFETY: `datalen` bytes at `data`.
    unsafe {
        append(
            &mut *s,
            std::slice::from_raw_parts(data.cast(), datalen as usize),
        )
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn appendStringInfoString(s: pg_sys::StringInfo, text: *const c_char) {
    // SAFETY: a NUL-terminated string.
    unsafe { append(&mut *s, CStr::from_ptr(text).to_bytes()) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn appendStringInfoChar(s: pg_sys::StringInfo, ch: c_char) {
    // SAFETY: an initialised StringInfo.
    unsafe { append(&mut *s, &[ch as u8]) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn appendStringInfo(
    s: pg_sys::StringInfo,
    fmt: *const c_char,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
    e: u64,
    f: u64,
    g: u64,
) {
    let mut buf = vec![0u8; 8192];
    // SAFETY: the caller's format and arguments.
    unsafe {
        libc::snprintf(buf.as_mut_ptr().cast(), buf.len(), fmt, a, b, c, d, e, f, g);
        append(&mut *s, CStr::from_ptr(buf.as_ptr().cast()).to_bytes());
    }
}

fn parse<T: std::str::FromStr>(s: *const c_char, type_name: &str) -> T {
    // SAFETY: a NUL-terminated string.
    let text = unsafe { CStr::from_ptr(s) }.to_string_lossy();
    text.trim().parse().unwrap_or_else(|_| {
        super::elog::throw(
            PgSqlErrorCode::ERRCODE_INVALID_TEXT_REPRESENTATION,
            format!("invalid input syntax for type {type_name}: \"{text}\""),
        )
    })
}

#[no_mangle]
pub extern "C-unwind" fn pg_strtoint64(s: *const c_char) -> i64 {
    parse(s, "bigint")
}

#[no_mangle]
pub extern "C-unwind" fn pg_strtoint32(s: *const c_char) -> i32 {
    parse(s, "integer")
}

/// timestamp.c's timestamptz_out, in UTC.
#[no_mangle]
pub unsafe extern "C-unwind" fn timestamptz_out(fcinfo: pg_sys::FunctionCallInfo) -> pg_sys::Datum {
    // SAFETY: a TimestampTz argument.
    let ts = unsafe { (*fcinfo).args.as_slice(1)[0].value.value() } as i64;
    // microseconds from 2000-01-01, the Unix epoch's 946684800 s later
    let secs = ts.div_euclid(1_000_000) + 946_684_800;
    let micros = ts.rem_euclid(1_000_000);
    // SAFETY: out-pointer.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&(secs as libc::time_t), &mut tm);
        tm
    };
    let text = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{micros:06}+00",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    );
    pg_sys::Datum::from(super::memory::cstr(&text))
}

/// The paths here are already canonical.
#[no_mangle]
pub extern "C-unwind" fn canonicalize_path(_path: *mut c_char) {}
