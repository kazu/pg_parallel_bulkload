//! The backend's transaction, session and snapshot state: what a lock-group
//! worker copies from its leader and installs in itself.

use pgrx::pg_sys;

pub use pg_sys::{CommandId, Oid, TimestampTz, TransactionId};

/// A snapshot PostgreSQL owns.
#[derive(Clone, Copy)]
pub struct Snapshot(pg_sys::Snapshot);

/// A PGPROC's address in shared memory (the same in every process), as a number.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct ProcAddr(usize);

impl ProcAddr {
    /// Restore a PGPROC address saved in shared memory by `my_proc().raw()`.
    ///
    /// # Safety
    /// `raw` must be a live PGPROC address from this PostgreSQL cluster.
    pub(crate) unsafe fn from_usize(raw: usize) -> ProcAddr {
        ProcAddr(raw)
    }

    pub(crate) fn raw(self) -> usize {
        self.0
    }
}

pub fn my_proc() -> ProcAddr {
    // SAFETY: a global the backend always has set.
    ProcAddr(unsafe { pg_sys::MyProc } as usize)
}

pub fn my_pid() -> i32 {
    // SAFETY: a global.
    unsafe { pg_sys::MyProcPid }
}

pub fn my_database_id() -> Oid {
    // SAFETY: a global.
    unsafe { pg_sys::MyDatabaseId }
}

pub fn authenticated_user_id() -> Oid {
    // SAFETY: plain call inside a connected backend.
    unsafe { pg_sys::GetAuthenticatedUserId() }
}

pub fn session_user_id() -> Oid {
    // SAFETY: as above.
    unsafe { pg_sys::GetSessionUserId() }
}

pub fn session_user_is_superuser() -> bool {
    // SAFETY: as above.
    unsafe { pg_sys::GetSessionUserIsSuperuser() }
}

pub fn current_role_id() -> Oid {
    // SAFETY: as above.
    unsafe { pg_sys::GetCurrentRoleId() }
}

pub fn current_role_is_superuser() -> bool {
    // SAFETY: a global.
    unsafe { pg_sys::current_role_is_superuser }
}

pub fn user_id() -> Oid {
    // SAFETY: plain call.
    unsafe { pg_sys::GetUserId() }
}

/// `GetUserIdAndSecContext`.
pub fn user_id_and_sec_context() -> (Oid, i32) {
    let mut uid = Oid::INVALID;
    let mut ctx = 0;
    // SAFETY: both out-pointers are to locals.
    unsafe { pg_sys::GetUserIdAndSecContext(&mut uid, &mut ctx) };
    (uid, ctx)
}

/// `GetTempNamespaceState`: (temp namespace, temp toast namespace).
pub fn temp_namespace_state() -> (Oid, Oid) {
    let mut ns = Oid::INVALID;
    let mut toast = Oid::INVALID;
    // SAFETY: both out-pointers are to locals.
    unsafe { pg_sys::GetTempNamespaceState(&mut ns, &mut toast) };
    (ns, toast)
}

pub fn transaction_start_timestamp() -> TimestampTz {
    // SAFETY: plain call.
    unsafe { pg_sys::GetCurrentTransactionStartTimestamp() }
}

pub fn statement_start_timestamp() -> TimestampTz {
    // SAFETY: plain call.
    unsafe { pg_sys::GetCurrentStatementStartTimestamp() }
}

/// `GetCurrentTransactionId()`: assigns one if the transaction has none yet.
pub fn current_xid() -> TransactionId {
    // SAFETY: plain call inside a transaction.
    unsafe { pg_sys::GetCurrentTransactionId() }
}

/// `GetCurrentCommandId(used)`.
pub fn current_cid(used: bool) -> CommandId {
    // SAFETY: plain call inside a transaction.
    unsafe { pg_sys::GetCurrentCommandId(used) }
}

/// `IsolationUsesXactSnapshot()`.
pub fn isolation_uses_xact_snapshot() -> bool {
    // SAFETY: a global.
    unsafe { pg_sys::XactIsoLevel >= pg_sys::XACT_REPEATABLE_READ as i32 }
}

pub fn active_snapshot() -> Snapshot {
    // SAFETY: plain call; a query always has an active snapshot.
    Snapshot(unsafe { pg_sys::GetActiveSnapshot() })
}

pub fn transaction_snapshot() -> Snapshot {
    // SAFETY: plain call inside a transaction.
    Snapshot(unsafe { pg_sys::GetTransactionSnapshot() })
}

