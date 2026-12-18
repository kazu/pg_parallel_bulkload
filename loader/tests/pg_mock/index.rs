//! The table's B-tree index on its first column, when it has one
//! (`Table::indexed`), and the TOAST table's on its two columns
//! (`btree_entry`, toast.rs): their relcache entries as relcache.c builds
//! them, their IndexInfo, and the functions of the index AM, nbtree and the
//! executor a load's build calls, over their int4 and oid keys.

use std::ffi::c_int;
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU8, AtomicUsize, Ordering,
};
use std::sync::{Mutex, OnceLock};

use pgrx::pg_sys::{self, Oid};

use super::rel::{Table, DATABASE, INT4, NAMESPACE, TABLE};

/// The index's OID, and its relfilenumber until the load gives it a new one.
pub const INDEX: u32 = 16390;
/// btint4cmp, the B-tree order procedure of int4 (pg_proc.dat).
const BTINT4CMP: u32 = 351;
/// btoidcmp, the B-tree order procedure of oid (pg_proc.dat).
const BTOIDCMP: u32 = 356;
/// integer_ops, int4's B-tree operator family (pg_opfamily.dat).
pub const INTEGER_BTREE_FAM: u32 = 1976;
/// oid_ops, oid's B-tree operator family (pg_opfamily.dat).
pub const OID_BTREE_FAM: u32 = 1989;

/// The relcache entry, built at the first index_open.
static ENTRY: Mutex<usize> = Mutex::new(0);
static EXPRESSION_INDEX: AtomicBool = AtomicBool::new(false);
static FAIL_EXPRESSION: AtomicBool = AtomicBool::new(false);
static FAIL_EXPRESSION_ROW: AtomicI32 = AtomicI32::new(0);
static DIAGNOSTIC_EXPRESSION: AtomicBool = AtomicBool::new(false);
static NOTICE_ROW: AtomicI32 = AtomicI32::new(0);
static EARLIER_NOTICE_ROW: AtomicI32 = AtomicI32::new(0);
static FAIL_PREDICATE: AtomicBool = AtomicBool::new(false);
static PARTIAL_MODE: AtomicU8 = AtomicU8::new(0);
static EXPRESSION_COUNTS: AtomicPtr<AtomicU32> = AtomicPtr::new(std::ptr::null_mut());
static EXPRESSION_COUNT_LIMIT: AtomicUsize = AtomicUsize::new(0);
static EXPRESSION_KEY: OnceLock<fn(i32) -> i32> = OnceLock::new();

/// Use an expression key that can repeat, and expose every heap TID in the
/// mock's leaf reader by disabling B-tree deduplication for this load.
pub fn expression_key_without_dedup(key: fn(i32) -> i32) {
    EXPRESSION_KEY
        .set(key)
        .expect("one expression key per backend");
}

pub fn record_expression_evaluations() {
    record_expression_evaluations_up_to(1000);
}

pub fn record_expression_evaluations_up_to(limit: usize) {
    let bytes = (limit + 1) * size_of::<AtomicU32>();
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(ptr, libc::MAP_FAILED);
    EXPRESSION_COUNT_LIMIT.store(limit, Ordering::Relaxed);
    EXPRESSION_COUNTS.store(ptr.cast(), Ordering::Relaxed);
}

pub fn expression_count(row: usize) -> u32 {
    let ptr = EXPRESSION_COUNTS.load(Ordering::Relaxed);
    assert!(!ptr.is_null());
    assert!(row <= EXPRESSION_COUNT_LIMIT.load(Ordering::Relaxed));
    unsafe { (*ptr.add(row)).load(Ordering::Relaxed) }
}

pub fn expression_evaluations() -> Vec<u32> {
    (1..=1000).map(expression_count).collect()
}

pub fn expression_index(enabled: bool) {
    EXPRESSION_INDEX.store(enabled, Ordering::Relaxed);
}

pub fn fail_expression(enabled: bool) {
    EXPRESSION_INDEX.store(enabled, Ordering::Relaxed);
    FAIL_EXPRESSION.store(enabled, Ordering::Relaxed);
}

pub fn fail_expression_on_row(row: i32) {
    EXPRESSION_INDEX.store(true, Ordering::Relaxed);
    FAIL_EXPRESSION_ROW.store(row, Ordering::Relaxed);
}

pub fn diagnostic_expression(enabled: bool) {
    EXPRESSION_INDEX.store(enabled, Ordering::Relaxed);
    DIAGNOSTIC_EXPRESSION.store(enabled, Ordering::Relaxed);
}

pub fn notice_on_expression_row(row: i32) {
    NOTICE_ROW.store(row, Ordering::Relaxed);
}

pub fn notice_on_expression_rows_with_backpressure(earlier_row: i32, later_row: i32) {
    super::mq::record_backpressure();
    EARLIER_NOTICE_ROW.store(earlier_row, Ordering::Relaxed);
    notice_on_expression_row(later_row);
}

pub fn fail_predicate(enabled: bool) {
    FAIL_PREDICATE.store(enabled, Ordering::Relaxed);
}

/// 1 keeps even rows; 2 excludes the high-valued first frame of premerge.
pub fn partial_predicate(mode: u8) {
    assert!(mode <= 2);
    EXPRESSION_INDEX.store(mode != 0, Ordering::Relaxed);
    PARTIAL_MODE.store(mode, Ordering::Relaxed);
}

/// relcache.c's invalidation: the next index_open builds the entry anew.
pub fn forget_entry() {
    *ENTRY.lock().unwrap() = 0;
}

