//! Tuple transfer to a second, ordinary PostgreSQL backend.
//!
//! MULTI_PROCESS has a separate transaction.  The parent keeps its relation
//! lock while the child joins its lock group before opening the target table.

use std::cell::RefCell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::mem::size_of;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicU32, Ordering};

use pgrx::{pg_sys, PgLogLevel, PgSqlErrorCode};

use crate::pg::bgworker;
use crate::pg::dsm::Segment;
use crate::pg::error;
use crate::pg::fmgr;
use crate::pg::memory::Context;
use crate::pg::pgtry;
use crate::pg::relation::{Rel, ACCESS_SHARE_LOCK, NO_LOCK};
use crate::pg::tuple::{TupDesc, Tuple};
use crate::pg::xact::{self, ProcAddr};
use crate::shm::{self, Pod};

use super::binary_sink::BinarySink;
use super::convert::TupleChecker;
use super::writer::WriterSettings;
use super::{OnDuplicate, WriterResult};

const MAGIC: u32 = 0x5050_4251;
const QUEUE_BYTES: usize = 16 * 1024 * 1024;
const HEADER_BYTES: usize = size_of::<Header>().div_ceil(8) * 8;

#[repr(C)]
struct Header {
    magic: AtomicU32,
    receiver_ready: AtomicU32,
    leader_pid: i32,
    leader_proc: usize,
    database_id: pg_sys::Oid,
    user_id: pg_sys::Oid,
}

// SAFETY: all-zero is valid; the parent initializes all fields before the
// release-store to magic, and the child reads them after its acquire-load.
unsafe impl Pod for Header {}

fn queue_at(seg: &Segment) -> *mut pg_sys::shm_mq {
    let region = seg.region();
    assert!(region.len() >= HEADER_BYTES + QUEUE_BYTES);
    // SAFETY: the segment lives through the handle; HEADER_BYTES is aligned.
    region
        .sub(HEADER_BYTES, QUEUE_BYTES)
        .bytes_mut()
        .as_mut_ptr()
        .cast()
}

/// The parent end of a single-producer tuple queue.  The normal SQL connection
/// owns the second backend; no background worker slot is consumed.
struct QueueWriter {
    seg: Option<Segment>,
    handle: NonNull<pg_sys::shm_mq_handle>,
}

impl QueueWriter {
    fn wait_receiver(&self, conn: &Connection) {
        let header = shm::view::<Header>(
            &self.seg.as_ref().expect("open queue").data()[..size_of::<Header>()],
        );
        while header.receiver_ready.load(Ordering::Acquire) == 0 {
            if conn.consume() {
                let result = conn.result();
                conn.raise_result(
                    result,
                    "parallel writer stopped before attaching tuple queue",
                );
            }
            conn.wait_socket();
        }
    }

    fn create() -> Self {
        let mut seg = Segment::create(HEADER_BYTES + QUEUE_BYTES);
        {
            let header = shm::zeroed::<Header>(&mut seg.data_mut()[..size_of::<Header>()]);
            header.leader_pid = xact::my_pid();
            header.leader_proc = xact::my_proc().raw();
            header.database_id = xact::my_database_id();
            header.user_id = xact::user_id();
        }
        // SAFETY: this is the only writer, and the queue occupies its own
        // aligned part of the live DSM segment.
        let queue = unsafe { pg_sys::shm_mq_create(queue_at(&seg).cast(), QUEUE_BYTES) };
        unsafe { pg_sys::shm_mq_set_sender(queue, pg_sys::MyProc) };
        let handle = unsafe { pg_sys::shm_mq_attach(queue, seg.raw(), ptr::null_mut()) };
        let handle = NonNull::new(handle).expect("shm_mq_attach returned NULL");
        shm::view::<Header>(&seg.data()[..size_of::<Header>()])
            .magic
            .store(MAGIC, Ordering::Release);
        Self {
            seg: Some(seg),
            handle,
        }
    }

