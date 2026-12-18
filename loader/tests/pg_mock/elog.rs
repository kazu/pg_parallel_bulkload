//! elog.c: a report is kept from errstart to errfinish; an ERROR longjmps to
//! `PG_exception_stack` as `pg_re_throw`, and CopyErrorData gives it back.
//! The message functions are variadic in C; on x86-64 the arguments a format
//! takes arrive in the same registers and stack slots as these fixed ones, and
//! go to the C library's snprintf as they came.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::Mutex;

use pgrx::{pg_sys, PgLogLevel};

const LOG: c_int = PgLogLevel::LOG as c_int;
const NOTICE: c_int = PgLogLevel::NOTICE as c_int;
const WARNING: c_int = PgLogLevel::WARNING as c_int;
const ERROR: c_int = PgLogLevel::ERROR as c_int;

#[derive(Clone, Debug)]
pub struct Report {
    pub level: c_int,
    pub code: c_int,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
    pub context: Option<String>,
}

/// Reports between errstart and errfinish (a report may start inside another).
static STARTED: Mutex<Vec<Report>> = Mutex::new(Vec::new());
/// The ERROR being thrown.
static THROWN: Mutex<Option<Report>> = Mutex::new(None);
/// Reports below ERROR that were finished.
static FINISHED: Mutex<Vec<Report>> = Mutex::new(Vec::new());

unsafe extern "C" {
    fn siglongjmp(env: *mut c_void, val: c_int) -> !;
}

/// The reports below ERROR finished so far, emptied.
pub fn take_reports() -> Vec<Report> {
    std::mem::take(&mut *FINISHED.lock().unwrap())
}

