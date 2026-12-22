//! Unguarded declarations of the PostgreSQL functions on the loader's
//! per-row path.  pgrx wraps every `pg_sys` function in a sigsetjmp
//! boundary; these are the same symbols without it, so a row costs one
//! boundary (`pg::pgtry`), as pg_bulkload's C does, instead of one per call.
//! An ERROR inside them longjmps to the enclosing `pgtry::try_pg`.
//!
//! Signatures match the PostgreSQL 18 ABI.

use pgrx::pg_sys::*;

unsafe extern "C-unwind" {
    pub fn heap_form_tuple(
        tupleDescriptor: TupleDesc,
        values: *const Datum,
        isnull: *const bool,
    ) -> HeapTuple;
    pub fn heap_deform_tuple(
        tuple: HeapTuple,
        tupleDesc: TupleDesc,
        values: *mut Datum,
        isnull: *mut bool,
    );
    pub fn getTypeOutputInfo(type_: Oid, typ_output: *mut Oid, typ_is_varlena: *mut bool);
    pub fn OidOutputFunctionCall(function_id: Oid, value: Datum) -> *mut ::core::ffi::c_char;
    pub fn heap_copytuple(tuple: HeapTuple) -> HeapTuple;
    pub fn heap_freetuple(htup: HeapTuple);
    pub fn heap_compute_data_size(
        tupleDesc: TupleDesc,
        values: *const Datum,
        isnull: *const bool,
    ) -> Size;
    pub fn heap_fill_tuple(
        tupleDesc: TupleDesc,
        values: *const Datum,
        isnull: *const bool,
        data: *mut ::core::ffi::c_char,
        data_size: Size,
        infomask: *mut u16,
        bit: *mut u8,
    );
    pub fn PageInit(page: Page, pageSize: Size, specialSize: Size);
    pub fn PageGetFreeSpace(page: Page) -> Size;
    pub fn PageAddItemExtended(
        page: Page,
        item: *const ::core::ffi::c_void,
        size: Size,
        offsetNumber: OffsetNumber,
        flags: ::core::ffi::c_int,
    ) -> OffsetNumber;
    pub fn PageSetChecksum(page: Page, blkno: BlockNumber);
    pub fn ExecStoreHeapTuple(
        tuple: HeapTuple,
        slot: *mut TupleTableSlot,
        shouldFree: bool,
    ) -> *mut TupleTableSlot;
    pub fn tuplestore_gettupleslot(
        state: *mut Tuplestorestate,
        forward: bool,
        copy: bool,
        slot: *mut TupleTableSlot,
    ) -> bool;
    pub fn ExecFetchSlotHeapTupleDatum(slot: *mut TupleTableSlot) -> Datum;
    pub fn pg_detoast_datum(datum: *mut varlena) -> *mut varlena;
    pub fn pgstat_init_function_usage(fcinfo: FunctionCallInfo, fcu: *mut PgStat_FunctionCallUsage);
    pub fn pgstat_end_function_usage(fcu: *mut PgStat_FunctionCallUsage, finalize: bool);
    pub fn slot_getsomeattrs_int(slot: *mut TupleTableSlot, attnum: ::core::ffi::c_int);
    pub fn FormIndexDatum(
        indexInfo: *mut IndexInfo,
        slot: *mut TupleTableSlot,
        estate: *mut EState,
        values: *mut Datum,
        isnull: *mut bool,
    );
    pub fn MemoryContextReset(context: MemoryContext);
    pub fn toast_tuple_init(ttc: *mut ToastTupleContext);
    pub fn toast_tuple_find_biggest_attribute(
        ttc: *mut ToastTupleContext,
        for_compression: bool,
        check_main: bool,
    ) -> ::core::ffi::c_int;
    pub fn toast_tuple_try_compression(ttc: *mut ToastTupleContext, attribute: ::core::ffi::c_int);
    pub fn toast_tuple_cleanup(ttc: *mut ToastTupleContext);
    pub fn GetNewObjectId() -> Oid;
    pub fn SetLatch(latch: *mut Latch);
    pub fn pfree(pointer: *mut ::core::ffi::c_void);
    pub fn palloc(size: Size) -> *mut ::core::ffi::c_void;
    pub fn palloc0(size: Size) -> *mut ::core::ffi::c_void;
    pub fn CopyIndexTuple(source: IndexTuple) -> IndexTuple;
    pub fn pgstat_progress_update_param(index: ::core::ffi::c_int, val: i64);
    pub fn _bt_keep_natts_fast(
        rel: Relation,
        lastleft: IndexTuple,
        firstright: IndexTuple,
    ) -> ::core::ffi::c_int;
    pub fn _bt_dedup_start_pending(state: BTDedupState, base: IndexTuple, baseoff: OffsetNumber);
    pub fn _bt_dedup_save_htid(state: BTDedupState, itup: IndexTuple) -> bool;
    pub fn _bt_form_posting(
        base: IndexTuple,
        htids: *const ItemPointerData,
        nhtids: ::core::ffi::c_int,
    ) -> IndexTuple;
    pub fn _bt_truncate(
        rel: Relation,
        lastleft: IndexTuple,
        firstright: IndexTuple,
        itup_key: BTScanInsert,
    ) -> IndexTuple;
    pub fn PageIndexTupleOverwrite(
        page: Page,
        offnum: OffsetNumber,
        newtup: *const ::core::ffi::c_void,
        newsize: Size,
    ) -> bool;
    pub fn smgr_bulk_get_buf(bulkstate: *mut BulkWriteState) -> BulkWriteBuffer;
    pub fn smgr_bulk_write(
        bulkstate: *mut BulkWriteState,
        blocknum: BlockNumber,
        buf: BulkWriteBuffer,
        page_std: bool,
    );
    pub fn _bt_pageinit(page: Page, size: Size);
    // ereport's parts, for a SQLSTATE pgrx's enum lacks (pgrx leaves them out of pg_sys)
    pub fn errstart(elevel: ::core::ffi::c_int, domain: *const ::core::ffi::c_char) -> bool;
    pub fn errcode(sqlerrcode: ::core::ffi::c_int) -> ::core::ffi::c_int;
    pub fn errmsg(fmt: *const ::core::ffi::c_char, ...) -> ::core::ffi::c_int;
    pub fn errdetail(fmt: *const ::core::ffi::c_char, ...) -> ::core::ffi::c_int;
    pub fn errhint(fmt: *const ::core::ffi::c_char, ...) -> ::core::ffi::c_int;
    pub fn errfinish(
        filename: *const ::core::ffi::c_char,
        lineno: ::core::ffi::c_int,
        funcname: *const ::core::ffi::c_char,
    );
    // built-in functions passed to DirectFunctionCall1Coll, which wants the C entry points
    pub fn boolin(fcinfo: FunctionCallInfo) -> Datum;
    pub fn timestamptz_out(fcinfo: FunctionCallInfo) -> Datum;
    // utils/combocid.h, which pgrx does not bind (called through pgrx's boundary, pg::xact)
    pub fn EstimateComboCIDStateSpace() -> Size;
    pub fn SerializeComboCIDState(maxsize: Size, start_address: *mut ::core::ffi::c_char);
    pub fn RestoreComboCIDState(comboCIDstate: *mut ::core::ffi::c_char);
    pub fn AtEOXact_ComboCid();
    // a WAL reader's callbacks (pg::xlog::truncated_since_redo), which XLogReaderAllocate
    // wants as C entry points
    pub fn read_local_xlog_page_no_wait(
        state: *mut XLogReaderState,
        targetPagePtr: XLogRecPtr,
        reqLen: ::core::ffi::c_int,
        targetRecPtr: XLogRecPtr,
        cur_page: *mut ::core::ffi::c_char,
    ) -> ::core::ffi::c_int;
    pub fn wal_segment_open(
        state: *mut XLogReaderState,
        nextSegNo: XLogSegNo,
        tli_p: *mut TimeLineID,
    );
    pub fn wal_segment_close(state: *mut XLogReaderState);
}
