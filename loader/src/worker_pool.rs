//! Background workers that run under the leader backend's lock group and see
//! the leader's snapshot, GUCs, roles and transaction timestamp, and execute
//! in the leader's transaction, which they never commit.  They never enter
//! parallel mode, so the leader keeps the right to assign command IDs, call
//! nextval() and run data-modifying SQL while the workers are alive.
//!
//! Contract:
//!  - `Pool::create` allocates the shared segment and copies the leader's
//!    state into it; the caller fills its extra area through `Pool::extra`
//!    before `Pool::launch` registers the workers.  `launch` registers as
//!    many as max_worker_processes has room for (an ERROR when fewer than the
//!    caller needs) and returns how many; the caller sets what depends on
//!    that count, then
//!    `Pool::start` lets them call the entry point and returns after every
//!    one has restored the leader's state.  The leader's transaction ID is
//!    assigned in `create` if necessary.
//!  - The entry point runs inside the leader's transaction, at the command ID
//!    and with the combo command IDs it had in `Pool::create`.  The active
//!    snapshot is the leader's active snapshot; in REPEATABLE READ or above
//!    the leader's transaction snapshot is installed as well, in READ
//!    COMMITTED the active snapshot serves as both.  The transaction is marked
//!    read-only, which stops SQL writes.  Direct heap writes are not stopped:
//!    they carry the leader's transaction ID and commit or roll back with the
//!    leader's transaction.
//!  - `Pool::wait_done` raises the error of the lowest-numbered failed worker
//!    as an ERROR in the leader, with the worker's SQLSTATE.
//!  - `Pool::stop` terminates whatever is still running, waits for the
//!    processes to exit and releases the shared memory.  The same happens when
//!    the leader's transaction aborts.

use std::ffi::CStr;
use std::mem::size_of;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use pgrx::{PgSqlErrorCode, PgTryBuilder};
use ppbl_ring::pool::{register_prefix, StartGate};

use crate::pg::bgworker::{self, Toc, TocEstimator, WorkerContext};
use crate::pg::dsm::Segment;
use crate::pg::error;
use crate::pg::latch::{self, LatchAddr};
use crate::pg::memory::Context;
use crate::pg::xact::{self, CommandId, Oid, ProcAddr, Snapshot, TimestampTz, TransactionId};
use crate::shm::{self, Pod};

/// Installed name of this module; the workers load it by this name.
pub const LIBRARY: &str = "ppbl";

const MAGIC: u64 = 0x5042_4c57; // "PBLW"

const KEY_HEADER: u64 = 0;
const KEY_STATUS: u64 = 1;
const KEY_LIBRARY: u64 = 2;
const KEY_GUC: u64 = 3;
const KEY_XACT_SNAPSHOT: u64 = 4; // only when the leader keeps one
const KEY_ACTIVE_SNAPSHOT: u64 = 5;
const KEY_EXTRA: u64 = 6; // only when the caller asked for one
const KEY_TRANSACTION: u64 = 7;
const KEY_COMBO_CID: u64 = 8;
const NKEYS: usize = 9;

const ERROR_LEN: usize = 1024;

const READY: u32 = 1;
const DONE: u32 = 2;
const FAILED: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    leader_pgproc: ProcAddr,
    leader_pid: i32,
    database_id: Oid,
    authenticated_user_id: Oid,
    session_user_id: Oid,
    outer_user_id: Oid,
    current_user_id: Oid,
    sec_context: i32,
    session_user_is_superuser: bool,
    role_is_superuser: bool,
    temp_namespace_id: Oid,
    temp_toast_namespace_id: Oid,
    xact_ts: TimestampTz,
    stmt_ts: TimestampTz,
    xid: TransactionId,
    cid: CommandId,
    nworkers: i32,
    extra_size: usize,
    /// entry point of the workers, NUL-terminated
    library: [u8; bgworker::MAXLEN],
    function: [u8; bgworker::MAXLEN],
}

// SAFETY: repr(C), every field valid when zero, written by the leader before
// the workers start.
unsafe impl Pod for Header {}

#[repr(C)]
struct Status {
    state: AtomicU32,
    sqlerrcode: AtomicI32,
    /// NUL-terminated; written by the worker before it swaps `state` to FAILED
    error: [u8; ERROR_LEN],
    /// empty: none
    detail: [u8; ERROR_LEN],
    /// opened by `start`: the worker may call the entry point
    gate: StartGate,
}

// SAFETY: repr(C), zero is STARTING with empty texts and a closed gate; the
// texts are written by one worker before a release of `state` and read after
// its acquire.
unsafe impl Pod for Status {}