    fn input_name(&self) -> String {
        format!(":{}", self.seg.as_ref().expect("open queue").handle())
    }

    /// A partially sent message
    /// remains pending inside shm_mq and must be retried with the same slice.
    fn try_send(&mut self, image: &[u8]) -> SendResult {
        // PostgreSQL publishes ordinary writes after a quarter-ring rather
        // than waking the child on every tuple; EOF must be published now.
        let result = unsafe {
            pg_sys::shm_mq_send(
                self.handle.as_ptr(),
                image.len(),
                image.as_ptr().cast(),
                true,
                image.is_empty(),
            )
        };
        match result {
            pg_sys::shm_mq_result::SHM_MQ_SUCCESS => SendResult::Sent,
            pg_sys::shm_mq_result::SHM_MQ_WOULD_BLOCK => SendResult::Full,
            pg_sys::shm_mq_result::SHM_MQ_DETACHED => SendResult::Detached,
            _ => error::internal("unexpected tuple queue send result"),
        }
    }

    fn detach(&mut self) {
        if let Some(seg) = self.seg.take() {
            // SAFETY: handle was attached once by this backend and is not used
            // after detach.  The child sees detachment on an abort path.
            unsafe { pg_sys::shm_mq_detach(self.handle.as_ptr()) };
            seg.detach();
        }
    }
}

enum SendResult {
    Sent,
    Full,
    Detached,
}

impl Drop for QueueWriter {
    fn drop(&mut self) {
        self.detach();
    }
}

/// The child end.  `next_image` borrows shm_mq's buffer until the next call,
/// so TupleBuf can validate and insert a tuple without another heap copy.
pub(crate) struct QueueReader {
    seg: Option<Segment>,
    handle: Option<NonNull<pg_sys::shm_mq_handle>>,
    eof: bool,
}

impl QueueReader {
    pub(crate) fn open_child(input: &str) -> Self {
        let handle = input
            .strip_prefix(':')
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or_else(|| error::internal(format!("invalid shmem key format: {input}")));
        let seg = Segment::attach(handle)
            .unwrap_or_else(|| error::internal(format!("could not attach tuple queue: {input}")));
        if seg.data().len() < HEADER_BYTES + QUEUE_BYTES {
            error::internal("tuple queue segment is too small");
        }
        let header = shm::view::<Header>(&seg.data()[..size_of::<Header>()]);
        if header.magic.load(Ordering::Acquire) != MAGIC
            || header.database_id != xact::my_database_id()
            || header.user_id != xact::user_id()
        {
            error::internal("invalid tuple queue owner");
        }
        // SAFETY: only a live backend in this cluster could have published
        // this address.  Verify PID->PGPROC before joining its lock group.
        let leader = unsafe { pg_sys::BackendPidGetProc(header.leader_pid) };
        if leader.is_null() || leader as usize != header.leader_proc {
            error::internal("parallel writer leader is no longer running");
        }
        let leader_ptr = leader;
        let leader = unsafe { ProcAddr::from_usize(header.leader_proc) };
        if !bgworker::become_lock_group_member(leader, header.leader_pid) {
            error::raise(
                PgSqlErrorCode::ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!(
                    "could not join lock group of parallel writer leader (pid {})",
                    header.leader_pid
                ),
            );
        }
        let queue = queue_at(&seg);
        unsafe { pg_sys::shm_mq_set_receiver(queue, pg_sys::MyProc) };
        let handle = unsafe { pg_sys::shm_mq_attach(queue, seg.raw(), ptr::null_mut()) };
        let handle = NonNull::new(handle).expect("shm_mq_attach returned NULL");
        header.receiver_ready.store(1, Ordering::Release);
        unsafe { pg_sys::SetLatch(&raw mut (*leader_ptr).procLatch) };
        Self {
            seg: Some(seg),
            handle: Some(handle),
            eof: false,
        }
    }