/// The LOGs of the search for a free chunk_id among the reports taken, a
/// line each.
pub fn take_searches() -> String {
    take_reports()
        .iter()
        .filter(|r| r.message.starts_with("still searching"))
        .map(|r| format!("{} {}", r.level, r.message))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A load's stage line (load.rs `report_stages`) among the reports taken.
pub fn stage_line() -> String {
    take_reports()
        .into_iter()
        .map(|r| r.message)
        .find(|m| m.starts_with("ppbl load:") && m.contains(" workers, "))
        .expect("the stage line")
}

fn sqlstate(s: &[u8; 5]) -> c_int {
    s.iter()
        .enumerate()
        .map(|(i, c)| ((*c as c_int - b'0' as c_int) & 0x3f) << (6 * i))
        .sum()
}

unsafe fn format(fmt: *const c_char, a: [u64; 6]) -> String {
    let mut buf = vec![0u8; 4096];
    unsafe {
        libc::snprintf(
            buf.as_mut_ptr().cast(),
            buf.len(),
            fmt,
            a[0],
            a[1],
            a[2],
            a[3],
            a[4],
            a[5],
        );
        CStr::from_ptr(buf.as_ptr().cast())
            .to_string_lossy()
            .into_owned()
    }
}

fn with_started(f: impl FnOnce(&mut Report)) -> c_int {
    if let Some(r) = STARTED.lock().unwrap().last_mut() {
        f(r);
    }
    0
}

#[no_mangle]
pub extern "C-unwind" fn errstart(elevel: c_int, _domain: *const c_char) -> bool {
    if elevel < LOG {
        return false;
    }
    let code = if elevel >= ERROR {
        sqlstate(b"XX000")
    } else if elevel >= WARNING {
        sqlstate(b"01000")
    } else {
        0
    };
    STARTED.lock().unwrap().push(Report {
        level: elevel,
        code,
        message: String::new(),
        detail: None,
        hint: None,
        context: None,
    });
    true
}

#[no_mangle]
pub extern "C-unwind" fn errstart_cold(elevel: c_int, domain: *const c_char) -> bool {
    errstart(elevel, domain)
}

#[no_mangle]
pub extern "C-unwind" fn message_level_is_interesting(elevel: c_int) -> bool {
    elevel >= LOG
}

#[no_mangle]
pub extern "C-unwind" fn errcode(sqlerrcode: c_int) -> c_int {
    with_started(|r| r.code = sqlerrcode)
}

#[no_mangle]
pub extern "C-unwind" fn errcode_for_file_access() -> c_int {
    let code = match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ENOENT) => sqlstate(b"58P01"),
        Some(libc::EACCES) | Some(libc::EPERM) => sqlstate(b"42501"),
        _ => sqlstate(b"58030"),
    };
    with_started(|r| r.code = code)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn errmsg(
    fmt: *const c_char,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
    e: u64,
) -> c_int {
    let m = unsafe { format(fmt, [a, b, c, d, e, 0]) };
    with_started(|r| r.message = m)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn errmsg_internal(
    fmt: *const c_char,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
    e: u64,
) -> c_int {
    unsafe { errmsg(fmt, a, b, c, d, e) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn errdetail(
    fmt: *const c_char,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
    e: u64,
) -> c_int {
    let m = unsafe { format(fmt, [a, b, c, d, e, 0]) };
    with_started(|r| r.detail = Some(m))
}

#[no_mangle]
pub unsafe extern "C-unwind" fn errhint(
    fmt: *const c_char,
    a: u64,
    b: u64,
    c: u64,
    d: u64,
    e: u64,
) -> c_int {
    let m = unsafe { format(fmt, [a, b, c, d, e, 0]) };
    with_started(|r| r.hint = Some(m))
}

#[no_mangle]
pub unsafe extern "C-unwind" fn errcontext_msg(_fmt: *const c_char) -> c_int {
    0
}

#[no_mangle]
pub unsafe extern "C-unwind" fn errfinish(
    _file: *const c_char,
    _line: c_int,
    _func: *const c_char,
) {
    let Some(report) = STARTED.lock().unwrap().pop() else {
        return;
    };
    if report.level >= ERROR {
        super::mq::count_reraised_error();
        *THROWN.lock().unwrap() = Some(report);
        unsafe { pg_re_throw() }
    }
    if report.level >= NOTICE {
        super::mq::forward_notice(&report);
    }
    FINISHED.lock().unwrap().push(report);
}

/// The ERROR the last longjmp threw, taken.
pub fn take_thrown() -> Option<Report> {
    THROWN.lock().unwrap().take()
}

/// `ereport(ERROR, (errcode(code), errmsg("%s", message)))` from inside PostgreSQL.
pub fn throw(code: pgrx::PgSqlErrorCode, message: String) -> ! {
    *THROWN.lock().unwrap() = Some(Report {
        level: ERROR,
        code: code as c_int,
        message,
        detail: None,
        hint: None,
        context: None,
    });
    // SAFETY: an ERROR thrown as PostgreSQL throws it.
    unsafe { pg_re_throw() }
}

pub fn throw_with_context(code: pgrx::PgSqlErrorCode, message: String, context: String) -> ! {
    *THROWN.lock().unwrap() = Some(Report {
        level: ERROR,
        code: code as c_int,
        message,
        detail: None,
        hint: None,
        context: Some(context),
    });
    unsafe { pg_re_throw() }
}

pub fn current_error() -> Option<Report> {
    THROWN.lock().unwrap().clone()
}

pub fn raise_report(report: Report) -> ! {
    *THROWN.lock().unwrap() = Some(report);
    unsafe { pg_re_throw() }
}

pub fn expression_diagnostic(level: c_int, message: String) {
    let report = Report {
        level,
        code: if level >= WARNING {
            sqlstate(b"01000")
        } else {
            sqlstate(b"00000")
        },
        message,
        detail: None,
        hint: None,
        context: Some("PL/pgSQL function f(integer) line 1 at RAISE".into()),
    };
    super::mq::forward_notice(&report);
    FINISHED.lock().unwrap().push(report);
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pg_re_throw() -> ! {
    unsafe { siglongjmp(pg_sys::PG_exception_stack.cast(), 1) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn CopyErrorData() -> *mut pg_sys::ErrorData {
    let r = THROWN.lock().unwrap().clone().expect("an ERROR thrown");
    unsafe {
        let e = libc::calloc(1, size_of::<pg_sys::ErrorData>()).cast::<pg_sys::ErrorData>();
        (*e).elevel = r.level;
        (*e).sqlerrcode = r.code;
        (*e).message = super::memory::cstr(&r.message);
        (*e).detail = r
            .detail
            .as_deref()
            .map_or(std::ptr::null_mut(), super::memory::cstr);
        (*e).context = r
            .context
            .as_deref()
            .map_or(std::ptr::null_mut(), super::memory::cstr);
        e
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn FreeErrorData(edata: *mut pg_sys::ErrorData) {
    unsafe {
        libc::free((*edata).message.cast());
        libc::free((*edata).detail.cast());
        libc::free((*edata).context.cast());
        libc::free(edata.cast());
    }
}

#[no_mangle]
pub extern "C-unwind" fn FlushErrorState() {
    *THROWN.lock().unwrap() = None;
    STARTED.lock().unwrap().clear();
}

/// The signal of `terminate_when` or `cancel_when`: when it is pending, and
/// what ProcessInterrupts does then.
type Interrupt = (fn() -> bool, fn());
static INTERRUPT: Mutex<Option<Interrupt>> = Mutex::new(None);

fn interrupt_when(when: fn() -> bool, then: fn()) {
    *INTERRUPT.lock().unwrap() = Some((when, then));
    // SAFETY: the variable's storage (mod.rs).
    unsafe { pg_sys::InterruptPending = 1 };
}

/// pg_terminate_backend's SIGTERM, from the moment `when` holds: the next
/// CHECK_FOR_INTERRUPTS ends the backend with FATAL (postgres.c's die and
/// ProcessInterrupts), which leaves through proc_exit(1) without the catch
/// an ERROR longjmps to.  For a backend of its own process.
pub fn terminate_when(when: fn() -> bool) {
    // SAFETY: the end of the backend's process, without the test's atexit.
    interrupt_when(when, || unsafe { libc::_exit(1) });
}

/// pg_cancel_backend's SIGINT, from the moment `when` holds: the next
/// CHECK_FOR_INTERRUPTS raises ERROR 57014 (postgres.c's
/// StatementCancelHandler and ProcessInterrupts).
pub fn cancel_when(when: fn() -> bool) {
    interrupt_when(when, || {
        let code = pgrx::PgSqlErrorCode::ERRCODE_QUERY_CANCELED;
        throw(code, "canceling statement due to user request".into())
    });
}

#[no_mangle]
pub extern "C-unwind" fn ProcessInterrupts() {
    let pending = *INTERRUPT.lock().unwrap();
    if let Some((_, then)) = pending.filter(|(when, _)| when()) {
        // taken, as ProcessInterrupts clears the flags before it acts
        *INTERRUPT.lock().unwrap() = None;
        // SAFETY: the variable's storage (mod.rs).
        unsafe { pg_sys::InterruptPending = 0 };
        then();
    }
}