/// The handles of the workers registered so far: terminated and reaped when
/// the segment is detached, however that happens; then what waits for them
/// to be gone (`Pool::after_stop`).
struct Registered {
    handles: Vec<bgworker::Handle>,
    after_stop: Vec<Box<dyn FnOnce()>>,
}

fn terminate_all(reg: &mut Registered) {
    for h in &reg.handles {
        bgworker::terminate(*h);
    }
    for h in &reg.handles {
        bgworker::wait_for_shutdown(*h);
    }
    for f in reg.after_stop.drain(..) {
        f();
    }
}

pub struct Pool {
    seg: Segment,
    toc: Toc,
    nworkers: usize,
    extra_size: usize,
    /// owned by the detach callback (see `Segment::on_detach`): not touched
    /// once the segment may have been detached
    registered: &'static mut Registered,
}

fn cstr_of(buf: &[u8]) -> &CStr {
    CStr::from_bytes_until_nul(buf).expect("a NUL-terminated name")
}

fn write_name(dst: &mut [u8], name: &str) {
    dst[..name.len()].copy_from_slice(name.as_bytes());
    dst[name.len()] = 0;
}

impl Pool {
    /// Allocate the segment, copy the leader's state into it and register the
    /// detach callback that stops the workers.  Nothing runs yet.
    pub fn create(nworkers: usize, library: &str, function: &str, extra_size: usize) -> Pool {
        if library.len() >= bgworker::MAXLEN || function.len() >= bgworker::MAXLEN {
            error::internal("load worker entry point name is too long");
        }
        // In READ COMMITTED the leader takes a fresh transaction snapshot per
        // statement, so the active snapshot is the only one the workers may
        // use; otherwise they need the transaction snapshot as well.
        let active_snapshot = xact::active_snapshot();
        let xact_snapshot = xact::isolation_uses_xact_snapshot().then(xact::transaction_snapshot);
        let library_len = xact::library_state_size();
        let guc_len = xact::guc_state_size();
        // the XID first: assigning it later would grow the transaction state
        // past the size estimated here
        xact::current_xid();
        let transaction_len = xact::transaction_state_size();
        let combo_cid_len = xact::combo_cid_state_size();
        let active_snapshot_len = active_snapshot.serialized_size();

        let mut estimator = TocEstimator::default();
        estimator.chunk(size_of::<Header>());
        estimator.chunk(bgworker::mul_size(nworkers, size_of::<Status>()));
        estimator.chunk(library_len);
        estimator.chunk(guc_len);
        estimator.chunk(transaction_len);
        estimator.chunk(combo_cid_len);
        if let Some(s) = xact_snapshot {
            estimator.chunk(s.serialized_size());
        }
        estimator.chunk(active_snapshot_len);
        if extra_size > 0 {
            estimator.chunk(extra_size);
        }
        estimator.keys(NKEYS);

        // workers join our lock group, so they can open relations we hold
        bgworker::become_lock_group_leader();

        let mut seg = Segment::create(estimator.size());
        let mut toc = Toc::create(MAGIC, &mut seg);

        let (current_user_id, sec_context) = xact::user_id_and_sec_context();
        let (temp_namespace_id, temp_toast_namespace_id) = xact::temp_namespace_state();
        let header = shm::zeroed::<Header>(toc.allocate(KEY_HEADER, size_of::<Header>()));
        header.leader_pgproc = xact::my_proc();
        header.leader_pid = xact::my_pid();
        header.database_id = xact::my_database_id();
        header.authenticated_user_id = xact::authenticated_user_id();
        header.session_user_id = xact::session_user_id();
        header.session_user_is_superuser = xact::session_user_is_superuser();
        header.outer_user_id = xact::current_role_id();
        header.role_is_superuser = xact::current_role_is_superuser();
        header.current_user_id = current_user_id;
        header.sec_context = sec_context;
        header.temp_namespace_id = temp_namespace_id;
        header.temp_toast_namespace_id = temp_toast_namespace_id;
        header.xact_ts = xact::transaction_start_timestamp();
        header.stmt_ts = xact::statement_start_timestamp();
        header.xid = xact::current_xid();
        header.cid = xact::current_cid(true);
        header.nworkers = nworkers as i32;
        header.extra_size = extra_size;
        write_name(&mut header.library, library);
        write_name(&mut header.function, function);

        // zero: every worker STARTING
        shm::zeroed_slice::<Status>(
            toc.allocate(
                KEY_STATUS,
                bgworker::mul_size(nworkers, size_of::<Status>()),
            ),
            nworkers,
        );
        xact::serialize_library_state(toc.allocate(KEY_LIBRARY, library_len));
        xact::serialize_guc_state(toc.allocate(KEY_GUC, guc_len));
        xact::serialize_transaction_state(toc.allocate(KEY_TRANSACTION, transaction_len));
        xact::serialize_combo_cid_state(toc.allocate(KEY_COMBO_CID, combo_cid_len));
        if let Some(s) = xact_snapshot {
            s.serialize(toc.allocate(KEY_XACT_SNAPSHOT, s.serialized_size()));
        }
        active_snapshot.serialize(toc.allocate(KEY_ACTIVE_SNAPSHOT, active_snapshot_len));
        if extra_size > 0 {
            toc.allocate(KEY_EXTRA, extra_size); // zeroed
        }

        // `stop` and the transaction abort both end up here
        let registered = seg.on_detach(
            Registered {
                handles: Vec::new(),
                after_stop: Vec::new(),
            },
            terminate_all,
        );

        Pool {
            seg,
            toc,
            nworkers,
            extra_size,
            registered,
        }
    }

