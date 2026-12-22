//! The postgres binary's side of the loader, in a test executable.
//!
//! In a server, ppbl.so takes PostgreSQL's functions and variables from the
//! postgres binary it is loaded into. Here the loader is loaded with dlopen,
//! and this module defines the PostgreSQL symbols in the test executable, so
//! a test calls the loader as PostgreSQL calls the .so. All symbols reached
//! by the loader must be defined before dlopen resolves them.
//!
//! The functions a test runs do what PostgreSQL does, as far as the test
//! needs it (one submodule per PostgreSQL source file or area).  The others
//! abort with their name: a test that reaches one has to mock it first.
#![allow(
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    clippy::missing_safety_doc
)]

pub mod buffer;
pub mod call;
pub mod elog;
pub mod exec;
pub mod file;
pub mod filter;
pub mod heap;
pub mod index;
pub mod memory;
pub mod mq;
pub mod numbers;
pub mod page;
pub mod parallel;
pub mod queue_symbols;
pub mod rel;
pub mod smgr;
pub mod special_symbols;
pub mod steps;
pub mod text;
pub mod texts;
pub mod toast;
pub mod tuple;
pub mod xact;
pub mod xlog;

/// The storage of one of the postgres binary's variables, zeroed and larger
/// than any of them; the code reads it through its own declaration's type.
#[repr(C, align(16))]
pub struct Var([u8; 1024]);

macro_rules! variables {
    ($($name:ident),* $(,)?) => {
        $(
            #[no_mangle]
            pub static mut $name: Var = Var([0; 1024]);
        )*
    };
}

macro_rules! absent {
    ($($name:ident),* $(,)?) => {
        $(
            #[no_mangle]
            pub extern "C-unwind" fn $name() {
                missing(stringify!($name))
            }
        )*
    };
}

fn missing(name: &str) -> ! {
    // not eprintln!: libtest captures it, and a worker's process never shows it
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        format!(
            "pg_mock: {name} is called but not mocked (PID {})\n{}\n",
            std::process::id(),
            std::backtrace::Backtrace::force_capture()
        )
        .as_bytes(),
    );
    std::process::abort()
}

// libpq.h defines pq_flush() as PqCommMethods->flush(), not as a linkable
// function. The first two fields are identical in PostgreSQL 18.
#[repr(C)]
pub struct MockPQcommMethods {
    comm_reset: unsafe extern "C" fn(),
    flush: unsafe extern "C" fn() -> std::ffi::c_int,
}

unsafe extern "C" fn mock_pq_comm_reset() {}

unsafe extern "C" fn mock_pq_flush() -> std::ffi::c_int {
    0
}

static MOCK_PQ_COMM_METHODS: MockPQcommMethods = MockPQcommMethods {
    comm_reset: mock_pq_comm_reset,
    flush: mock_pq_flush,
};

#[no_mangle]
pub static mut PqCommMethods: *const MockPQcommMethods = &MOCK_PQ_COMM_METHODS;

variables!(
    BufferBlocks,
    CurrentMemoryContext,
    CurrentResourceOwner,
    debug_query_string,
    error_context_stack,
    FrontendProtocol,
    InterruptPending,
    LocalBufferBlockPointers,
    maintenance_work_mem,
    MyBackendType,
    MyDatabaseId,
    MyProc,
    MyProcPid,
    ParallelWorkerNumber,
    pg_enc2name_tbl,
    PG_exception_stack,
    SnapshotAnyData,
    TTSOpsHeapTuple,
    wal_level,
    whereToSendOutput,
    work_mem,
    MyLatch,
    enableFsync,
    MyStartTimestamp,
    ErrorContext,
    log_temp_files,
    temp_file_limit,
    proc_exit_inprogress,
    MyDatabaseTableSpace,
    current_role_is_superuser,
    XactIsoLevel,
    TopTransactionContext,
    InterruptHoldoffCount,
    MyBgworkerEntry,
    ParallelLeaderProcNumber,
    ProcGlobal,
    XactReadOnly,
    wal_segment_size,
);

