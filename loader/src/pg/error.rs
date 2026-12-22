//! `ereport` with the SQLSTATEs and `%m` texts PostgreSQL's C code produces.

use std::ffi::{CStr, CString};
use std::fmt::Display;

use pgrx::{pg_sys, PgLogLevel, PgSqlErrorCode};

/// `strerror(errno)`, what `%m` prints.
pub fn strerror(errno: i32) -> String {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is writable for its whole length; strerror_r NUL-terminates
    // within it (or returns an error, leaving a shorter string).
    let p = unsafe { libc::strerror_r(errno, buf.as_mut_ptr().cast(), buf.len()) };
    if p != 0 {
        return format!("Unknown error {errno}");
    }
    CStr::from_bytes_until_nul(&buf)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|_| format!("Unknown error {errno}"))
}

/// elog.c's `errcode_for_file_access()`: the SQLSTATE for an `errno`, as
/// PostgreSQL's int (58P03 is not in pgrx's enum).
fn file_access_sqlstate(errno: i32) -> i32 {
    match errno {
        libc::EPERM | libc::EACCES | libc::EROFS => {
            PgSqlErrorCode::ERRCODE_INSUFFICIENT_PRIVILEGE as i32
        }
        libc::ENOMEM => PgSqlErrorCode::ERRCODE_OUT_OF_MEMORY as i32,
        libc::ENFILE | libc::EMFILE => PgSqlErrorCode::ERRCODE_INSUFFICIENT_RESOURCES as i32,
        libc::ENOSPC => PgSqlErrorCode::ERRCODE_DISK_FULL as i32,
        libc::ENAMETOOLONG => make_sqlstate(b"58P03"), // ERRCODE_FILE_NAME_TOO_LONG
        libc::ENOENT => PgSqlErrorCode::ERRCODE_UNDEFINED_FILE as i32,
        libc::EEXIST => PgSqlErrorCode::ERRCODE_DUPLICATE_FILE as i32,
        libc::ENOTDIR | libc::EISDIR | libc::ENOTEMPTY => {
            PgSqlErrorCode::ERRCODE_WRONG_OBJECT_TYPE as i32
        }
        libc::EIO => PgSqlErrorCode::ERRCODE_IO_ERROR as i32,
        _ => PgSqlErrorCode::ERRCODE_INTERNAL_ERROR as i32,
    }
}

/// `MAKE_SQLSTATE` of elog.h.
const fn make_sqlstate(s: &[u8; 5]) -> i32 {
    const fn sixbit(c: u8) -> i32 {
        (c as i32 - b'0' as i32) & 0x3f
    }
    sixbit(s[0])
        + (sixbit(s[1]) << 6)
        + (sixbit(s[2]) << 12)
        + (sixbit(s[3]) << 18)
        + (sixbit(s[4]) << 24)
}

/// `ereport(level, (errcode_for_file_access(), errmsg("<message>: %m")))` for
/// `errno`, `hint` its errhint.
fn report_file(level: PgLogLevel, errno: i32, message: impl Display, hint: Option<&str>) {
    let text = CString::new(format!("{message}: {}", strerror(errno)))
        .expect("no NUL in an error message");
    let hint = hint.map(|hint| CString::new(hint).expect("no NUL in an error hint"));
    // SAFETY: ereport's own sequence (errstart, errcode, errmsg, errhint,
    // errfinish) with the code as PostgreSQL's int, inside pgrx's boundary:
    // the ERROR's longjmp arrives as pgrx's panic, as every other ereport
    // here does.
    unsafe {
        pg_sys::ffi::pg_guard_ffi_boundary(|| {
            if super::raw::errstart(level as i32, std::ptr::null()) {
                super::raw::errcode(file_access_sqlstate(errno));
                super::raw::errmsg(c"%s".as_ptr(), text.as_ptr());
                if let Some(hint) = &hint {
                    super::raw::errhint(c"%s".as_ptr(), hint.as_ptr());
                }
                super::raw::errfinish(c"ppbl".as_ptr(), 0, std::ptr::null());
            }
        })
    }
}

/// `ereport(ERROR, (errcode(code), errmsg(message)))`.
pub fn raise(code: PgSqlErrorCode, message: impl Display) -> ! {
    pgrx::ereport!(PgLogLevel::ERROR, code, message.to_string());
    unreachable!("ereport(ERROR) returned")
}

/// `ereport(ERROR, (errcode(MAKE_SQLSTATE(...)), errmsg(message)))`.
pub fn raise_sqlstate(state: &str, message: &str) -> ! {
    raise_sqlstate_detail(state, message, None)
}