    /// Run `f` once the workers are stopped and reaped: when the segment is
    /// detached, by `stop`, a transaction's abort or a FATAL's exit.
    pub fn after_stop(&mut self, f: impl FnOnce() + 'static) {
        self.registered.after_stop.push(Box::new(f));
    }

    /// The caller-owned shared area (empty when none was asked for), to write.
    pub fn extra_mut(&mut self) -> &mut [u8] {
        match self.toc.lookup_mut(KEY_EXTRA) {
            Some(bytes) => &mut bytes[..self.extra_size],
            None => &mut [],
        }
    }

    /// The caller-owned shared area, as the workers see it.
    pub fn extra(&mut self) -> shm::Region {
        match self.toc.lookup_mut(KEY_EXTRA) {
            Some(bytes) => shm::Region::from_slice(&mut bytes[..self.extra_size]),
            None => shm::Region::from_slice(&mut []),
        }
    }

    pub fn segment(&self) -> &Segment {
        &self.seg
    }

    pub fn nworkers(&self) -> usize {
        self.nworkers
    }

    /// How many workers are DONE; a failed or vanished worker is raised.
    pub fn check(&self) -> usize {
        self.count(DONE)
    }

    fn status(&self) -> &[Status] {
        shm::view_slice::<Status>(
            self.toc
                .lookup(KEY_STATUS)
                .expect("the pool's status array"),
            self.nworkers,
        )
    }

    /// Register the workers, as many as max_worker_processes has room for up
    /// to `nworkers` (workers 0..k), and return how many: they restore the
    /// leader's state and wait for `start`.  Worker i finds `args(i)`, at
    /// most the bytes of bgw_extra past its number, with `my_args`.  An
    /// ERROR when fewer than `least` can be.
    pub fn launch(&mut self, least: usize, args: impl Fn(usize) -> Vec<u8>) -> usize {
        if !self.registered.handles.is_empty() {
            error::internal("load workers are already running");
        }
        let handle = self.seg.handle();
        let pid = xact::my_pid();
        let registered = {
            // handles must live as long as the pool (the detach callback at abort reads them)
            let _top = Context::top_transaction().switch_to();
            // each handle kept once registered: an ERROR in a later one stops it too
            let handles = &mut self.registered.handles;
            register_prefix(self.nworkers, |i| {
                bgworker::register(
                    LIBRARY,
                    "LoadWorkerMain",
                    &format!("pg_parallel_bulkload worker {i} for PID {pid}"),
                    "pg_parallel_bulkload worker",
                    handle,
                    &[&(i as i32).to_ne_bytes()[..], &args(i)[..]].concat(),
                    pid,
                )
                .map(|h| handles.push(h))
                .is_some()
            })
        };
        if registered < least {
            error::raise_with_hint(
                PgSqlErrorCode::ERRCODE_INSUFFICIENT_RESOURCES,
                "could not register background process",
                "You may need to increase \"max_worker_processes\".",
            );
        }
        registered
    }

    /// Let the registered workers call the entry point; returns once all are
    /// READY.
    pub fn start(&self) {
        for status in &self.status()[..self.registered.handles.len()] {
            status
                .gate
                .open(|l| latch::set(LatchAddr::from_usize(l as usize)));
        }
        self.wait_for(READY);
    }

    /// Wait until every worker is DONE; a failed worker is raised here.
    pub fn wait_done(&self) {
        self.wait_for(DONE);
    }