    pub(crate) fn next_image(&mut self) -> Option<&[u8]> {
        if self.eof {
            return None;
        }
        let mut len = 0;
        let mut data: *mut c_void = ptr::null_mut();
        let handle = self.handle.expect("open tuple queue");
        let result = unsafe { pg_sys::shm_mq_receive(handle.as_ptr(), &mut len, &mut data, false) };
        match result {
            pg_sys::shm_mq_result::SHM_MQ_SUCCESS if len == 0 => {
                self.eof = true;
                None
            }
            pg_sys::shm_mq_result::SHM_MQ_SUCCESS => {
                let data =
                    NonNull::new(data.cast::<u8>()).expect("shm_mq returned NULL tuple image");
                // SAFETY: shm_mq owns these bytes until the next receive or
                // detach; the returned borrow is tied to &mut self.
                Some(unsafe { std::slice::from_raw_parts(data.as_ptr(), len) })
            }
            pg_sys::shm_mq_result::SHM_MQ_DETACHED => {
                error::internal("parallel writer disconnected before end of tuples")
            }
            _ => error::internal("unexpected tuple queue receive result"),
        }
    }

    pub(crate) fn close(&mut self) {
        if let Some(handle) = self.handle.take() {
            unsafe { pg_sys::shm_mq_detach(handle.as_ptr()) };
        }
        if let Some(seg) = self.seg.take() {
            seg.detach();
        }
    }
}

impl Drop for QueueReader {
    fn drop(&mut self) {
        self.close();
    }
}

#[repr(C)]
struct PGconn {
    _opaque: [u8; 0],
}

#[repr(C)]
struct PGresult {
    _opaque: [u8; 0],
}

#[link(name = "pq")]
#[allow(non_snake_case)] // libpq's exported C API names
unsafe extern "C" {
    fn PQconnectdbParams(
        keywords: *const *const c_char,
        values: *const *const c_char,
        expand_dbname: i32,
    ) -> *mut PGconn;
    fn PQstatus(conn: *const PGconn) -> i32;
    fn PQerrorMessage(conn: *const PGconn) -> *const c_char;
    fn PQfinish(conn: *mut PGconn);
    fn PQexec(conn: *mut PGconn, command: *const c_char) -> *mut PGresult;
    fn PQexecParams(
        conn: *mut PGconn,
        command: *const c_char,
        nparams: i32,
        types: *const u32,
        values: *const *const c_char,
        lengths: *const i32,
        formats: *const i32,
        result_format: i32,
    ) -> *mut PGresult;
    fn PQsendQueryParams(
        conn: *mut PGconn,
        command: *const c_char,
        nparams: i32,
        types: *const u32,
        values: *const *const c_char,
        lengths: *const i32,
        formats: *const i32,
        result_format: i32,
    ) -> i32;
    fn PQresultStatus(result: *const PGresult) -> i32;
    fn PQresultErrorField(result: *const PGresult, field: i32) -> *const c_char;
    fn PQclear(result: *mut PGresult);
    fn PQsocket(conn: *const PGconn) -> i32;
    fn PQconsumeInput(conn: *mut PGconn) -> i32;
    fn PQisBusy(conn: *mut PGconn) -> i32;
    fn PQgetResult(conn: *mut PGconn) -> *mut PGresult;
    fn PQntuples(result: *const PGresult) -> i32;
    fn PQnfields(result: *const PGresult) -> i32;
    fn PQgetvalue(result: *const PGresult, row: i32, column: i32) -> *const c_char;
    fn PQsetNoticeReceiver(
        conn: *mut PGconn,
        callback: Option<unsafe extern "C" fn(*mut c_void, *const PGresult)>,
        arg: *mut c_void,
    ) -> Option<unsafe extern "C" fn(*mut c_void, *const PGresult)>;
}

const CONNECTION_OK: i32 = 0;
const PGRES_COMMAND_OK: i32 = 1;
const PGRES_TUPLES_OK: i32 = 2;
const PG_DIAG_SQLSTATE: i32 = b'C' as i32;
const PG_DIAG_MESSAGE_PRIMARY: i32 = b'M' as i32;
const PG_DIAG_SEVERITY: i32 = b'S' as i32;
const PG_DIAG_MESSAGE_DETAIL: i32 = b'D' as i32;