fn indexed() -> bool {
    TABLE.lock().unwrap().as_ref().is_some_and(|t| t.indexed)
}

/// RelationGetIndexList: an OID List of the table's indexes, NIL for none.
pub fn index_list() -> *mut pg_sys::List {
    if !indexed() {
        return std::ptr::null_mut();
    }
    oid_list(&[INDEX])
}

/// An OID List of `oids`.
pub fn oid_list(oids: &[u32]) -> *mut pg_sys::List {
    let cells: &mut [pg_sys::ListCell] = Box::leak(
        oids.iter()
            .map(|&oid| pg_sys::ListCell {
                oid_value: Oid::from(oid),
            })
            .collect(),
    );
    // SAFETY: all-zero is a valid List header.
    let mut list = unsafe { std::mem::zeroed::<pg_sys::List>() };
    list.type_ = pg_sys::NodeTag::T_OidList;
    list.length = oids.len() as c_int;
    list.max_length = oids.len() as c_int;
    list.elements = cells.as_mut_ptr();
    Box::leak(Box::new(list))
}

/// An array of `values`, as relcache.c's per-column arrays of an index.
fn array<T: Copy>(values: &[T]) -> *mut T {
    let p = Box::leak(values.to_vec().into_boxed_slice());
    p.as_mut_ptr()
}

fn build_entry(t: &Table) -> pg_sys::Relation {
    let key = (t.columns[0].as_str(), INT4, INTEGER_BTREE_FAM);
    let columns = [key, key];
    let index = btree_entry(
        INDEX,
        &format!("{}_{}_idx", t.name, t.columns[0]),
        NAMESPACE,
        super::rel::entry(),
        &columns[..if t.include { 2 } else { 1 }],
        t.unique,
        true,
        true,
    );
    if t.include {
        // SAFETY: the entry just built, with room for two indkey values:
        // (first column) INCLUDE (first column)
        unsafe {
            let form = (*index).rd_index;
            (*form).indnkeyatts = 1;
            *(*form).indkey.values.as_mut_ptr().add(1) = 1;
        }
    }
    index
}

/// The relcache entry of the B-tree index `oid`, as relcache.c builds it:
/// `name` in `namespace`, on the first columns of `table`, `keys` (name,
/// type, operator family), unique or not, valid (pg_index's indisvalid) or
/// not, and ready (indisready) or not.
#[allow(clippy::too_many_arguments)]
pub fn btree_entry(
    oid: u32,
    name: &str,
    namespace: u32,
    table: pg_sys::Relation,
    keys: &[(&str, u32, u32)],
    unique: bool,
    valid: bool,
    ready: bool,
) -> pg_sys::Relation {
    let n = keys.len();
    let desc = super::rel::CreateTemplateTupleDesc(n as c_int);
    for (i, &(column, typ, _)) in keys.iter().enumerate() {
        super::rel::init_int4(desc, i, column);
        // SAFETY: the attribute just made.
        unsafe { (*super::rel::attr(desc, i)).atttypid = Oid::from(typ) };
    }
    // SAFETY: an open table; all-zero is a valid relcache entry, pg_class row
    // and pg_index row to fill; the pg_index row has room for n indkey values.
    unsafe {
        let class = libc::calloc(1, size_of::<pg_sys::FormData_pg_class>())
            .cast::<pg_sys::FormData_pg_class>();
        (*class).oid = Oid::from(oid);
        (*class).relname = super::rel::name_data(name);
        (*class).relnamespace = Oid::from(namespace);
        (*class).relfilenode = Oid::from(oid);
        (*class).relpersistence = (*(*table).rd_rel).relpersistence;
        (*class).relkind = pg_sys::RELKIND_INDEX as std::ffi::c_char;
        (*class).relnatts = n as i16;
        (*class).relam = pg_sys::BTREE_AM_OID;
        let form = libc::calloc(
            1,
            size_of::<pg_sys::FormData_pg_index>() + n * size_of::<i16>(),
        )
        .cast::<pg_sys::FormData_pg_index>();
        (*form).indexrelid = Oid::from(oid);
        (*form).indrelid = (*table).rd_id;
        (*form).indnatts = n as i16;
        (*form).indnkeyatts = n as i16;
        (*form).indisunique = unique;
        (*form).indimmediate = true;
        (*form).indisvalid = valid;
        (*form).indisready = ready;
        (*form).indislive = true;
        (*form).indkey.ndim = 1;
        (*form).indkey.elemtype = pg_sys::INT2OID;
        (*form).indkey.dim1 = n as c_int;
        for i in 0..n {
            *(*form).indkey.values.as_mut_ptr().add(i) =
                if i == 0 && EXPRESSION_INDEX.load(Ordering::Relaxed) {
                    0
                } else {
                    (i + 1) as i16
                };
        }
        let rel = libc::calloc(1, size_of::<pg_sys::RelationData>()).cast::<pg_sys::RelationData>();
        (*rel).rd_id = Oid::from(oid);
        (*rel).rd_rel = class;
        (*rel).rd_att = desc;
        (*rel).rd_index = form;
        (*rel).rd_locator = pg_sys::RelFileLocator {
            spcOid: pg_sys::DEFAULTTABLESPACE_OID,
            dbOid: Oid::from(DATABASE),
            relNumber: Oid::from(oid),
        };
        (*rel).rd_backend = (*table).rd_backend;
        (*rel).rd_islocaltemp = (*table).rd_islocaltemp;
        (*rel).rd_refcnt = 1;
        (*rel).rd_isvalid = true;
        (*rel).rd_opfamily = array(&keys.iter().map(|k| Oid::from(k.2)).collect::<Vec<_>>());
        (*rel).rd_opcintype = array(&keys.iter().map(|k| Oid::from(k.1)).collect::<Vec<_>>());
        (*rel).rd_indoption = array(&vec![0i16; n]);
        (*rel).rd_indcollation = array(&vec![Oid::INVALID; n]);
        rel
    }
}