    /// Observe one worker without reporting a later worker's failure first.
    pub fn worker_failed_or_exited(&self, worker: usize) -> bool {
        let handle = self.registered.handles[worker];
        let status = &self.status()[worker];
        match status.state.load(Ordering::Acquire) {
            FAILED => true,
            DONE => false,
            _ => bgworker::is_stopped(handle),
        }
    }

    /// Fall back to the status text if a failed worker sent no error message.
    pub fn report_worker_failure(&self, worker: usize) -> ! {
        let status = &self.status()[worker];
        if status.state.load(Ordering::Acquire) == FAILED {
            report_failure(status)
        }
        error::internal(format!("load worker {worker} exited unexpectedly"))
    }

    /// Terminate what still runs, wait for the processes, release the memory.
    pub fn stop(self) {
        // the detach callback terminates the workers and waits for them
        self.seg.detach();
    }

    fn wait_for(&self, target: u32) {
        while self.count(target) < self.registered.handles.len() {
            latch::wait_mine(None);
        }
    }

    /// How many workers have reached `target`.  A worker that failed or
    /// exited early turns into an ERROR here.
    fn count(&self, target: u32) -> usize {
        let status = self.status();
        let mut reached = 0;
        for (i, handle) in self.registered.handles.iter().enumerate() {
            let state = status[i].state.load(Ordering::Acquire);
            if state == FAILED {
                report_failure(&status[i]);
            }
            if state >= target {
                reached += 1;
                continue;
            }
            if bgworker::is_stopped(*handle) {
                // it may have recorded its error just before exiting
                if status[i].state.load(Ordering::Acquire) == FAILED {
                    report_failure(&status[i]);
                }
                error::internal(format!("load worker {i} exited unexpectedly"));
            }
        }
        reached
    }
}

fn report_failure(status: &Status) -> ! {
    let code = status.sqlerrcode.load(Ordering::Relaxed);
    let code = if code != 0 {
        PgSqlErrorCode::from(code)
    } else {
        PgSqlErrorCode::ERRCODE_INTERNAL_ERROR
    };
    let message = cstr_of(&status.error).to_string_lossy();
    let detail = cstr_of(&status.detail).to_string_lossy();
    if detail.is_empty() {
        error::raise(code, message)
    } else {
        error::raise_with_detail(code, message, detail)
    }
}

/// Publish a state: a full barrier so the error text and the extra area are
/// visible before it, then the leader's latch.
fn set_state(status: &Status, leader_latch: LatchAddr, state: u32) {
    status.state.swap(state, Ordering::AcqRel);
    latch::set(leader_latch);
}

/// What a worker records about the error that ended it.
struct Failure {
    sqlerrcode: i32,
    message: String,
    detail: String,
}

fn copy_text(dst: &mut [u8], text: &str) {
    // strlcpy: as much as fits, NUL-terminated
    let n = text.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&text.as_bytes()[..n]);
    dst[n] = 0;
}

/// Worker: what `launch`'s `args` gave it, zeros past them.
pub fn my_args() -> Vec<u8> {
    bgworker::my_extra()[4..].to_vec()
}

