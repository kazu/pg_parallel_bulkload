//! PostgreSQL backend-local LOGFILE and LSF directory handling.

use std::cell::RefCell;
use std::ffi::CString;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use pgrx::{pg_sys, PgLogLevel, PgSqlErrorCode};

use crate::pg::{error, fd, raw};

struct Logger {
    path: String,
    fd: fd::Fd,
    verbose: bool,
    writer: bool,
}

thread_local! {
    static LOGGER: RefCell<Option<Logger>> = const { RefCell::new(None) };
}

fn report_level(elevel: i32, bytes: &[u8]) {
    let message = CString::new(bytes).expect("no NUL in a log line");
    // SAFETY: PostgreSQL's ereport sequence is guarded so ERROR unwinds Rust frames.
    unsafe {
        pg_sys::ffi::pg_guard_ffi_boundary(|| {
            if raw::errstart(elevel, std::ptr::null()) {
                raw::errmsg(c"%s".as_ptr(), message.as_ptr());
                raw::errfinish(c"ppbl".as_ptr(), 0, std::ptr::null());
            }
        })
    }
}

/// `CreateLogger(path, verbose, writer)`.
pub fn create(path: &str, verbose: bool, writer: bool) {
    // Like the C logger's reset, leave an earlier descriptor to its PG
    // ResourceOwner. It may already have been closed by transaction abort.
    LOGGER.with(|state| *state.borrow_mut() = None);
    if !Path::new(path).is_absolute() {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            format!("relative path not allowed for LOGFILE: {path}"),
        );
    }
    let cpath = CString::new(path).expect("no NUL in the LOGFILE path");
    let opened = fd::open_transient(&cpath, libc::O_CREAT | libc::O_WRONLY | libc::O_APPEND)
        .unwrap_or_else(|errno| {
            error::raise_file(errno, format!("could not open loader log file \"{path}\""))
        });
    LOGGER.with(|state| {
        *state.borrow_mut() = Some(Logger {
            path: path.to_owned(),
            fd: opened,
            verbose,
            writer,
        });
    });
}

/// Log a line already in server encoding.
pub fn log_bytes(elevel: i32, text: &[u8]) {
    assert!(!text.contains(&0), "no NUL in a log line");
    let result = LOGGER.with(|state| {
        let state = state.borrow();
        let logger = state.as_ref()?;
        if logger.writer && elevel <= PgLogLevel::INFO as i32 {
            return None;
        }
        let fd = logger.fd;
        let path = &logger.path;
        let io = (|| {
            fd.lock_exclusive()
                .map_err(|errno| (errno, "lock", path.as_str().to_owned()))?;
            if let Err(errno) = fd.seek_end() {
                let _ = fd.unlock();
                return Err((errno, "seek", path.as_str().to_owned()));
            }
            let written = fd.write_once_eio(text);
            let unlocked = fd.unlock();
            if let Err(errno) = written {
                return Err((errno, "write", path.as_str().to_owned()));
            }
            unlocked.map_err(|errno| (errno, "lock", path.as_str().to_owned()))
        })();
        Some((io, logger.verbose))
    });
    let Some((io, verbose)) = result else { return };
    if let Err((errno, operation, path)) = io {
        error::raise_file(
            errno,
            format!("could not {operation} loader log file \"{path}\""),
        );
    }
    if elevel >= PgLogLevel::ERROR as i32 || (verbose && elevel >= PgLogLevel::WARNING as i32) {
        let len = text
            .iter()
            .rposition(|byte| {
                // SAFETY: `isspace` accepts every unsigned-byte value.
                unsafe { libc::isspace(i32::from(*byte)) == 0 }
            })
            .map_or(0, |index| index + 1);
        report_level(elevel, &text[..len]);
    }
}

/// Log a UTF-8 string.
pub fn log(elevel: i32, text: &str) {
    log_bytes(elevel, text.as_bytes())
}

/// `LoggerClose`, warning on a failed close.
pub fn close() {
    LOGGER.with(|state| {
        if let Some(logger) = state.borrow_mut().take() {
            if let Err(errno) = fd::close_transient_checked(logger.fd) {
                error::warn_file(
                    errno,
                    format!("could not close loader log file \"{}\"", logger.path),
                );
            }
        }
    });
}

/// Validate or create the single pg_bulkload LSF directory.
pub fn validate_lsf_directory() {
    validate_lsf_directory_at("pg_bulkload")
}

/// Validate or create an LSF directory at a caller supplied path.
pub fn validate_lsf_directory_at(path: &str) {
    match std::fs::metadata(path) {
        Ok(metadata) => {
            if !metadata.is_dir() {
                error::internal(format!(
                    "pg_bulkload: required LSF directory \"{path}\" does not exist"
                ));
            }
        }
        Err(_) => {
            report_level(
                PgLogLevel::LOG as i32,
                format!("pg_bulkload: creating missing LSF directory \"{path}\"").as_bytes(),
            );
            if let Err(err) = std::fs::DirBuilder::new().mode(0o700).create(path) {
                let errno = err.raw_os_error().unwrap_or(0);
                error::internal(format!(
                    "could not create missing directory \"{path}\": {}",
                    error::strerror(errno)
                ));
            }
        }
    }
}