/// The index's relcache entry, the same pointer at every open.
pub fn entry() -> pg_sys::Relation {
    let mut e = ENTRY.lock().unwrap();
    if *e == 0 {
        let t = TABLE.lock().unwrap();
        *e = build_entry(t.as_ref().expect("a table")) as usize;
    }
    *e as pg_sys::Relation
}

/// The file of the index `rel`, its relfilenumber now (a temporary table's:
/// the test's backend's, the first PGPROC's), in the data directory the
/// process works in.
fn file(rel: pg_sys::Relation) -> String {
    // SAFETY: a relcache entry built here.
    let (relfilenumber, temp) =
        unsafe { ((*rel).rd_locator.relNumber.to_u32(), (*rel).rd_islocaltemp) };
    let backend = if temp { "t0_" } else { "" };
    format!("base/{DATABASE}/{backend}{relfilenumber}")
}

/// Whether the index `rel` has a file at its relfilenumber now.
pub fn has_file(rel: pg_sys::Relation) -> bool {
    std::path::Path::new(&file(rel)).exists()
}

/// The pages of the file of the index `rel`.
fn pages(rel: pg_sys::Relation) -> Vec<Vec<u8>> {
    let path = file(rel);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("the index's file {path}: {e}"));
    bytes
        .chunks(pg_sys::BLCKSZ as usize)
        .map(<[u8]>::to_vec)
        .collect()
}

fn u16_at(page: &[u8], at: usize) -> u16 {
    u16::from_ne_bytes([page[at], page[at + 1]])
}

fn u32_at(page: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(page[at..at + 4].try_into().unwrap())
}

/// The (block, offset) of an index tuple's t_tid at `at`.
fn tid_at(page: &[u8], at: usize) -> (u32, u16) {
    let block = (u32::from(u16_at(page, at)) << 16) | u32::from(u16_at(page, at + 2));
    (block, u16_at(page, at + 4))
}

/// The data items of a B-tree page: the start of each tuple, after the high
/// key of a page that is not the rightmost of its level.
fn items(page: &[u8]) -> Vec<usize> {
    let header = size_of::<pg_sys::PageHeaderData>();
    let lower = u16_at(page, std::mem::offset_of!(pg_sys::PageHeaderData, pd_lower)) as usize;
    let special = u16_at(
        page,
        std::mem::offset_of!(pg_sys::PageHeaderData, pd_special),
    ) as usize;
    let rightmost = u32_at(page, special + 4) == pg_sys::P_NONE;
    let first = if rightmost { 0 } else { 1 };
    (first..(lower - header) / 4)
        .map(|i| (u32_at(page, header + 4 * i) & 0x7FFF) as usize)
        .collect()
}

/// The key and heap TID of each leaf entry of the index, left to right.
pub fn leaf_entries() -> Vec<(i32, (u32, u16))> {
    leaf_entries_of(entry())
        .into_iter()
        .map(|(keys, tid)| (keys[0], tid))
        .collect()
}

/// The keys and heap TID of each leaf entry of the index `rel`, left to
/// right: from the root its metapage names, down the first downlinks, then
/// along the right links.
pub fn leaf_entries_of(rel: pg_sys::Relation) -> Vec<(Vec<i32>, (u32, u16))> {
    // SAFETY: a relcache entry built here.
    let n = unsafe { (*(*rel).rd_index).indnkeyatts } as usize;
    let pages = pages(rel);
    let meta = &pages[0];
    let at = size_of::<pg_sys::PageHeaderData>().next_multiple_of(8);
    assert_eq!(u32_at(meta, at), pg_sys::BTREE_MAGIC, "a B-tree metapage");
    let mut block = u32_at(meta, at + 8) as usize;
    for _ in 0..u32_at(meta, at + 12) {
        block = tid_at(&pages[block], items(&pages[block])[0]).0 as usize;
    }
    let mut entries = Vec::new();
    while block != pg_sys::P_NONE as usize {
        let page = &pages[block];
        for at in items(page) {
            let tuple = page[at..].as_ptr().cast_mut().cast();
            entries.push((keys(tuple, n), tid_at(page, at)));
        }
        let special = u16_at(
            page,
            std::mem::offset_of!(pg_sys::PageHeaderData, pd_special),
        );
        block = u32_at(page, special as usize + 4) as usize;
    }
    entries
}

#[no_mangle]
pub extern "C-unwind" fn index_open(relid: Oid, _lockmode: c_int) -> pg_sys::Relation {
    if let Some(index) = super::toast::index_entry(relid) {
        return index;
    }
    assert!(
        indexed() && relid == Oid::from(INDEX),
        "pg_mock: only index {INDEX} and the TOAST table's exist"
    );
    entry()
}

#[no_mangle]
pub extern "C-unwind" fn index_close(_relation: pg_sys::Relation, _lockmode: c_int) {}

/// The indexes reindex_index was called on.
static REINDEXED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// The indexes reindex_index was called on since the last call, taken.
pub fn reindexed() -> Vec<u32> {
    std::mem::take(&mut *REINDEXED.lock().unwrap())
}