absent!(
    read_local_xlog_page_no_wait,
    wal_segment_close,
    wal_segment_open,
    ConditionVariableCancelSleep,
    ConditionVariableInit,
    ConditionVariableSignal,
    ConditionVariableSleep,
    CreateParallelContext,
    CreateStandaloneExprContext,
    DecrTupleDescRefCount,
    DestroyParallelContext,
    DirectFunctionCall3Coll,
    EnterParallelMode,
    ExecCheckPermissions,
    ExecConstraints,
    ExecFetchSlotHeapTupleDatum,
    ExecInitExpr,
    ExecInitRangeTable,
    ExitParallelMode,
    FreeExprContext,
    GetConfigOption,
    GetDatabaseEncodingName,
    GetTransactionSnapshot,
    GetUserNameFromId,
    InitializeParallelDSM,
    InstrAccumParallelQuery,
    InstrEndParallelQuery,
    InstrStartParallelQuery,
    ItemPointerCompare,
    LaunchParallelWorkers,
    OidInputFunctionCall,
    OutputFunctionCall,
    RegisterSnapshot,
    RollbackAndReleaseCurrentSubTransaction,
    SysCacheGetAttr,
    UnregisterSnapshot,
    WaitForParallelWorkersToAttach,
    WaitForParallelWorkersToFinish,
    _bt_check_third_page,
    _bt_form_posting,
    aclcheck_error,
    bms_add_member,
    bms_make_singleton,
    build_function_result_tupdesc_t,
    construct_md_array,
    float4_numeric,
    float8_numeric,
    func_match_argtypes,
    func_select_candidate,
    func_signature_string,
    get_func_name,
    get_relkind_objtype,
    get_type_io_data,
    get_typtype,
    heap_copytuple,
    heap_toast_insert_or_update,
    index_form_tuple,
    index_insert_cleanup,
    int2_numeric,
    int4_numeric,
    int8_numeric,
    list_delete_first,
    lookup_rowtype_tupdesc,
    mdclose,
    nocache_index_getattr,
    numeric_in,
    pg_detoast_datum_packed,
    pg_do_encoding_conversion,
    pg_encoding_to_char_private,
    pg_get_client_encoding,
    pg_newlocale_from_collation,
    pg_strnxfrm,
    pg_strxfrm_enabled,
    pg_usleep,
    pg_valid_client_encoding,
    pg_verify_mbstr,
    pgstat_get_my_query_id,
    pgstat_progress_update_multi_param,
    pgstat_report_activity,
    pgstat_report_query_id,
    pq_beginmessage,
    pq_copymsgbytes,
    pq_endmessage,
    pq_getbyte,
    pq_getbytes,
    pq_getmessage,
    pq_getmsgstring,
    pq_putemptymessage,
    pq_sendstring,
    pq_startmsgread,
    s_lock,
    show_timezone,
    smgr_bulk_finish,
    smgr_bulk_get_buf,
    smgr_bulk_start_rel,
    smgr_bulk_write,
    stringToNode,
    table_beginscan_parallel,
    table_parallelscan_estimate,
    table_parallelscan_initialize,
    text_to_cstring,
    toast_raw_datum_size,
    tuplesort_attach_shared,
    tuplesort_end,
    tuplesort_estimate_shared,
    tuplesort_getindextuple,
    tuplesort_initialize_shared,
    tuplesort_performsort,
    tuplesort_putindextuplevalues,
    tuplestore_end,
    tuplestore_gettupleslot,
    // the probe feature's entry points (loader/src/probe.rs)
    InitMaterializedSRF,
    MemoryContextAlloc,
    cstring_to_text_with_len,
    heap_beginscan,
    heap_endscan,
    heap_getnext,
    nextval_internal,
    tuplestore_putvalues,
);