impl Snapshot {
    pub fn xmin(self) -> TransactionId {
        // SAFETY: a snapshot PostgreSQL handed out and still holds.
        unsafe { (*self.0).xmin }
    }

    /// `EstimateSnapshotSpace`.
    pub fn serialized_size(self) -> usize {
        // SAFETY: as above.
        unsafe { pg_sys::EstimateSnapshotSpace(self.0) }
    }

    /// `SerializeSnapshot` into `space` (at least `serialized_size` bytes).
    pub fn serialize(self, space: &mut [u8]) {
        assert!(space.len() >= self.serialized_size());
        // SAFETY: `space` holds what EstimateSnapshotSpace asked for.
        unsafe { pg_sys::SerializeSnapshot(self.0, space.as_mut_ptr().cast()) }
    }

    /// `RestoreSnapshot` from bytes `serialize` wrote.
    pub fn restore(space: &[u8]) -> Snapshot {
        // SAFETY: the bytes are a serialized snapshot; RestoreSnapshot copies them.
        Snapshot(unsafe { pg_sys::RestoreSnapshot(space.as_ptr() as *mut i8) })
    }

    /// `RestoreTransactionSnapshot(snapshot, leader)`.
    pub fn restore_as_transaction_snapshot(self, leader: ProcAddr) {
        // SAFETY: the leader's PGPROC is in shared memory for the cluster's life.
        unsafe { pg_sys::RestoreTransactionSnapshot(self.0, leader.0 as *mut pg_sys::PGPROC) }
    }

    pub fn push_active(self) {
        // SAFETY: plain call.
        unsafe { pg_sys::PushActiveSnapshot(self.0) }
    }
}

pub fn pop_active_snapshot() {
    // SAFETY: plain call; the caller pushed one.
    unsafe { pg_sys::PopActiveSnapshot() }
}

pub fn library_state_size() -> usize {
    // SAFETY: plain call.
    unsafe { pg_sys::EstimateLibraryStateSpace() }
}

pub fn serialize_library_state(space: &mut [u8]) {
    // SAFETY: `space` is at least EstimateLibraryStateSpace() (checked by the caller's layout).
    unsafe { pg_sys::SerializeLibraryState(space.len(), space.as_mut_ptr().cast()) }
}

pub fn restore_library_state(space: &[u8]) {
    // SAFETY: bytes `serialize_library_state` wrote.
    unsafe { pg_sys::RestoreLibraryState(space.as_ptr() as *mut i8) }
}

pub fn guc_state_size() -> usize {
    // SAFETY: plain call.
    unsafe { pg_sys::EstimateGUCStateSpace() }
}

pub fn serialize_guc_state(space: &mut [u8]) {
    // SAFETY: `space` is at least EstimateGUCStateSpace().
    unsafe { pg_sys::SerializeGUCState(space.len(), space.as_mut_ptr().cast()) }
}

pub fn restore_guc_state(space: &[u8]) {
    // SAFETY: bytes `serialize_guc_state` wrote.
    unsafe { pg_sys::RestoreGUCState(space.as_ptr() as *mut std::ffi::c_void) }
}

pub fn transaction_state_size() -> usize {
    // SAFETY: plain call.
    unsafe { pg_sys::EstimateTransactionStateSpace() }
}

pub fn serialize_transaction_state(space: &mut [u8]) {
    // SAFETY: `space` is at least EstimateTransactionStateSpace().
    unsafe { pg_sys::SerializeTransactionState(space.len(), space.as_mut_ptr().cast()) }
}

/// `StartParallelWorkerTransaction`: this process's transaction becomes the
/// leader's (its transaction IDs are current here, at its command ID), so the
/// catalog rows it has not committed are visible here, as in its parallel
/// workers.  Only the leader ends that transaction: this process leaves it
/// with `leave_leader_transaction`.
pub fn start_parallel_worker_transaction(space: &[u8]) {
    // SAFETY: bytes `serialize_transaction_state` wrote; no transaction is open.
    unsafe { pg_sys::StartParallelWorkerTransaction(space.as_ptr() as *mut std::ffi::c_char) }
}

/// `AbortOutOfAnyTransaction` in the transaction `start_parallel_worker_transaction`
/// opened: like a parallel worker's, it records nothing for the leader's
/// transaction IDs.  Not `EndParallelWorkerTransaction`, whose commit reports
/// this process's WAL position through the state of a parallel context,
/// which a pool worker does not have.
pub fn leave_leader_transaction() {
    // SAFETY: plain call.
    unsafe { pg_sys::AbortOutOfAnyTransaction() }
}

