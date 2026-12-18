//! The order of a loadstatus file's update: the record first, then its fsync
//! when the load syncs the file at all.

/// The step of `write_then_sync` that failed, with its errno.
#[derive(Debug, PartialEq, Eq)]
pub enum Failed {
    Write(i32),
    Fsync(i32),
}

/// `write`, then `fsync` when `sync`; an error stops at its step.
pub fn write_then_sync(
    sync: bool,
    write: impl FnOnce() -> Result<(), i32>,
    fsync: impl FnOnce() -> Result<(), i32>,
) -> Result<(), Failed> {
    write().map_err(Failed::Write)?;
    if sync {
        fsync().map_err(Failed::Fsync)?;
    }
    Ok(())
}
