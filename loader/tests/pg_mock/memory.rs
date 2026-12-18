//! mcxt.c without contexts: every allocation is the C library's, freed by
//! pfree and otherwise left to the end of the test.

use std::ffi::{c_char, c_int, c_void};

use pgrx::pg_sys;

/// A malloc'd NUL-terminated copy of `s`, as pstrdup.
pub fn cstr(s: &str) -> *mut c_char {
    // SAFETY: room for the bytes and the NUL.
    unsafe {
        let p = libc::malloc(s.len() + 1).cast::<u8>();
        std::ptr::copy_nonoverlapping(s.as_ptr(), p, s.len());
        *p.add(s.len()) = 0;
        p.cast()
    }
}

#[no_mangle]
pub extern "C-unwind" fn palloc(size: usize) -> *mut c_void {
    // SAFETY: plain call.
    unsafe { libc::malloc(size.max(1)) }
}

#[no_mangle]
pub extern "C-unwind" fn palloc0(size: usize) -> *mut c_void {
    // SAFETY: plain call.
    unsafe { libc::calloc(1, size.max(1)) }
}

#[no_mangle]
pub extern "C-unwind" fn MemoryContextAllocZero(
    _context: pg_sys::MemoryContext,
    size: usize,
) -> *mut c_void {
    palloc0(size)
}

#[no_mangle]
pub extern "C-unwind" fn palloc_aligned(size: usize, alignto: usize, flags: c_int) -> *mut c_void {
    let mut p = std::ptr::null_mut();
    // SAFETY: an out-pointer; the block is zeroed when asked.
    unsafe {
        if libc::posix_memalign(&mut p, alignto.max(size_of::<usize>()), size.max(1)) != 0 {
            return std::ptr::null_mut();
        }
        if flags & pg_sys::MCXT_ALLOC_ZERO as c_int != 0 {
            std::ptr::write_bytes(p.cast::<u8>(), 0, size);
        }
    }
    p
}

#[no_mangle]
pub unsafe extern "C-unwind" fn repalloc(pointer: *mut c_void, size: usize) -> *mut c_void {
    // SAFETY: a block of this allocator.
    unsafe { libc::realloc(pointer, size.max(1)) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pfree(pointer: *mut c_void) {
    // SAFETY: a block of this allocator.
    unsafe { libc::free(pointer) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pstrdup(s: *const c_char) -> *mut c_char {
    // SAFETY: a NUL-terminated string.
    unsafe { libc::strdup(s) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pg_strcasecmp(a: *const c_char, b: *const c_char) -> c_int {
    // SAFETY: NUL-terminated strings.
    unsafe { libc::strcasecmp(a, b) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pg_strncasecmp(
    a: *const c_char,
    b: *const c_char,
    n: usize,
) -> c_int {
    // SAFETY: NUL-terminated strings.
    unsafe { libc::strncasecmp(a, b, n) }
}

unsafe extern "C" {
    fn vsnprintf(s: *mut c_char, n: usize, fmt: *const c_char, ap: *mut c_void) -> c_int;
    fn vfprintf(f: *mut libc::FILE, fmt: *const c_char, ap: *mut c_void) -> c_int;
}

// port/snprintf.c's entry points, on the C library's printf (see elog.rs for
// the fixed arguments standing for the variadic ones)

#[no_mangle]
pub unsafe extern "C-unwind" fn pg_vsnprintf(
    s: *mut c_char,
    n: usize,
    fmt: *const c_char,
    ap: *mut c_void,
) -> c_int {
    // SAFETY: the caller's buffer, format and va_list.
    unsafe { vsnprintf(s, n, fmt, ap) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pg_vfprintf(
    f: *mut libc::FILE,
    fmt: *const c_char,
    ap: *mut c_void,
) -> c_int {
    // SAFETY: the caller's stream, format and va_list.
    unsafe { vfprintf(f, fmt, ap) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pg_snprintf(
    s: *mut c_char,
    n: usize,
    fmt: *const c_char,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
    e: u64,
    f: u64,
) -> c_int {
    // SAFETY: the caller's buffer and format.
    unsafe { libc::snprintf(s, n, fmt, a, b, c, d, e, f) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pg_sprintf(
    s: *mut c_char,
    fmt: *const c_char,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
) -> c_int {
    // SAFETY: the caller's buffer and format.
    unsafe { libc::sprintf(s, fmt, a, b, c, d) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pg_fprintf(
    f: *mut libc::FILE,
    fmt: *const c_char,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
) -> c_int {
    // SAFETY: the caller's stream and format.
    unsafe { libc::fprintf(f, fmt, a, b, c, d) }
}