fn cstring(value: &str) -> CString {
    CString::new(value).unwrap_or_else(|_| {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "NUL byte in parallel writer option",
        )
    })
}

unsafe fn string_at(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: libpq and PostgreSQL return NUL-terminated strings.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

struct Notice {
    severity: String,
    state: String,
    message: String,
    detail: String,
}

unsafe extern "C" fn relay_notice(arg: *mut c_void, result: *const PGresult) {
    // Only copy libpq-owned fields here.  PostgreSQL's ereport (including a
    // non-ERROR report) must run after returning from libpq's C callback.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let notice = Notice {
            severity: unsafe { string_at(PQresultErrorField(result, PG_DIAG_SEVERITY)) },
            state: unsafe { string_at(PQresultErrorField(result, PG_DIAG_SQLSTATE)) },
            message: unsafe { string_at(PQresultErrorField(result, PG_DIAG_MESSAGE_PRIMARY)) },
            detail: unsafe { string_at(PQresultErrorField(result, PG_DIAG_MESSAGE_DETAIL)) },
        };
        let notices = unsafe { &*(arg.cast::<RefCell<Vec<Notice>>>()) };
        notices.borrow_mut().push(notice);
    }));
}

fn setting(name: &CStr) -> String {
    // SAFETY: GUC value is copied before changing any backend configuration.
    unsafe { string_at(pg_sys::GetConfigOption(name.as_ptr(), false, false)) }
}

struct Connection(NonNull<PGconn>, bool, Box<RefCell<Vec<Notice>>>);

impl Connection {
    fn error_message(&self) -> String {
        unsafe { string_at(PQerrorMessage(self.0.as_ptr())) }
    }

    fn raise_result(&self, result: *mut PGresult, fallback: &str) -> ! {
        let state = unsafe { string_at(PQresultErrorField(result, PG_DIAG_SQLSTATE)) };
        let message = unsafe { string_at(PQresultErrorField(result, PG_DIAG_MESSAGE_PRIMARY)) };
        let detail = unsafe { string_at(PQresultErrorField(result, PG_DIAG_MESSAGE_DETAIL)) };
        unsafe { PQclear(result) };
        if state.len() == 5 && !message.is_empty() {
            error::raise_sqlstate_detail(
                &state,
                &message,
                (!detail.is_empty()).then_some(detail.as_str()),
            )
        }
        error::raise(
            PgSqlErrorCode::ERRCODE_SQLCLIENT_UNABLE_TO_ESTABLISH_SQLCONNECTION,
            format!("{fallback}: {}", self.error_message()),
        )
    }

