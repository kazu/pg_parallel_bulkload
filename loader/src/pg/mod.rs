//! The .so boundary to PostgreSQL: thin wrappers over `pg_sys`, each
//! upholding one invariant (stated in its Safety comment), so that the
//! loader's logic above them is written without `unsafe`.
//!
//! Errors raised by PostgreSQL inside these calls unwind as pgrx panics up to
//! the nearest guard (`pg_guard`, `PgTryBuilder`), running the Rust
//! destructors on the way; nothing here catches them.

pub mod bgworker;
pub mod btree;
pub mod diagnostics;
pub mod dsm;
pub mod error;
pub mod fd;
pub mod fileset;
pub mod fmgr;
pub mod index;
pub mod latch;
pub mod locale;
pub mod memory;
pub mod os;
pub mod page;
pub mod pgtry;
pub mod prng;
pub mod raw;
pub mod relation;
pub mod smgr;
pub mod sortsupport;
pub mod srf;
pub mod tempfile;
pub mod toast;
pub mod tuple;
pub mod xact;
pub mod xlog;