/// index.c's reindex_index: an invalid index of a TOAST table refused with
/// index.c's ERROR; the rebuild of any other is left out.
#[no_mangle]
pub extern "C-unwind" fn reindex_index(
    _stmt: *const std::ffi::c_void,
    index_id: Oid,
    _skip_constraint_checks: bool,
    _persistence: std::ffi::c_char,
    _params: *const std::ffi::c_void,
) {
    REINDEXED.lock().unwrap().push(index_id.to_u32());
    let index = index_open(index_id, pg_sys::AccessExclusiveLock as c_int);
    // SAFETY: an open index.
    let (namespace, valid) = unsafe {
        (
            (*(*index).rd_rel).relnamespace,
            (*(*index).rd_index).indisvalid,
        )
    };
    if namespace == Oid::from(super::toast::PG_TOAST_NAMESPACE) && !valid {
        super::elog::throw(
            pgrx::PgSqlErrorCode::ERRCODE_FEATURE_NOT_SUPPORTED,
            "cannot reindex invalid index on TOAST table".into(),
        );
    }
}

/// index.c's BuildIndexInfo of a plain index on its columns, the table's
/// or the TOAST table's.
#[no_mangle]
pub unsafe extern "C-unwind" fn BuildIndexInfo(index: pg_sys::Relation) -> *mut pg_sys::IndexInfo {
    // SAFETY: an open index; all-zero is a valid IndexInfo to fill.
    unsafe {
        let form = &*(*index).rd_index;
        let info = libc::calloc(1, size_of::<pg_sys::IndexInfo>()).cast::<pg_sys::IndexInfo>();
        (*info).type_ = pg_sys::NodeTag::T_IndexInfo;
        (*info).ii_NumIndexAttrs = form.indnatts as c_int;
        (*info).ii_NumIndexKeyAttrs = form.indnkeyatts as c_int;
        for i in 0..form.indnatts as usize {
            (*info).ii_IndexAttrNumbers[i] = *form.indkey.values.as_ptr().add(i);
        }
        if (*info).ii_IndexAttrNumbers[0] == 0 {
            (*info).ii_Expressions = oid_list(&[1]);
        }
        if FAIL_PREDICATE.load(Ordering::Relaxed) || PARTIAL_MODE.load(Ordering::Relaxed) != 0 {
            (*info).ii_Predicate = oid_list(&[1]);
        }
        (*info).ii_Unique = form.indisunique;
        (*info).ii_NullsNotDistinct = form.indnullsnotdistinct;
        (*info).ii_ReadyForInserts = form.indisready;
        (*info).ii_Am = (*(*index).rd_rel).relam;
        (*info).ii_Context = pg_sys::CurrentMemoryContext;
        info
    }
}