    fn connect() -> Self {
        let host = std::env::var("PGHOST").ok().unwrap_or_else(|| {
            let configured = unsafe { string_at(pg_sys::Unix_socket_directories) };
            let first = configured.split(',').next().unwrap_or("");
            if first.is_empty() {
                pg_sys::DEFAULT_PGSOCKET_DIR.to_string_lossy().into_owned()
            } else {
                first.to_owned()
            }
        });
        let port = setting(c"port");
        let database = fmgr::current_database_name();
        let user = unsafe { string_at(pg_sys::GetUserNameFromId(xact::user_id(), false)) };
        // The original connector sets this before opening libpq, so the
        // second backend starts in the database encoding without a SET query.
        let encoding = unsafe { string_at(pg_sys::GetDatabaseEncodingName()) };
        std::env::set_var("PGCLIENTENCODING", encoding);
        let keys = ["host", "port", "dbname", "user", "hostaddr"];
        let values = [host, port, database, user, String::new()];
        let keys = keys.map(cstring);
        let values = values.each_ref().map(|v| cstring(v));
        // Keep both CString arrays alive until PQconnectdbParams returns.
        let mut key_ptrs = keys.each_ref().map(|v| v.as_ptr()).to_vec();
        let mut value_ptrs = values.each_ref().map(|v| v.as_ptr()).to_vec();
        key_ptrs.push(ptr::null());
        value_ptrs.push(ptr::null());
        let raw = unsafe { PQconnectdbParams(key_ptrs.as_ptr(), value_ptrs.as_ptr(), 0) };
        let raw =
            NonNull::new(raw).unwrap_or_else(|| error::internal("PQconnectdbParams returned NULL"));
        let conn = Self(raw, false, Box::new(RefCell::new(Vec::new())));
        if unsafe { PQstatus(conn.0.as_ptr()) } != CONNECTION_OK {
            error::raise(
                PgSqlErrorCode::ERRCODE_SQLCLIENT_UNABLE_TO_ESTABLISH_SQLCONNECTION,
                format!(
                    "could not establish connection to parallel writer: {}",
                    conn.error_message()
                ),
            );
        }
        conn.set_config("DateStyle", &setting(c"DateStyle"));
        conn.set_config("TimeZone", &setting(c"TimeZone"));
        let notices = (&*conn.2) as *const RefCell<Vec<Notice>> as *mut c_void;
        unsafe { PQsetNoticeReceiver(conn.0.as_ptr(), Some(relay_notice), notices) };
        conn
    }

    fn drain_notices(&self) {
        let notices = std::mem::take(&mut *self.2.borrow_mut());
        for notice in notices {
            let level = match notice.severity.as_bytes().first().copied() {
                Some(b'D') => PgLogLevel::DEBUG2,
                Some(b'L') => PgLogLevel::LOG,
                Some(b'I') => PgLogLevel::INFO,
                Some(b'N') => PgLogLevel::NOTICE,
                Some(b'E' | b'F') => continue,
                _ => PgLogLevel::WARNING,
            };
            error::report_sqlstate(
                level,
                &notice.state,
                &notice.message,
                (!notice.detail.is_empty()).then_some(notice.detail.as_str()),
            );
        }
    }

    fn set_config(&self, name: &str, value: &str) {
        let params = [cstring(name), cstring(value)];
        let ptrs = params.each_ref().map(|v| v.as_ptr());
        let result = unsafe {
            PQexecParams(
                self.0.as_ptr(),
                c"SELECT set_config($1, $2, false)".as_ptr(),
                2,
                ptr::null(),
                ptrs.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
            )
        };
        self.check_status(
            result,
            PGRES_TUPLES_OK,
            "could not set child session option",
        );
    }

    fn exec(&self, sql: &CStr) {
        let result = unsafe { PQexec(self.0.as_ptr(), sql.as_ptr()) };
        self.drain_notices();
        self.check_status(result, PGRES_COMMAND_OK, "parallel writer command failed");
    }

    fn check_status(&self, result: *mut PGresult, expected: i32, context: &str) {
        if result.is_null() {
            error::raise(
                PgSqlErrorCode::ERRCODE_CONNECTION_FAILURE,
                format!("{context}: {}", self.error_message()),
            );
        }
        if unsafe { PQresultStatus(result) } != expected {
            self.raise_result(result, context);
        }
        unsafe { PQclear(result) };
    }

    fn send_query(&self, sql: &CStr, params: &[CString]) {
        let values: Vec<*const c_char> = params.iter().map(|p| p.as_ptr()).collect();
        let sent = unsafe {
            PQsendQueryParams(
                self.0.as_ptr(),
                sql.as_ptr(),
                params.len() as i32,
                ptr::null(),
                values.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
            )
        };
        self.drain_notices();
        if sent != 1 {
            error::raise(
                PgSqlErrorCode::ERRCODE_CONNECTION_FAILURE,
                format!(
                    "could not send parallel writer query: {}",
                    self.error_message()
                ),
            );
        }
    }