pub fn combo_cid_state_size() -> usize {
    // SAFETY: plain call through pgrx's boundary.
    unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| super::raw::EstimateComboCIDStateSpace()) }
}

pub fn serialize_combo_cid_state(space: &mut [u8]) {
    let (len, ptr) = (space.len(), space.as_mut_ptr().cast());
    // SAFETY: `space` is at least EstimateComboCIDStateSpace(); through pgrx's boundary.
    unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| super::raw::SerializeComboCIDState(len, ptr)) }
}

/// `RestoreComboCIDState` in place of the ones this process has
/// (`AtEOXact_ComboCid`; none at its start): the leader's combo command IDs,
/// which its transaction's own catalog rows that it changed again carry.
pub fn restore_combo_cid_state(space: &[u8]) {
    // SAFETY: plain call through pgrx's boundary.
    unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| super::raw::AtEOXact_ComboCid()) }
    let ptr = space.as_ptr().cast_mut().cast();
    // SAFETY: bytes `serialize_combo_cid_state` wrote; through pgrx's boundary.
    unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| super::raw::RestoreComboCIDState(ptr)) }
}

pub fn invalidate_system_caches() {
    // SAFETY: plain call.
    unsafe { pg_sys::InvalidateSystemCaches() }
}

pub fn set_session_authorization(user: Oid, is_superuser: bool) {
    // SAFETY: plain call.
    unsafe { pg_sys::SetSessionAuthorization(user, is_superuser) }
}

pub fn set_current_role_id(role: Oid, is_superuser: bool) {
    // SAFETY: plain call.
    unsafe { pg_sys::SetCurrentRoleId(role, is_superuser) }
}

pub fn set_user_id_and_sec_context(user: Oid, sec_context: i32) {
    // SAFETY: plain call.
    unsafe { pg_sys::SetUserIdAndSecContext(user, sec_context) }
}

pub fn set_temp_namespace_state(ns: Oid, toast_ns: Oid) {
    // SAFETY: plain call.
    unsafe { pg_sys::SetTempNamespaceState(ns, toast_ns) }
}

/// `SetParallelStartTimestamps`, whose only setter asserts
/// `IsParallelWorker()`: pretend for the duration of the call.
pub fn set_parallel_start_timestamps(
    worker_number: i32,
    xact_ts: TimestampTz,
    stmt_ts: TimestampTz,
) {
    // SAFETY: globals of this process, restored right after.
    unsafe {
        pg_sys::ParallelWorkerNumber = worker_number;
        pg_sys::SetParallelStartTimestamps(xact_ts, stmt_ts);
        pg_sys::ParallelWorkerNumber = -1;
    }
}

/// Keep the restored snapshot for the whole transaction.
pub fn set_repeatable_read() {
    // SAFETY: a global of this process.
    unsafe { pg_sys::XactIsoLevel = pg_sys::XACT_REPEATABLE_READ as i32 }
}

/// SQL writes would go into the leader's transaction, unknown to its command
/// counter and combo command IDs: stop them.
pub fn set_read_only() {
    // SAFETY: a global of this process.
    unsafe { pg_sys::XactReadOnly = true }
}

pub fn is_read_only() -> bool {
    // SAFETY: a global.
    unsafe { pg_sys::XactReadOnly }
}

pub fn start_transaction_command() {
    // SAFETY: plain call.
    unsafe { pg_sys::StartTransactionCommand() }
}

pub fn commit_transaction_command() {
    // SAFETY: plain call.
    unsafe { pg_sys::CommitTransactionCommand() }
}

/// `GetConfigOption(name, false, false)`.
pub fn config_option(name: &std::ffi::CStr) -> String {
    // SAFETY: a NUL-terminated name; the result is a C string PostgreSQL owns.
    unsafe {
        let p = pg_sys::GetConfigOption(name.as_ptr(), false, false);
        if p.is_null() {
            String::new()
        } else {
            std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

pub fn enter_parallel_mode() {
    // SAFETY: plain call.
    unsafe { pg_sys::EnterParallelMode() }
}

pub fn exit_parallel_mode() {
    // SAFETY: plain call.
    unsafe { pg_sys::ExitParallelMode() }
}

/// `nextval_internal(sequence, check_permissions)`.
pub fn nextval(sequence: Oid, check_permissions: bool) -> i64 {
    // SAFETY: plain call.
    unsafe { pg_sys::nextval_internal(sequence, check_permissions) }
}
