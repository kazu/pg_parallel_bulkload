//! Rust implementations of the loader's row, reader, and writer boundaries.

pub(crate) mod binary_sink;
pub(crate) mod convert;
mod local_direct;
pub mod logger;
pub(crate) mod queue;
pub(crate) mod reader;
pub(crate) mod source;
pub(crate) mod special;
pub(crate) mod writer;
mod writer_contract;

pub use convert::{Checker, Filter, Former, TupleChecker};
#[cfg(feature = "unit_probe")]
pub(crate) use queue::ParallelWriter;
pub use reader::{BinaryField, Parser, Reader};
pub use source::Source;
pub use writer::{Writer, WriterKind, WriterResult, WriterSettings};
pub use writer_contract::{truncate_table, verify_target, LoadStatus};

/// The load-status directory shared with pg_bulkload recovery.
pub const LSF_DIR: &str = "pg_bulkload";

/// The format-compatible version reported in the load log.
pub const VERSION: &str = "3.1.24";

pub const DEFAULT_MAX_DUP_ERRORS: i64 = 0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum OnDuplicate {
    KeepNew = 0,
    KeepOld = 1,
}

pub fn validate_lsf_directory() {
    logger::validate_lsf_directory()
}