    fn consume(&self) -> bool {
        let consumed = unsafe { PQconsumeInput(self.0.as_ptr()) };
        self.drain_notices();
        if consumed != 1 {
            error::raise(
                PgSqlErrorCode::ERRCODE_CONNECTION_FAILURE,
                format!(
                    "parallel writer connection failed: {}",
                    self.error_message()
                ),
            );
        }
        unsafe { PQisBusy(self.0.as_ptr()) == 0 }
    }

    fn wait_socket(&self) {
        let socket = unsafe { PQsocket(self.0.as_ptr()) };
        if socket < 0 {
            error::internal(format!(
                "parallel writer socket unavailable: {}",
                self.error_message()
            ));
        }
        // The child wakes MyLatch as it drains shm_mq, while libpq's socket
        // becomes readable on a result or connection failure.  Waiting on
        // both avoids a fixed sleep for each full 16 MiB queue.
        unsafe {
            pg_sys::WaitLatchOrSocket(
                pg_sys::MyLatch,
                (pg_sys::WL_LATCH_SET | pg_sys::WL_SOCKET_READABLE | pg_sys::WL_EXIT_ON_PM_DEATH)
                    as i32,
                socket,
                -1,
                pg_sys::WaitEventIPC::WAIT_EVENT_MESSAGE_QUEUE_SEND,
            );
            pg_sys::ResetLatch(pg_sys::MyLatch);
        }
        // SAFETY: this backend is in a PostgreSQL SQL call.
        unsafe { pg_sys::ProcessInterrupts() };
    }

    fn result(&self) -> *mut PGresult {
        while !self.consume() {
            self.wait_socket();
        }
        let result = unsafe { PQgetResult(self.0.as_ptr()) };
        self.drain_notices();
        if result.is_null() {
            error::raise(
                PgSqlErrorCode::ERRCODE_CONNECTION_FAILURE,
                "parallel writer returned no result",
            );
        }
        result
    }

    fn finish(&mut self) {
        if !self.1 {
            self.drain_notices();
            unsafe { PQfinish(self.0.as_ptr()) };
            self.1 = true;
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.finish();
    }
}

/// The old ParallelWriter's observable contract with the row loop.  The
/// settings come from the inner writer after option parsing, before its init.
pub(crate) struct ParallelWriter {
    queue: QueueWriter,
    conn: Connection,
    relation: Option<Rel>,
    checker: Option<TupleChecker>,
    desc: TupDesc,
    binary_sink: Option<BinarySink>,
    context: Option<Context>,
    finished: bool,
}

impl ParallelWriter {
    pub(crate) fn init(settings: &WriterSettings, logfile: &str) -> Self {
        if settings.relid == pg_sys::Oid::INVALID {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "MULTI_PROCESS requires a table output",
            );
        }
        // Become leader before acquiring the target's AccessShareLock.
        bgworker::become_lock_group_leader();
        let relation = Rel::open_table(settings.relid, ACCESS_SHARE_LOCK);
        let desc = relation.descr();
        let checker = TupleChecker::create_coercion(desc);
        // As old ParallelWriterInit does, acquire the result rowtype lock now
        // to prevent a function's first returned row deadlocking with child.
        let rowtype = unsafe { pg_sys::lookup_rowtype_tupdesc((*desc.raw()).tdtypeid, -1) };
        // ReleaseTupleDesc is a C macro, not exported by pg_sys.
        if unsafe { (*rowtype).tdrefcount } >= 0 {
            unsafe { pg_sys::DecrTupleDescRefCount(rowtype) };
        }
        let context = Context::create(Context::current(), c"ParallelWriter");
        let mut queue = match pgtry::try_pg(QueueWriter::create) {
            Ok(queue) => queue,
            Err(caught) => caught.rethrow(),
        };