/// Raise a child backend's error with its SQLSTATE and optional DETAIL.
pub fn raise_sqlstate_detail(state: &str, message: &str, detail: Option<&str>) -> ! {
    let bytes: &[u8; 5] = state
        .as_bytes()
        .try_into()
        .expect("SQLSTATE must contain exactly five bytes");
    assert!(
        bytes
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()),
        "SQLSTATE must contain only ASCII uppercase letters or digits"
    );
    let message = CString::new(message).expect("no NUL in an error message");
    let detail = detail.map(|text| CString::new(text).expect("no NUL in an error detail"));
    // SAFETY: PostgreSQL's ereport sequence, protected by pgrx's FFI boundary.
    unsafe {
        pg_sys::ffi::pg_guard_ffi_boundary(|| {
            if super::raw::errstart(PgLogLevel::ERROR as i32, std::ptr::null()) {
                super::raw::errcode(make_sqlstate(bytes));
                super::raw::errmsg(c"%s".as_ptr(), message.as_ptr());
                if let Some(detail) = &detail {
                    super::raw::errdetail(c"%s".as_ptr(), detail.as_ptr());
                }
                super::raw::errfinish(c"ppbl".as_ptr(), 0, std::ptr::null());
            }
        })
    }
    unreachable!("ereport(ERROR) returned")
}

/// Relay a child backend's non-error libpq notice with its SQLSTATE and DETAIL.
pub fn report_sqlstate(level: PgLogLevel, state: &str, message: &str, detail: Option<&str>) {
    // A libpq notice receiver must return to C; errors are raised after the
    // libpq call returns, through `raise_sqlstate` instead.
    if level as i32 >= PgLogLevel::ERROR as i32 {
        return;
    }
    let code = match <&[u8; 5]>::try_from(state.as_bytes()) {
        Ok(bytes)
            if bytes
                .iter()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) =>
        {
            make_sqlstate(bytes)
        }
        _ => PgSqlErrorCode::ERRCODE_INTERNAL_ERROR as i32,
    };
    let message = CString::new(message.replace('\0', " ")).expect("NUL bytes were replaced");
    let detail =
        detail.map(|text| CString::new(text.replace('\0', " ")).expect("NUL bytes were replaced"));
    // SAFETY: PostgreSQL's ereport sequence, protected by pgrx's FFI boundary.
    unsafe {
        pg_sys::ffi::pg_guard_ffi_boundary(|| {
            if super::raw::errstart(level as i32, std::ptr::null()) {
                super::raw::errcode(code);
                super::raw::errmsg(c"%s".as_ptr(), message.as_ptr());
                if let Some(detail) = &detail {
                    super::raw::errdetail(c"%s".as_ptr(), detail.as_ptr());
                }
                super::raw::errfinish(c"ppbl".as_ptr(), 0, std::ptr::null());
            }
        })
    }
}

/// `ereport(ERROR, (errcode(code), errmsg(message), errdetail(detail)))`.
pub fn raise_with_detail(code: PgSqlErrorCode, message: impl Display, detail: impl Display) -> ! {
    pgrx::ereport!(
        PgLogLevel::ERROR,
        code,
        message.to_string(),
        detail.to_string()
    );
    unreachable!("ereport(ERROR) returned")
}

/// `ereport(ERROR, (errcode(code), errmsg(message), errhint(hint)))`.
pub fn raise_with_hint(code: PgSqlErrorCode, message: impl Display, hint: impl Display) -> ! {
    pgrx::pg_sys::panic::ErrorReport::new(code, message.to_string(), pgrx::function_name!())
        .set_hint(hint.to_string())
        .report(PgLogLevel::ERROR);
    unreachable!("ereport(ERROR) returned")
}

/// `raise`, `hint` its HINT.
pub fn raise_guided(code: PgSqlErrorCode, message: impl Display, hint: Option<&str>) -> ! {
    match hint {
        Some(hint) => raise_with_hint(code, message, hint),
        None => raise(code, message),
    }
}

/// `ereport(ERROR, (errcode_for_file_access(), errmsg("<message>: %m")))` for `errno`.
pub fn raise_file(errno: i32, message: impl Display) -> ! {
    raise_file_guided(errno, message, None)
}

/// `raise_file`, `hint` its HINT.
pub fn raise_file_guided(errno: i32, message: impl Display, hint: Option<&str>) -> ! {
    report_file(PgLogLevel::ERROR, errno, message, hint);
    unreachable!("ereport(ERROR) returned")
}

/// `ereport(WARNING, (errcode_for_file_access(), errmsg("<message>: %m")))` for `errno`.
pub fn warn_file(errno: i32, message: impl Display) {
    report_file(PgLogLevel::WARNING, errno, message, None)
}

/// `elog(ERROR, message)`: an internal error.
pub fn internal(message: impl Display) -> ! {
    raise(PgSqlErrorCode::ERRCODE_INTERNAL_ERROR, message)
}
