//! smgr.c over md.c's first segment file: a relation opened by its locator
//! and backend writes its blocks to its path (relpath.c, file.rs) in the
//! data directory (the current directory).

use std::os::unix::fs::FileExt;

use pgrx::pg_sys;

#[no_mangle]
pub extern "C-unwind" fn smgropen(
    rlocator: pg_sys::RelFileLocator,
    backend: pg_sys::ProcNumber,
) -> pg_sys::SMgrRelation {
    // SAFETY: room for one relation, zeroed.
    unsafe {
        let r = libc::calloc(1, size_of::<pg_sys::SMgrRelationData>())
            .cast::<pg_sys::SMgrRelationData>();
        (*r).smgr_rlocator = pg_sys::RelFileLocatorBackend {
            locator: rlocator,
            backend,
        };
        r
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn smgrclose(reln: pg_sys::SMgrRelation) {
    // SAFETY: a relation of smgropen.
    unsafe { libc::free(reln.cast()) }
}

/// The file of the fork (md.c's mdopenfork).
fn open_fork(reln: pg_sys::SMgrRelation, forknum: pg_sys::ForkNumber::Type) -> std::fs::File {
    // SAFETY: a relation of smgropen.
    let r = unsafe { (*reln).smgr_rlocator };
    let l = r.locator;
    let path = super::file::GetRelationPath(l.dbOid, l.spcOid, l.relNumber, r.backend, forknum);
    let name = super::file::path_of(path.str_.as_ptr());
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&name)
        .unwrap_or_else(|e| {
            super::elog::throw(
                pgrx::PgSqlErrorCode::ERRCODE_UNDEFINED_FILE,
                format!("could not open file \"{name}\": {e}"),
            )
        })
}

/// The blocks `blocknum..blocknum + nblocks`, from the fork's file.
#[no_mangle]
pub unsafe extern "C-unwind" fn smgrreadv(
    reln: pg_sys::SMgrRelation,
    forknum: pg_sys::ForkNumber::Type,
    blocknum: pg_sys::BlockNumber,
    buffers: *mut *mut std::ffi::c_void,
    nblocks: pg_sys::BlockNumber,
) {
    let file = open_fork(reln, forknum);
    for i in 0..nblocks as usize {
        let at = (blocknum as u64 + i as u64) * pg_sys::BLCKSZ as u64;
        // SAFETY: `nblocks` buffers of BLCKSZ bytes.
        let page = unsafe {
            std::slice::from_raw_parts_mut((*buffers.add(i)).cast::<u8>(), pg_sys::BLCKSZ as usize)
        };
        file.read_exact_at(page, at).unwrap();
    }
}

/// `nblocks` zeroed blocks from `blocknum`.
#[no_mangle]
pub extern "C-unwind" fn smgrzeroextend(
    reln: pg_sys::SMgrRelation,
    forknum: pg_sys::ForkNumber::Type,
    blocknum: pg_sys::BlockNumber,
    nblocks: std::ffi::c_int,
    _skip_fsync: bool,
) {
    let file = open_fork(reln, forknum);
    let zeros = vec![0u8; nblocks as usize * pg_sys::BLCKSZ as usize];
    file.write_all_at(&zeros, blocknum as u64 * pg_sys::BLCKSZ as u64)
        .unwrap();
}

/// The `nblocks` pages of `buffers` from `blocknum`.
#[no_mangle]
pub unsafe extern "C-unwind" fn smgrwritev(
    reln: pg_sys::SMgrRelation,
    forknum: pg_sys::ForkNumber::Type,
    blocknum: pg_sys::BlockNumber,
    buffers: *mut *const std::ffi::c_void,
    nblocks: pg_sys::BlockNumber,
    _skip_fsync: bool,
) {
    let file = open_fork(reln, forknum);
    for i in 0..nblocks as usize {
        // SAFETY: `nblocks` pages of BLCKSZ bytes.
        let page = unsafe {
            std::slice::from_raw_parts((*buffers.add(i)).cast::<u8>(), pg_sys::BLCKSZ as usize)
        };
        file.write_all_at(page, (blocknum as u64 + i as u64) * pg_sys::BLCKSZ as u64)
            .unwrap();
    }
}