        let name = settings
            .output_name
            .as_deref()
            .unwrap_or_else(|| error::internal("parallel writer has no output name"));
        // The child has a fresh search_path.  Resolve the already checked OID
        // to its schema so an unqualified or shadowed table cannot be chosen.
        let schema = fmgr::rel_namespace_name(settings.relid);
        let qualified_name = format!(
            "\"{}\".\"{}\"",
            schema.replace('"', "\"\""),
            name.replace('"', "\"\"")
        );
        let dup_badfile = settings
            .dup_badfile
            .as_deref()
            .unwrap_or_else(|| error::internal("parallel writer has no duplicate badfile"));
        let keep = match settings.on_duplicate {
            OnDuplicate::KeepNew => "NEW",
            OnDuplicate::KeepOld => "OLD",
        };
        let params = [
            cstring("TYPE=TUPLE"),
            cstring(&format!("INPUT={}", queue.input_name())),
            cstring(&format!("WRITER={}", settings.kind.as_str())),
            cstring(&format!("OUTPUT={qualified_name}")),
            cstring(&format!("ON_DUPLICATE_KEEP={keep}")),
            cstring(&format!("DUPLICATE_ERRORS={}", settings.max_dup_errors)),
            cstring(&format!("DUPLICATE_BADFILE={dup_badfile}")),
            cstring(&format!("LOGFILE={logfile}")),
            cstring(if settings.verbose {
                "VERBOSE=true"
            } else {
                "VERBOSE=no"
            }),
            cstring(if settings.truncate {
                "TRUNCATE=true"
            } else {
                "TRUNCATE=no"
            }),
        ];
        let mut conn = match pgtry::try_pg(Connection::connect) {
            Ok(conn) => conn,
            Err(caught) => {
                queue.detach();
                caught.rethrow();
            }
        };
        if let Err(caught) = pgtry::try_pg(|| {
            conn.exec(c"BEGIN");
            conn.send_query(
                c"SELECT * FROM ppbl.load(ARRAY[$1,$2,$3,$4,$5,$6,$7,$8,$9,$10])",
                &params,
            );
            queue.wait_receiver(&conn);
        }) {
            queue.detach();
            conn.finish();
            caught.rethrow();
        }
        Self {
            queue,
            conn,
            relation: Some(relation),
            checker: Some(checker),
            desc,
            binary_sink: None,
            context: Some(context),
            finished: false,
        }
    }

