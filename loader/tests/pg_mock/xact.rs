//! xact.c and combocid.c: the test runs in one transaction, in its top
//! subtransaction; a worker's process starts with none, and runs in the
//! leader's once it restores it.

use std::ffi::c_char;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use pgrx::pg_sys;

/// The transaction's ID.
pub const XID: pg_sys::TransactionId = pg_sys::TransactionId::from_inner(1000);
/// `TopSubTransactionId`.
pub const SUBXID: pg_sys::SubTransactionId = 1;

/// The backend's globals a load reads: its database, the GUCs it sizes its
/// memory by, temp_file_limit at PostgreSQL's default (none), and the WAL
/// level of a primary.
pub fn start_backend() {
    // SAFETY: the variables' storage (mod.rs), written before any load runs.
    unsafe {
        pg_sys::MyDatabaseId = pg_sys::Oid::from(super::rel::DATABASE);
        pg_sys::MyDatabaseTableSpace = pg_sys::DEFAULTTABLESPACE_OID;
        pg_sys::MyProcPid = libc::getpid();
        pg_sys::maintenance_work_mem = 65536;
        pg_sys::work_mem = 4096;
        pg_sys::temp_file_limit = -1;
        pg_sys::enableFsync = true;
        pg_sys::wal_level = pg_sys::WalLevel::WAL_LEVEL_REPLICA as i32;
    }
    CURRENT.store(XID.into_inner(), Ordering::Relaxed);
    COMBO_CIDS.lock().unwrap().clear();
    super::heap::DELETED.lock().unwrap().clear();
    super::parallel::start_procs();
    super::toast::oid_counter();
}

/// A transaction a worker starts of its own, not the leader's.
pub const WORKER_XID: pg_sys::TransactionId = pg_sys::TransactionId::from_inner(2000);

/// The transaction this process runs in (0: none).
static CURRENT: AtomicU32 = AtomicU32::new(0);
/// combocid.c's comboCids: the (cmin, cmax) pairs of this process's
/// transaction, a combo command ID being an index into them.
static COMBO_CIDS: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());

/// A worker's backend as the postmaster starts it: no transaction, no combo
/// command IDs, nothing in its relcache.
pub fn start_worker_backend() {
    CURRENT.store(0, Ordering::Relaxed);
    COMBO_CIDS.lock().unwrap().clear();
    super::rel::forget_entry();
}

/// The transaction this process runs in.
pub fn current() -> Option<pg_sys::TransactionId> {
    match CURRENT.load(Ordering::Relaxed) {
        0 => None,
        xid => Some(pg_sys::TransactionId::from_inner(xid)),
    }
}

/// A combo command ID of this process's transaction: a row it inserted
/// and then updated has one.
pub fn new_combo_cid() -> u32 {
    let mut combos = COMBO_CIDS.lock().unwrap();
    let cmin = pg_sys::FirstCommandId;
    combos.push((cmin, cmin + 1));
    combos.len() as u32 - 1
}

/// Whether this process can read the command IDs behind `combo_cid`.
pub fn knows_combo_cid(combo_cid: u32) -> bool {
    (combo_cid as usize) < COMBO_CIDS.lock().unwrap().len()
}

fn end_transaction() {
    CURRENT.store(0, Ordering::Relaxed);
    COMBO_CIDS.lock().unwrap().clear();
}

/// A worker's own transaction (`WORKER_XID`).
#[no_mangle]
pub extern "C-unwind" fn StartTransactionCommand() {
    assert_eq!(current(), None, "pg_mock: a transaction is in progress");
    CURRENT.store(WORKER_XID.into_inner(), Ordering::Relaxed);
}

/// A worker that commits the leader's transaction would write its commit
/// record: an ERROR here.
#[no_mangle]
pub extern "C-unwind" fn CommitTransactionCommand() {
    // SAFETY: the variable's storage (mod.rs): set in a worker's process.
    let worker = !unsafe { pg_sys::MyBgworkerEntry }.is_null();
    if worker && current() == Some(XID) {
        super::elog::throw(
            pgrx::PgSqlErrorCode::ERRCODE_INTERNAL_ERROR,
            format!(
                "pg_mock: a worker commits the leader's transaction {}",
                XID.into_inner()
            ),
        );
    }
    end_transaction();
}

#[no_mangle]
pub extern "C-unwind" fn AbortOutOfAnyTransaction() {
    end_transaction();
}

#[no_mangle]
pub extern "C-unwind" fn EstimateTransactionStateSpace() -> pg_sys::Size {
    size_of::<u32>()
}

#[no_mangle]
pub unsafe extern "C-unwind" fn SerializeTransactionState(
    maxsize: pg_sys::Size,
    start_address: *mut c_char,
) {
    assert!(maxsize >= size_of::<u32>());
    let xid = CURRENT.load(Ordering::Relaxed);
    unsafe { start_address.cast::<u32>().write_unaligned(xid) };
}

/// xact.c asserts that the process has no transaction yet.
#[no_mangle]
pub unsafe extern "C-unwind" fn StartParallelWorkerTransaction(tstatespace: *mut c_char) {
    assert_eq!(current(), None, "pg_mock: a transaction is in progress");
    let xid = unsafe { tstatespace.cast::<u32>().read_unaligned() };
    CURRENT.store(xid, Ordering::Relaxed);
}

#[no_mangle]
pub extern "C-unwind" fn EstimateComboCIDStateSpace() -> pg_sys::Size {
    size_of::<u32>() + COMBO_CIDS.lock().unwrap().len() * size_of::<(u32, u32)>()
}

#[no_mangle]
pub unsafe extern "C-unwind" fn SerializeComboCIDState(
    maxsize: pg_sys::Size,
    start_address: *mut c_char,
) {
    let combos = COMBO_CIDS.lock().unwrap().clone();
    if maxsize < size_of::<u32>() + combos.len() * size_of::<(u32, u32)>() {
        super::elog::throw(
            pgrx::PgSqlErrorCode::ERRCODE_INTERNAL_ERROR,
            "not enough space to serialize ComboCID state".into(),
        );
    }
    let p = start_address.cast::<u32>();
    unsafe {
        p.write_unaligned(combos.len() as u32);
        for (i, (cmin, cmax)) in combos.iter().enumerate() {
            p.add(1 + 2 * i).write_unaligned(*cmin);
            p.add(2 + 2 * i).write_unaligned(*cmax);
        }
    }
}

/// combocid.c asserts that the process has no combo command IDs yet.
#[no_mangle]
pub unsafe extern "C-unwind" fn RestoreComboCIDState(combo_cid_state: *mut c_char) {
    let mut combos = COMBO_CIDS.lock().unwrap();
    assert!(
        combos.is_empty(),
        "pg_mock: the process has combo command IDs"
    );
    let p = combo_cid_state.cast::<u32>();
    unsafe {
        for i in 0..p.read_unaligned() as usize {
            combos.push((
                p.add(1 + 2 * i).read_unaligned(),
                p.add(2 + 2 * i).read_unaligned(),
            ));
        }
    }
}

#[no_mangle]
pub extern "C-unwind" fn AtEOXact_ComboCid() {
    COMBO_CIDS.lock().unwrap().clear();
}

#[no_mangle]
pub extern "C-unwind" fn GetCurrentTransactionId() -> pg_sys::TransactionId {
    XID
}

#[no_mangle]
pub extern "C-unwind" fn GetCurrentCommandId(_used: bool) -> pg_sys::CommandId {
    pg_sys::FirstCommandId
}