unsafe extern "C-unwind" fn evaluate_predicate(
    _state: *mut pg_sys::ExprState,
    econtext: *mut pg_sys::ExprContext,
    isnull: *mut bool,
) -> pg_sys::Datum {
    unsafe {
        let slot = (*econtext).ecxt_scantuple;
        let tuple = (*slot.cast::<pg_sys::HeapTupleTableSlot>()).tuple;
        let header = (*tuple).t_data;
        let data = header.cast::<u8>().add((*header).t_hoff as usize);
        let v = data.cast::<i32>().read_unaligned();
        let fail = FAIL_PREDICATE.load(Ordering::Relaxed);
        if fail && v == 2 {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        if fail && (v == 2 || v == 501) {
            super::elog::throw_with_context(
                pgrx::PgSqlErrorCode::ERRCODE_RAISE_EXCEPTION,
                format!("predicate: row {v}"),
                "PL/pgSQL function f(integer) line 1 at RAISE".into(),
            );
        }
        *isnull = false;
        let matches = match PARTIAL_MODE.load(Ordering::Relaxed) {
            1 => v % 2 == 0,
            2 => v < 1_000_000,
            _ => v > 0,
        };
        pg_sys::Datum::from(matches)
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn ExecPrepareQual(
    _qual: *mut pg_sys::List,
    _estate: *mut pg_sys::EState,
) -> *mut pg_sys::ExprState {
    assert!(FAIL_PREDICATE.load(Ordering::Relaxed) || PARTIAL_MODE.load(Ordering::Relaxed) != 0);
    let state =
        unsafe { libc::calloc(1, size_of::<pg_sys::ExprState>()).cast::<pg_sys::ExprState>() };
    unsafe { (*state).evalfunc = Some(evaluate_predicate) };
    state
}

/// A key column's order procedure: btint4cmp of int4, btoidcmp of oid.
#[no_mangle]
pub extern "C-unwind" fn index_getprocid(
    irel: pg_sys::Relation,
    attnum: pg_sys::AttrNumber,
    procnum: u16,
) -> Oid {
    assert_eq!(procnum, pg_sys::BTORDER_PROC as u16);
    // SAFETY: an open index; attnum is one of its key columns.
    let typ = unsafe { *(*irel).rd_opcintype.add(attnum as usize - 1) };
    Oid::from(if typ == pg_sys::OIDOID {
        BTOIDCMP
    } else {
        BTINT4CMP
    })
}

unsafe extern "C-unwind" fn int4_fastcmp(
    x: pg_sys::Datum,
    y: pg_sys::Datum,
    _ssup: pg_sys::SortSupport,
) -> c_int {
    (x.value() as i32).cmp(&(y.value() as i32)) as c_int
}

unsafe extern "C-unwind" fn oid_fastcmp(
    x: pg_sys::Datum,
    y: pg_sys::Datum,
    _ssup: pg_sys::SortSupport,
) -> c_int {
    (x.value() as u32).cmp(&(y.value() as u32)) as c_int
}

/// sortsupport.c over btint4sortsupport, and btoidsortsupport for an oid
/// column.
#[no_mangle]
pub unsafe extern "C-unwind" fn PrepareSortSupportFromIndexRel(
    index_rel: pg_sys::Relation,
    reverse: bool,
    ssup: pg_sys::SortSupport,
) {
    // SAFETY: a SortSupport to prepare, of a key column of an open index.
    unsafe {
        (*ssup).ssup_reverse = reverse;
        let typ = *(*index_rel)
            .rd_opcintype
            .add((*ssup).ssup_attno as usize - 1);
        (*ssup).comparator = Some(if typ == pg_sys::OIDOID {
            oid_fastcmp
        } else {
            int4_fastcmp
        });
    }
}

/// index.c's FormIndexDatum of plain columns, from the slot's heap tuple of
/// int4 columns without NULLs.
#[no_mangle]
pub unsafe extern "C-unwind" fn FormIndexDatum(
    index_info: *mut pg_sys::IndexInfo,
    slot: *mut pg_sys::TupleTableSlot,
    _estate: *mut pg_sys::EState,
    values: *mut pg_sys::Datum,
    isnull: *mut bool,
) {
    // SAFETY: a heap slot holding a tuple; room for every index column.
    unsafe {
        let tuple = (*slot.cast::<pg_sys::HeapTupleTableSlot>()).tuple;
        let header = (*tuple).t_data;
        assert_eq!(
            (*header).t_infomask as u32 & pg_sys::HEAP_HASNULL,
            0,
            "pg_mock: no NULLs"
        );
        let data = header.cast::<u8>().add((*header).t_hoff as usize);
        for i in 0..(*index_info).ii_NumIndexAttrs as usize {
            let expression = (*index_info).ii_IndexAttrNumbers[i] == 0;
            let attno = if expression {
                1
            } else {
                (*index_info).ii_IndexAttrNumbers[i] as usize
            };
            let v = data.add((attno - 1) * 4).cast::<i32>().read_unaligned();
            let earlier_notice_row = EARLIER_NOTICE_ROW.load(Ordering::Relaxed);
            if expression && earlier_notice_row != 0 && v == earlier_notice_row {
                super::mq::wait_for_backpressure();
                super::elog::expression_diagnostic(
                    pgrx::PgLogLevel::NOTICE as c_int,
                    format!("f: row {v}"),
                );
            }
            let notice_row = NOTICE_ROW.load(Ordering::Relaxed);
            if expression && notice_row != 0 && v == notice_row {
                super::elog::expression_diagnostic(
                    pgrx::PgLogLevel::NOTICE as c_int,
                    format!("f: row {v}"),
                );
                if earlier_notice_row == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                } else {
                    super::elog::expression_diagnostic(
                        pgrx::PgLogLevel::NOTICE as c_int,
                        format!("f: row {v}, second notice"),
                    );
                }
            }
            if expression && DIAGNOSTIC_EXPRESSION.load(Ordering::Relaxed) {
                let level = if v % 2 == 0 {
                    pgrx::PgLogLevel::WARNING
                } else {
                    pgrx::PgLogLevel::NOTICE
                };
                super::elog::expression_diagnostic(level as c_int, format!("f: row {v}"));
            }
            if expression {
                let counts = EXPRESSION_COUNTS.load(Ordering::Relaxed);
                if !counts.is_null()
                    && v > 0
                    && v as usize <= EXPRESSION_COUNT_LIMIT.load(Ordering::Relaxed)
                {
                    (*counts.add(v as usize)).fetch_add(1, Ordering::Relaxed);
                }
            }
            if expression && FAIL_EXPRESSION.load(Ordering::Relaxed) && v == 2 {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            let fail_row = FAIL_EXPRESSION_ROW.load(Ordering::Relaxed);
            if expression
                && ((fail_row != 0 && v == fail_row)
                    || (FAIL_EXPRESSION.load(Ordering::Relaxed) && (v == 2 || v == 501)))
            {
                super::elog::throw_with_context(
                    pgrx::PgSqlErrorCode::ERRCODE_RAISE_EXCEPTION,
                    format!("f: row {v}"),
                    "PL/pgSQL function f(integer) line 1 at RAISE".into(),
                );
            }
            let key = if expression {
                EXPRESSION_KEY.get().map_or(v, |key| key(v))
            } else {
                v
            };
            *values.add(i) = pg_sys::Datum::from(key);
            *isnull.add(i) = false;
        }
    }
}

/// indextuple.c's index_form_tuple_context for int4 columns without NULLs.
#[no_mangle]
pub unsafe extern "C-unwind" fn index_form_tuple_context(
    tuple_descriptor: pg_sys::TupleDesc,
    values: *const pg_sys::Datum,
    isnull: *const bool,
    _context: pg_sys::MemoryContext,
) -> pg_sys::IndexTuple {
    // SAFETY: a descriptor of int4 columns and a value for each.
    unsafe {
        let n = (*tuple_descriptor).natts as usize;
        let size = (size_of::<pg_sys::IndexTupleData>() + 4 * n).next_multiple_of(8);
        let t = libc::calloc(1, size).cast::<pg_sys::IndexTupleData>();
        (*t).t_info = size as u16;
        let data = t.cast::<u8>().add(size_of::<pg_sys::IndexTupleData>());
        for i in 0..n {
            assert!(!*isnull.add(i), "pg_mock: no NULLs");
            let v = (*values.add(i)).value() as i32;
            data.add(4 * i).cast::<i32>().write_unaligned(v);
        }
        t
    }
}

/// relcache.c's RelationSetNewRelfilenumber: the next relfilenumber, its
/// file created (RelationCreateStorage), and the subtransaction that gave
/// it in rd_newRelfilelocatorSubid and, the first time, in
/// rd_firstRelfilelocatorSubid.
#[no_mangle]
pub unsafe extern "C-unwind" fn RelationSetNewRelfilenumber(
    relation: pg_sys::Relation,
    _persistence: std::ffi::c_char,
) {
    // SAFETY: an open relation.
    unsafe {
        let r = &mut *relation;
        let next = Oid::from(r.rd_locator.relNumber.to_u32() + 1);
        r.rd_locator.relNumber = next;
        (*r.rd_rel).relfilenode = next;
        super::toast::note_relfilenumber(r.rd_id, next);
        r.rd_newRelfilelocatorSubid = super::xact::SUBXID;
        if r.rd_firstRelfilelocatorSubid == 0 {
            r.rd_firstRelfilelocatorSubid = super::xact::SUBXID;
        }
        let l = r.rd_locator;
        let path = super::file::GetRelationPath(
            l.dbOid,
            l.spcOid,
            l.relNumber,
            r.rd_backend,
            pg_sys::ForkNumber::MAIN_FORKNUM,
        );
        std::fs::File::create(super::file::path_of(path.str_.as_ptr())).unwrap();
    }
}

/// The relations `FlushRelationBuffers` was called with, in order.
static FLUSHED: Mutex<Vec<Oid>> = Mutex::new(Vec::new());

/// The relations flushed since the last call.
pub fn take_flushed() -> Vec<Oid> {
    std::mem::take(&mut FLUSHED.lock().unwrap())
}

/// No shared buffers hold the index's pages: the call is only noted.
#[no_mangle]
pub extern "C-unwind" fn FlushRelationBuffers(relation: pg_sys::Relation) {
    // SAFETY: an open relation.
    FLUSHED.lock().unwrap().push(unsafe { (*relation).rd_id });
}

const INDEX_SIZE_MASK: u16 = 0x1FFF;
const INDEX_NULL_MASK: u16 = 0x8000;
const INDEX_ALT_TID_MASK: u16 = 0x2000;
const BT_PIVOT_HEAP_TID_ATTR: u16 = 0x1000;
const HEADER: usize = size_of::<pg_sys::IndexTupleData>();

fn size(t: pg_sys::IndexTuple) -> usize {
    // SAFETY: an index tuple.
    (unsafe { (*t).t_info } & INDEX_SIZE_MASK) as usize
}

/// A non-pivot tuple without a posting list: nbtree.h's tuple forms other
/// than these are left out.
fn assert_plain(t: pg_sys::IndexTuple) {
    // SAFETY: an index tuple.
    let info = unsafe { (*t).t_info };
    assert_eq!(
        info & (INDEX_ALT_TID_MASK | INDEX_NULL_MASK),
        0,
        "pg_mock: a plain tuple without NULLs"
    );
}

/// The `n` int4 key values of `t`, which has no NULLs.
fn keys(t: pg_sys::IndexTuple, n: usize) -> Vec<i32> {
    // SAFETY: a tuple of at least `n` int4 attributes after its header.
    unsafe {
        let data = t.cast::<u8>().add(HEADER);
        (0..n)
            .map(|i| data.add(4 * i).cast::<i32>().read_unaligned())
            .collect()
    }
}

/// A copy of `t` in `size` bytes.
fn copy(t: pg_sys::IndexTuple, size: usize) -> pg_sys::IndexTuple {
    // SAFETY: `size` bytes, at most `t`'s own, copied to new zeroed room.
    unsafe {
        let n = self::size(t).min(size);
        let c = libc::calloc(1, size).cast::<u8>();
        std::ptr::copy_nonoverlapping(t.cast::<u8>(), c, n);
        c.cast()
    }
}

/// indextuple.c's index_deform_tuple of int4 attributes without NULLs.
#[no_mangle]
pub unsafe extern "C-unwind" fn index_deform_tuple(
    tup: pg_sys::IndexTuple,
    tuple_descriptor: pg_sys::TupleDesc,
    values: *mut pg_sys::Datum,
    isnull: *mut bool,
) {
    // SAFETY: room for each attribute of the descriptor.
    unsafe {
        assert_eq!((*tup).t_info & INDEX_NULL_MASK, 0, "pg_mock: no NULLs");
        let n = (*tuple_descriptor).natts as usize;
        for (i, v) in keys(tup, n).into_iter().enumerate() {
            *values.add(i) = pg_sys::Datum::from(v);
            *isnull.add(i) = false;
        }
    }
}

/// genam.c's BuildIndexValueDescription for a user who may not see the
/// values: none.
#[no_mangle]
pub extern "C-unwind" fn BuildIndexValueDescription(
    _index: pg_sys::Relation,
    _values: *const pg_sys::Datum,
    _isnull: *const bool,
) -> *mut std::ffi::c_char {
    std::ptr::null_mut()
}

#[no_mangle]
pub unsafe extern "C-unwind" fn CopyIndexTuple(source: pg_sys::IndexTuple) -> pg_sys::IndexTuple {
    copy(source, size(source))
}

/// indextuple.c's index_truncate_tuple: the first `leavenatts` attributes.
#[no_mangle]
pub unsafe extern "C-unwind" fn index_truncate_tuple(
    source_descriptor: pg_sys::TupleDesc,
    source: pg_sys::IndexTuple,
    leavenatts: c_int,
) -> pg_sys::IndexTuple {
    // SAFETY: a tuple of the descriptor.
    unsafe {
        if leavenatts == (*source_descriptor).natts {
            return copy(source, size(source));
        }
        let n = (HEADER + 4 * leavenatts as usize).next_multiple_of(8);
        let t = copy(source, n);
        (*t).t_info = n as u16;
        t
    }
}

/// nbtutils.c's _bt_keep_natts_fast: the first key attribute whose images
/// differ, past the last when none does.
#[no_mangle]
pub unsafe extern "C-unwind" fn _bt_keep_natts_fast(
    rel: pg_sys::Relation,
    lastleft: pg_sys::IndexTuple,
    firstright: pg_sys::IndexTuple,
) -> c_int {
    // SAFETY: an open index.
    let n = unsafe { (*(*rel).rd_index).indnkeyatts } as usize;
    let (a, b) = (keys(lastleft, n), keys(firstright, n));
    (a.iter().zip(&b).take_while(|(x, y)| x == y).count() + 1) as c_int
}

/// nbtutils.c's _bt_truncate of plain tuples: firstright's distinguishing
/// key attributes, or all of them and lastleft's heap TID.
#[no_mangle]
pub unsafe extern "C-unwind" fn _bt_truncate(
    rel: pg_sys::Relation,
    lastleft: pg_sys::IndexTuple,
    firstright: pg_sys::IndexTuple,
    _itup_key: pg_sys::BTScanInsert,
) -> pg_sys::IndexTuple {
    assert_plain(lastleft);
    assert_plain(firstright);
    // SAFETY: an open index and two of its tuples.
    unsafe {
        let nkeyatts = (*(*rel).rd_index).indnkeyatts as c_int;
        let keepnatts = _bt_keep_natts_fast(rel, lastleft, firstright);
        let pivot = index_truncate_tuple((*rel).rd_att, firstright, keepnatts.min(nkeyatts));
        if keepnatts <= nkeyatts {
            set_natts(pivot, keepnatts as u16, false);
            return pivot;
        }
        let at = size(pivot).next_multiple_of(8);
        let newsize = at + 8;
        let tidpivot = copy(pivot, newsize);
        libc::free(pivot.cast());
        (*tidpivot).t_info = ((*tidpivot).t_info & !INDEX_SIZE_MASK) | newsize as u16;
        set_natts(tidpivot, nkeyatts as u16, true);
        *tidpivot
            .cast::<u8>()
            .add(newsize - size_of::<pg_sys::ItemPointerData>())
            .cast::<pg_sys::ItemPointerData>() = (*lastleft).t_tid;
        tidpivot
    }
}

/// nbtree.h's BTreeTupleSetNAtts.
unsafe fn set_natts(t: pg_sys::IndexTuple, nkeyatts: u16, heaptid: bool) {
    // SAFETY: an index tuple.
    unsafe {
        (*t).t_info |= INDEX_ALT_TID_MASK;
        let natts = if heaptid {
            nkeyatts | BT_PIVOT_HEAP_TID_ATTR
        } else {
            nkeyatts
        };
        (*t).t_tid.ip_posid = natts;
    }
}

/// int.c's btint4cmp.
unsafe extern "C-unwind" fn btint4cmp(fcinfo: pg_sys::FunctionCallInfo) -> pg_sys::Datum {
    // SAFETY: two int4 arguments.
    let args = unsafe { (*fcinfo).args.as_slice(2) };
    let (a, b) = (args[0].value.value() as i32, args[1].value.value() as i32);
    pg_sys::Datum::from(a.cmp(&b) as i32)
}

/// oid.c's btoidcmp: unsigned.
unsafe extern "C-unwind" fn btoidcmp(fcinfo: pg_sys::FunctionCallInfo) -> pg_sys::Datum {
    // SAFETY: two oid arguments.
    let args = unsafe { (*fcinfo).args.as_slice(2) };
    let (a, b) = (args[0].value.value() as u32, args[1].value.value() as u32);
    pg_sys::Datum::from(a.cmp(&b) as i32)
}

/// nbtutils.c's _bt_mkscankey without a tuple: the order procedure of
/// each key column, its DESC and NULLS FIRST.
#[no_mangle]
pub unsafe extern "C-unwind" fn _bt_mkscankey(
    rel: pg_sys::Relation,
    itup: pg_sys::IndexTuple,
) -> pg_sys::BTScanInsert {
    assert!(itup.is_null(), "pg_mock: a scan key without a tuple");
    // SAFETY: an open B-tree index; all-zero is a valid insertion scan key.
    unsafe {
        let n = (*(*rel).rd_index).indnkeyatts as usize;
        let key = libc::calloc(1, size_of::<pg_sys::BTScanInsertData>())
            .cast::<pg_sys::BTScanInsertData>();
        (*key).heapkeyspace = true;
        (*key).keysz = n as c_int;
        for i in 0..n {
            let sk = &mut (*key).scankeys[i];
            let option = *(*rel).rd_indoption.add(i) as c_int;
            sk.sk_flags = option << pg_sys::SK_BT_INDOPTION_SHIFT;
            sk.sk_attno = (i + 1) as pg_sys::AttrNumber;
            sk.sk_collation = *(*rel).rd_indcollation.add(i);
            sk.sk_func.fn_oid = index_getprocid(rel, sk.sk_attno, pg_sys::BTORDER_PROC as u16);
            sk.sk_func.fn_addr = Some(if sk.sk_func.fn_oid == Oid::from(BTOIDCMP) {
                btoidcmp
            } else {
                btint4cmp
            });
            sk.sk_func.fn_nargs = 2;
            sk.sk_func.fn_strict = true;
        }
        key
    }
}

/// int4's btequalimage: every key is equal exactly when its image is.
#[no_mangle]
pub extern "C-unwind" fn _bt_allequalimage(_rel: pg_sys::Relation, _debugmessage: bool) -> bool {
    EXPRESSION_KEY.get().is_none()
}

/// nbtpage.c's _bt_pageinit.
#[no_mangle]
pub unsafe extern "C-unwind" fn _bt_pageinit(page: pg_sys::Page, size: usize) {
    // SAFETY: a page of `size` bytes.
    unsafe { super::page::PageInit(page, size, size_of::<pg_sys::BTPageOpaqueData>()) }
}

/// nbtpage.c's _bt_initmetapage.
#[no_mangle]
pub unsafe extern "C-unwind" fn _bt_initmetapage(
    page: pg_sys::Page,
    rootbknum: pg_sys::BlockNumber,
    level: u32,
    allequalimage: bool,
) {
    // SAFETY: a page of BLCKSZ bytes.
    unsafe {
        _bt_pageinit(page, pg_sys::BLCKSZ as usize);
        let header = page.cast::<pg_sys::PageHeaderData>();
        let meta = page
            .cast::<u8>()
            .add(size_of::<pg_sys::PageHeaderData>().next_multiple_of(8))
            .cast::<pg_sys::BTMetaPageData>();
        *meta = pg_sys::BTMetaPageData {
            btm_magic: pg_sys::BTREE_MAGIC,
            btm_version: pg_sys::BTREE_VERSION,
            btm_root: rootbknum,
            btm_level: level,
            btm_fastroot: rootbknum,
            btm_fastlevel: level,
            btm_last_cleanup_num_delpages: 0,
            btm_last_cleanup_num_heap_tuples: -1.0,
            btm_allequalimage: allequalimage,
        };
        let opaque = page
            .cast::<u8>()
            .add((*header).pd_special as usize)
            .cast::<pg_sys::BTPageOpaqueData>();
        (*opaque).btpo_flags = pg_sys::BTP_META as u16;
        (*header).pd_lower = (meta.add(1).cast::<u8>().offset_from(page.cast::<u8>())) as u16;
    }
}

/// nbtdedup.c's _bt_dedup_start_pending of a plain tuple.
#[no_mangle]
pub unsafe extern "C-unwind" fn _bt_dedup_start_pending(
    state: pg_sys::BTDedupState,
    base: pg_sys::IndexTuple,
    baseoff: pg_sys::OffsetNumber,
) {
    assert_plain(base);
    // SAFETY: a dedup state with room for its heap TIDs.
    unsafe {
        let s = &mut *state;
        *s.htids = (*base).t_tid;
        s.nhtids = 1;
        s.basetupsize = size(base);
        s.nitems = 1;
        s.base = base;
        s.baseoff = baseoff;
        s.phystupsize = size(base).next_multiple_of(8) + size_of::<pg_sys::ItemIdData>();
        s.intervals[s.nintervals as usize].baseoff = baseoff;
    }
}

/// nbtdedup.c's _bt_dedup_save_htid of a plain tuple.
#[no_mangle]
pub unsafe extern "C-unwind" fn _bt_dedup_save_htid(
    state: pg_sys::BTDedupState,
    itup: pg_sys::IndexTuple,
) -> bool {
    assert_plain(itup);
    // SAFETY: as above.
    unsafe {
        let s = &mut *state;
        let merged = (s.basetupsize
            + (s.nhtids as usize + 1) * size_of::<pg_sys::ItemPointerData>())
        .next_multiple_of(8);
        if merged > s.maxpostingsize {
            if s.nhtids > 50 {
                s.nmaxitems += 1;
            }
            return false;
        }
        s.nitems += 1;
        *s.htids.add(s.nhtids as usize) = (*itup).t_tid;
        s.nhtids += 1;
        s.phystupsize += size(itup).next_multiple_of(8) + size_of::<pg_sys::ItemIdData>();
        true
    }
}

/// Checksums are off (DataChecksumsEnabled).
#[no_mangle]
pub extern "C-unwind" fn PageSetChecksumInplace(_page: pg_sys::Page, _blkno: pg_sys::BlockNumber) {}

/// No progress is reported.
#[no_mangle]
pub extern "C-unwind" fn pgstat_progress_update_param(_index: c_int, _val: i64) {}

/// The ERROR `tuplesort_begin_index_btree` raises.
pub const SPOOL_BEGUN: &str = "pg_mock: pg_bulkload's spool of a B-tree index begun";

/// tuplesort.c's tuplesort_begin_index_btree, the first call of pg_bulkload's
/// BUFFERED writer into PostgreSQL's sort for each B-tree index it spools
/// (lib/pg_btree.c, IndexSpoolBegin): no test goes on into that sort, so the
/// load stops here with an ERROR.
#[no_mangle]
pub extern "C-unwind" fn tuplesort_begin_index_btree() -> ! {
    super::elog::throw(
        pgrx::PgSqlErrorCode::ERRCODE_INTERNAL_ERROR,
        SPOOL_BEGUN.into(),
    )
}
