//! `PG_TRY` for Rust: one sigsetjmp boundary around a block of Rust code,
//! catching both the longjmp of an ERROR raised by an unguarded C call
//! (`pg::raw`, `bulkload`) and the panic pgrx makes of an ERROR raised by a
//! guarded `pg_sys` call (or a Rust `panic!`).  The loader's per-row path
//! pays this once per row, as pg_bulkload's C does.

use std::any::Any;
use std::mem::MaybeUninit;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

use cee_scape::{call_with_sigsetjmp, SigJmpBufFields};
use pgrx::pg_sys;
use pgrx::pg_sys::panic::{CaughtError, ErrorReportWithLevel};
use pgrx::PgSqlErrorCode;

unsafe extern "C-unwind" {
    fn pg_re_throw();
}

/// What `try_pg` caught.  Boxed, so a `Result<_, Caught>` is two words and
/// the per-row `try_pg` moves little.
pub struct Caught(Box<Inner>);

struct Inner {
    sqlerrcode: i32,
    /// the ERROR's message bytes, in the server encoding; a NULL message stays None
    message: Option<Vec<u8>>,
    /// a Rust panic (a bug), not a PostgreSQL ERROR: never swallowed as a row's error
    rust_panic: bool,
    origin: Origin,
}

enum Origin {
    /// an ERROR that longjmped here; it is still on PostgreSQL's error stack
    Longjmp,
    /// a pgrx panic: a PostgreSQL ERROR caught at a guarded call (still on
    /// the error stack) or an ERROR raised in Rust (not)
    Panic {
        payload: Box<dyn Any + Send>,
        on_error_stack: bool,
    },
}

impl Caught {
    pub fn sqlerrcode(&self) -> PgSqlErrorCode {
        PgSqlErrorCode::from(self.0.sqlerrcode)
    }

    /// The message bytes as PostgreSQL holds them; `None` for a NULL message.
    pub fn message(&self) -> Option<&[u8]> {
        self.0.message.as_deref()
    }

    pub fn is_rust_panic(&self) -> bool {
        self.0.rust_panic
    }

    /// A PostgreSQL ERROR remains on its error stack until flush or rethrow.
    pub fn on_error_stack(&self) -> bool {
        matches!(
            self.0.origin,
            Origin::Longjmp
                | Origin::Panic {
                    on_error_stack: true,
                    ..
                }
        )
    }

    /// The message bytes, moved out (`message()` is `None` afterwards).
    pub fn take_message(&mut self) -> Option<Vec<u8>> {
        self.0.message.take()
    }

    /// Swallow the error: `FlushErrorState()` when it is on the error stack.
    pub fn flush(self) {
        match self.0.origin {
            Origin::Longjmp
            | Origin::Panic {
                on_error_stack: true,
                ..
            } => {
                // SAFETY: an error is on the stack (CopyErrorData succeeded).
                unsafe { pg_sys::FlushErrorState() }
            }
            Origin::Panic { .. } => {}
        }
    }