/// Background worker entry point: `LoadWorkerMain(main_arg)`, the segment's handle.
pub fn worker_main(handle: u32) {
    bgworker::die_on_sigterm_and_unblock_signals();
    let extra = bgworker::my_extra();
    let worker_number = i32::from_ne_bytes([extra[0], extra[1], extra[2], extra[3]]);

    let seg = Segment::attach(handle).unwrap_or_else(|| {
        error::raise(
            PgSqlErrorCode::ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
            "could not map dynamic shared memory segment",
        )
    });
    crate::pg::dsm::detach_at_exit(&seg);
    let mut toc = Toc::attach(MAGIC, &seg).unwrap_or_else(|| {
        error::raise(
            PgSqlErrorCode::ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
            "invalid magic number in dynamic shared memory segment",
        )
    });
    let header: Header = *shm::view::<Header>(toc.lookup(KEY_HEADER).expect("the pool's header"));
    let nworkers = header.nworkers as usize;
    let leader_latch = LatchAddr::of_proc(header.leader_pgproc);
    fn status_of(toc: &Toc, nworkers: usize, worker_number: i32) -> &Status {
        &shm::view_slice::<Status>(toc.lookup(KEY_STATUS).expect("status"), nworkers)
            [worker_number as usize]
    }

    let outcome: Result<(), Failure> = PgTryBuilder::new(AssertUnwindSafe(|| {
        if !bgworker::become_lock_group_member(header.leader_pgproc, header.leader_pid) {
            error::raise(
                PgSqlErrorCode::ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!(
                    "could not join the lock group of leader PID {}",
                    header.leader_pid
                ),
            );
        }
        bgworker::set_temp_relation_owner(header.leader_pgproc);
        bgworker::initialize_connection_by_oid(header.database_id, header.authenticated_user_id);

        // load the same libraries as the leader before touching its state
        xact::start_transaction_command();
        xact::restore_library_state(toc.lookup(KEY_LIBRARY).expect("library state"));
        xact::commit_transaction_command();

        let transaction = toc.lookup(KEY_TRANSACTION).expect("transaction state");
        xact::start_parallel_worker_transaction(transaction);
        xact::restore_combo_cid_state(toc.lookup(KEY_COMBO_CID).expect("combo CID state"));
        // now() and friends must answer as in the leader
        xact::set_parallel_start_timestamps(worker_number, header.xact_ts, header.stmt_ts);
        // GUCs first: RestoreGUCState resets transaction_isolation, which the
        // check hook refuses once the transaction snapshot has been taken
        xact::restore_guc_state(toc.lookup(KEY_GUC).expect("GUC state"));
        xact::set_repeatable_read();
        xact::set_read_only();

        let active_snapshot =
            Snapshot::restore(toc.lookup(KEY_ACTIVE_SNAPSHOT).expect("active snapshot"));
        let xact_snapshot = toc
            .lookup(KEY_XACT_SNAPSHOT)
            .map(Snapshot::restore)
            .unwrap_or(active_snapshot);
        xact_snapshot.restore_as_transaction_snapshot(header.leader_pgproc);
        active_snapshot.push_active();
        xact::invalidate_system_caches();

        xact::set_session_authorization(header.session_user_id, header.session_user_is_superuser);
        xact::set_current_role_id(header.outer_user_id, header.role_is_superuser);
        xact::set_user_id_and_sec_context(header.current_user_id, header.sec_context);
        xact::set_temp_namespace_state(header.temp_namespace_id, header.temp_toast_namespace_id);

        let entry = bgworker::load_entry(cstr_of(&header.library), cstr_of(&header.function));
        let extra = match toc.lookup_mut(KEY_EXTRA) {
            Some(bytes) => &mut bytes[..header.extra_size],
            None => &mut [],
        };
        let mut ctx = WorkerContext::new(
            worker_number,
            header.nworkers,
            header.xid,
            header.cid,
            extra,
            &seg,
        );
        let status = status_of(&toc, nworkers, worker_number);
        set_state(status, leader_latch, READY);
        // the leader sets the counts of the workers that run before `start`
        status
            .gate
            .pass(latch::mine().to_usize() as u64, || latch::wait_mine(None));
        bgworker::run_entry(entry, &mut ctx);

        xact::pop_active_snapshot();
        xact::leave_leader_transaction();
        set_state(status_of(&toc, nworkers, worker_number), leader_latch, DONE);
        Ok(())
    }))
    .catch_others(|caught| Err(failure_of(&caught)))
    .catch_rust_panic(|caught| Err(failure_of(&caught)))
    .execute();

    if let Err(failure) = outcome {
        let status =
            shm::view_slice_mut::<Status>(toc.lookup_mut(KEY_STATUS).expect("status"), nworkers);
        let mine = &mut status[worker_number as usize];
        mine.sqlerrcode.store(failure.sqlerrcode, Ordering::Relaxed);
        copy_text(&mut mine.error, &failure.message);
        copy_text(&mut mine.detail, &failure.detail);
        set_state(mine, leader_latch, FAILED);
        crate::pg::diagnostics::exit_if_error_emitted();
        // the same error, re-raised: BackgroundWorkerMain exits the process
        if failure.detail.is_empty() {
            error::raise(PgSqlErrorCode::from(failure.sqlerrcode), failure.message)
        } else {
            error::raise_with_detail(
                PgSqlErrorCode::from(failure.sqlerrcode),
                failure.message,
                failure.detail,
            )
        }
    }
}

fn failure_of(caught: &pgrx::pg_sys::panic::CaughtError) -> Failure {
    use pgrx::pg_sys::panic::CaughtError;
    let report = match caught {
        CaughtError::PostgresError(r) | CaughtError::ErrorReport(r) => r,
        CaughtError::RustPanic { ereport, .. } => ereport,
    };
    Failure {
        sqlerrcode: report.sql_error_code() as i32,
        message: report.message().to_string(),
        detail: report.detail().unwrap_or("").to_string(),
    }
}