    /// The old ParallelWriterInit branch for WRITER=BINARY.
    pub(crate) fn init_binary(mut sink: BinarySink, logfile: &str, verbose: bool) -> Self {
        bgworker::become_lock_group_leader();
        if let Err(caught) = pgtry::try_pg(|| sink.init()) {
            sink.close(true);
            caught.rethrow();
        }
        let desc = sink.tuple_desc();
        let context = match pgtry::try_pg(|| Context::create(Context::current(), c"ParallelWriter"))
        {
            Ok(context) => context,
            Err(caught) => {
                sink.close(true);
                caught.rethrow();
            }
        };
        let mut queue = match pgtry::try_pg(QueueWriter::create) {
            Ok(queue) => queue,
            Err(caught) => {
                sink.close(true);
                caught.rethrow();
            }
        };
        let output = sink
            .output()
            .unwrap_or_else(|| error::internal("binary writer has no output path"));
        let mut params = vec![
            cstring("TYPE=TUPLE"),
            cstring(&format!("INPUT={}", queue.input_name())),
            cstring("WRITER=BINARY"),
            cstring(&format!("OUTPUT={output}")),
            cstring(&format!("LOGFILE={logfile}")),
            cstring(if verbose {
                "VERBOSE=true"
            } else {
                "VERBOSE=no"
            }),
        ];
        let mut previous_extent = 0;
        for field in sink.fields() {
            params.push(cstring(&format!(
                "OUT_COL={}",
                field.dump_param(previous_extent)
            )));
            previous_extent = field.extent();
        }
        let placeholders = (1..=params.len())
            .map(|i| format!("${i}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = cstring(&format!("SELECT * FROM ppbl.load(ARRAY[{placeholders}])"));
        let mut conn = match pgtry::try_pg(Connection::connect) {
            Ok(conn) => conn,
            Err(caught) => {
                sink.close(true);
                queue.detach();
                caught.rethrow();
            }
        };
        if let Err(caught) = pgtry::try_pg(|| {
            conn.exec(c"BEGIN");
            conn.send_query(&sql, &params);
            queue.wait_receiver(&conn);
        }) {
            sink.close(true);
            queue.detach();
            conn.finish();
            caught.rethrow();
        }
        Self {
            queue,
            conn,
            relation: None,
            checker: Some(TupleChecker::create_coercion(desc)),
            desc,
            binary_sink: Some(sink),
            context: Some(context),
            finished: false,
        }
    }

    pub(crate) fn relation(&self) -> &Rel {
        self.relation.as_ref().expect("open parallel relation")
    }

    pub(crate) fn binary_sink(&self) -> Option<&BinarySink> {
        self.binary_sink.as_ref()
    }

    pub(crate) fn tuple_checker(&self) -> &TupleChecker {
        self.checker.as_ref().expect("open parallel tuple checker")
    }

    pub(crate) fn tupdesc(&self) -> TupDesc {
        self.desc
    }

    pub(crate) fn context(&self) -> pg_sys::MemoryContext {
        self.context.expect("open parallel writer context").raw()
    }

    fn send(&mut self, image: &[u8]) {
        loop {
            match self.queue.try_send(image) {
                SendResult::Sent => return,
                SendResult::Full if !self.conn.consume() => self.conn.wait_socket(),
                SendResult::Full | SendResult::Detached => {
                    let result = self.conn.result();
                    self.conn
                        .raise_result(result, "parallel writer stopped before end of tuples");
                }
            }
        }
    }

    pub(crate) fn insert(&mut self, tuple: Tuple) {
        let tuple = if let Some(sink) = &mut self.binary_sink {
            sink.check_tuple(tuple)
        } else {
            tuple
        };
        self.send(tuple.image());
    }

    /// Explicit failure path for a per-row `try_pg` catch.  It closes the
    /// child connection even when a PostgreSQL longjmp skipped Rust frames
    /// inside that catch boundary.
    pub(crate) fn abort(&mut self) {
        if self.finished {
            return;
        }
        if let Some(mut sink) = self.binary_sink.take() {
            sink.close(true);
        }
        self.queue.detach();
        self.conn.finish();
        self.finished = true;
    }

    /// Finish the independent child transaction, then release DSM and the
    /// parent's relation reference.  The relation lock lasts to transaction
    /// end, as in the original ParallelWriter.
    pub(crate) fn close(&mut self) -> (i64, WriterResult) {
        if self.finished {
            error::internal("parallel writer is already closed");
        }
        if let Some(mut sink) = self.binary_sink.take() {
            sink.close(false);
        }
        self.send(&[]);
        let result = self.conn.result();
        if unsafe { PQresultStatus(result) } != PGRES_TUPLES_OK {
            self.conn.raise_result(result, "parallel writer failed");
        }
        if unsafe { PQntuples(result) } != 1 || unsafe { PQnfields(result) } < 5 {
            unsafe { PQclear(result) };
            error::internal("parallel writer returned an invalid result row");
        }
        let parse_field = |column| {
            let value = unsafe { string_at(PQgetvalue(result, 0, column)) };
            value.parse::<i64>().unwrap_or_else(|_| {
                error::internal(format!("invalid parallel writer count: {value}"))
            })
        };
        let loaded = parse_field(1);
        let duplicates = WriterResult {
            num_dup_new: parse_field(3),
            num_dup_old: parse_field(4),
        };
        unsafe { PQclear(result) };
        self.conn.exec(c"COMMIT");
        self.conn.finish();
        self.queue.detach();
        self.checker.take();
        self.context
            .take()
            .expect("open parallel writer context")
            .delete();
        if let Some(relation) = self.relation.take() {
            relation.close(NO_LOCK);
        }
        self.finished = true;
        (loaded, duplicates)
    }
}

impl Drop for ParallelWriter {
    fn drop(&mut self) {
        // Also runs on PostgreSQL ERROR unwinding through a Rust frame.
        self.abort();
    }
}