    /// `PG_RE_THROW()`: the same error, to the next boundary.  An error that
    /// longjmped here is re-thrown inside pgrx's own boundary, which turns it
    /// into the panic pgrx expects, so the Rust frames above unwind and the
    /// next guard (`PgTryBuilder`, `pg_guard`) sees it.
    pub fn rethrow(self) -> ! {
        let inner = *self.0;
        match inner.origin {
            Origin::Longjmp => {
                // SAFETY: the error is still on the stack; pg_re_throw longjmps
                // into the boundary just set up around it.
                unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| pg_re_throw()) };
                unreachable!("pg_re_throw returned")
            }
            Origin::Panic { payload, .. } => resume_unwind(payload),
        }
    }

    fn from_panic(payload: Box<dyn Any + Send>) -> Caught {
        let (sqlerrcode, message, rust_panic, on_error_stack) =
            match payload.downcast_ref::<CaughtError>() {
                Some(CaughtError::PostgresError(r)) => (
                    r.sql_error_code() as i32,
                    Some(r.message().as_bytes().to_vec()),
                    false,
                    true,
                ),
                Some(CaughtError::ErrorReport(r)) => (
                    r.sql_error_code() as i32,
                    Some(r.message().as_bytes().to_vec()),
                    false,
                    false,
                ),
                Some(CaughtError::RustPanic { ereport: r, .. }) => (
                    r.sql_error_code() as i32,
                    Some(r.message().as_bytes().to_vec()),
                    true,
                    false,
                ),
                // pgrx's ereport!(ERROR) raised in Rust is panic_any(ErrorReportWithLevel)
                None => match payload.downcast_ref::<ErrorReportWithLevel>() {
                    Some(r) => (
                        r.sql_error_code() as i32,
                        Some(r.message().as_bytes().to_vec()),
                        false,
                        false,
                    ),
                    None => {
                        let message = payload
                            .downcast_ref::<&str>()
                            .map(|s| s.to_string())
                            .or_else(|| payload.downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "panic".to_string());
                        (
                            PgSqlErrorCode::ERRCODE_INTERNAL_ERROR as i32,
                            Some(message.into_bytes()),
                            true,
                            false,
                        )
                    }
                },
            };
        Caught(Box::new(Inner {
            sqlerrcode,
            message,
            rust_panic,
            origin: Origin::Panic {
                payload,
                on_error_stack,
            },
        }))
    }
}

/// Run `f` inside one `PG_TRY`: `Err` with what was caught, the memory
/// context restored to the caller's.  Rust destructors of `f`'s frames run
/// only for the panic path: a longjmp from an unguarded C call skips the
/// frames between it and this try without dropping their values, so the
/// caller keeps values with destructors out of those frames and does any
/// cleanup in the `Err` arm, as pg_bulkload's `PG_CATCH` blocks do.  The
/// crate keeps that rule by calling unguarded C only inside a try whose
/// skipped frames hold no such value: the reader and probe tries for BINARY
/// tuple formation, the slot try of `load::Run::run_slots`, the exchange try of
/// `run_exchange`, the leader's response try and
/// FILTER try in `serve_requests`, and the build try of
/// `btbuild::merge_build` (whose page states live above it); every other C
/// call goes through pgrx's boundary and arrives as a panic.
pub fn try_pg<R>(f: impl FnOnce() -> R) -> Result<R, Caught> {
    // SAFETY: the pattern of pgrx's pg_guard_ffi_boundary: the jump buffer
    // lives for the callback; the exception and context stacks are restored
    // on both paths; the error data is copied while the error is current.
    unsafe {
        let caller_context = pg_sys::CurrentMemoryContext;
        let prev_exception_stack = pg_sys::PG_exception_stack;
        let prev_error_context_stack = pg_sys::error_context_stack;
        let mut result: MaybeUninit<Result<R, Caught>> = MaybeUninit::uninit();
        let f = AssertUnwindSafe(f);
        let jump_value = call_with_sigsetjmp(false, |jump_buffer| {
            pg_sys::PG_exception_stack = std::mem::transmute::<
                *const SigJmpBufFields,
                *mut pg_sys::sigjmp_buf,
            >(jump_buffer as *const SigJmpBufFields);
            result.write(match catch_unwind(f) {
                Ok(v) => Ok(v),
                Err(payload) => Err(Caught::from_panic(payload)),
            });
            0
        });
        pg_sys::PG_exception_stack = prev_exception_stack;
        pg_sys::error_context_stack = prev_error_context_stack;
        if jump_value == 0 {
            result.assume_init()
        } else {
            pg_sys::CurrentMemoryContext = caller_context;
            let errdata = pg_sys::CopyErrorData();
            let caught = Caught(Box::new(Inner {
                sqlerrcode: (*errdata).sqlerrcode,
                message: cstring((*errdata).message),
                rust_panic: false,
                origin: Origin::Longjmp,
            }));
            pg_sys::FreeErrorData(errdata);
            Err(caught)
        }
    }
}

/// The bytes of a C string, `None` for NULL.
unsafe fn cstring(p: *const std::ffi::c_char) -> Option<Vec<u8>> {
    if p.is_null() {
        None
    } else {
        Some(std::ffi::CStr::from_ptr(p).to_bytes().to_vec())
    }
}
