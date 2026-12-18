//! The TOAST table of a table whose last column is text (`Table::toasted`):
//! its relcache entry as relcache.c builds it, and toast_helper.c's steps
//! of heap_toast_insert_or_update, over values that do not compress (as
//! pglz finds no savings in the random text of tests/data/texts.csv).  It
//! lists its index and, with `Table::invalid_toast_index`, the invalid one a
//! failed REINDEX CONCURRENTLY of it leaves, ready or not.

use std::collections::HashSet;
use std::ffi::{c_char, c_int};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use pgrx::pg_sys::{self, Oid};

use super::rel::{Table, DATABASE, INT4, TABLE};

/// The TOAST table's OID and relfilenumber.
pub const TOAST: u32 = 16386;
/// Its index's OID, and its relfilenumber until the load gives it a new one.
pub const TOAST_INDEX: u32 = 16388;
/// The OID and relfilenumber of the invalid index `pg_toast_<table>_index_ccnew`.
pub const TOAST_INDEX_CCNEW: u32 = 16392;
/// Its index and the invalid one, in RelationGetIndexList's order.
pub const TOAST_INDEXES: [u32; 2] = [TOAST_INDEX, TOAST_INDEX_CCNEW];
const OID: u32 = 26;
const BYTEA: u32 = 17;
/// pg_toast's OID.
pub const PG_TOAST_NAMESPACE: u32 = 99;

/// The relcache entry, built at the first table_open.
static ENTRY: Mutex<usize> = Mutex::new(0);
/// Its indexes' relcache entries, built at their first index_open.
static INDEX_ENTRIES: Mutex<[usize; 2]> = Mutex::new([0; 2]);
/// Its indexes' relfilenumbers in their pg_class rows once a load gave them
/// new ones (0: their OIDs), for a backend that builds the entries later.
static INDEX_RELFILENUMBERS: Mutex<[u32; 2]> = Mutex::new([0; 2]);

/// A new table: its indexes' rows have their first relfilenumbers.
pub fn forget_relfilenumbers() {
    *INDEX_RELFILENUMBERS.lock().unwrap() = [0; 2];
}

/// RelationSetNewRelfilenumber of the index `relid`: its row's new
/// relfilenumber, if it is one of the TOAST table's.
pub fn note_relfilenumber(relid: Oid, relfilenumber: Oid) {
    if let Some(i) = TOAST_INDEXES
        .iter()
        .position(|&oid| relid == Oid::from(oid))
    {
        INDEX_RELFILENUMBERS.lock().unwrap()[i] = relfilenumber.to_u32();
    }
}

/// relcache.c's invalidation: the next table_open or index_open builds the
/// entry anew.
pub fn forget_entry() {
    *ENTRY.lock().unwrap() = 0;
    *INDEX_ENTRIES.lock().unwrap() = [0; 2];
}

/// `Table::invalid_toast_index`: whether the invalid index is ready, if the
/// TOAST table has one.
fn invalid_index() -> Option<bool> {
    TABLE
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|t| t.invalid_toast_index)
}

/// How many of `TOAST_INDEXES` the TOAST table has: the invalid one only
/// with `Table::invalid_toast_index`.
fn listed() -> usize {
    1 + usize::from(invalid_index().is_some())
}

/// RelationGetIndexList of the TOAST table: an OID List of its indexes.
pub fn index_list() -> *mut pg_sys::List {
    super::index::oid_list(&TOAST_INDEXES[..listed()])
}

/// The relcache entry of the TOAST table's index `relid`, the same pointer
/// at every open (unique on chunk_id and chunk_seq, as create_toast_table
/// makes it); `None` for another relation, the invalid index too when the
/// TOAST table has none.
pub fn index_entry(relid: Oid) -> Option<pg_sys::Relation> {
    let i = TOAST_INDEXES
        .into_iter()
        .take(listed())
        .position(|oid| relid == Oid::from(oid))?;
    let ready = invalid_index() == Some(true);
    let mut e = INDEX_ENTRIES.lock().unwrap();
    if e[i] == 0 {
        let table = TABLE.lock().unwrap().as_ref().expect("a table").oid;
        let name = format!("pg_toast_{table}_index{}", ["", "_ccnew"][i]);
        e[i] = super::index::btree_entry(
            TOAST_INDEXES[i],
            &name,
            PG_TOAST_NAMESPACE,
            entry(),
            &[
                ("chunk_id", OID, super::index::OID_BTREE_FAM),
                ("chunk_seq", INT4, super::index::INTEGER_BTREE_FAM),
            ],
            true,
            i == 0,
            i == 0 || ready,
        ) as usize;
        let relfilenumber = INDEX_RELFILENUMBERS.lock().unwrap()[i];
        if relfilenumber != 0 {
            // SAFETY: the entry just built.
            unsafe {
                let r = &mut *(e[i] as pg_sys::Relation);
                r.rd_locator.relNumber = Oid::from(relfilenumber);
                (*r.rd_rel).relfilenode = Oid::from(relfilenumber);
            }
        }
    }
    Some(e[i] as pg_sys::Relation)
}

fn build_entry(t: &Table) -> pg_sys::Relation {
    let desc = super::rel::CreateTemplateTupleDesc(3);
    super::rel::init_int4(desc, 0, "chunk_id");
    // SAFETY: the attribute just made.
    unsafe { (*super::rel::attr(desc, 0)).atttypid = Oid::from(OID) };
    super::rel::init_int4(desc, 1, "chunk_seq");
    super::rel::init_varlena(desc, 2, "chunk_data", BYTEA, b'p');
    // SAFETY: all-zero is a valid relcache entry and pg_class row to fill.
    unsafe {
        (*desc).tdtypeid = Oid::from(TOAST + 1);
        let class = libc::calloc(1, size_of::<pg_sys::FormData_pg_class>())
            .cast::<pg_sys::FormData_pg_class>();
        (*class).oid = Oid::from(TOAST);
        (*class).relname = super::rel::name_data(&name(t));
        (*class).relnamespace = Oid::from(PG_TOAST_NAMESPACE);
        (*class).relfilenode = Oid::from(TOAST);
        (*class).relpersistence = t.persistence as c_char;
        (*class).relkind = pg_sys::RELKIND_TOASTVALUE as c_char;
        (*class).relnatts = 3;
        (*class).relam = pg_sys::HEAP_TABLE_AM_OID;
        let rel = libc::calloc(1, size_of::<pg_sys::RelationData>()).cast::<pg_sys::RelationData>();
        (*rel).rd_id = Oid::from(TOAST);
        (*rel).rd_rel = class;
        (*rel).rd_att = desc;
        (*rel).rd_locator = pg_sys::RelFileLocator {
            spcOid: pg_sys::DEFAULTTABLESPACE_OID,
            dbOid: Oid::from(DATABASE),
            relNumber: Oid::from(TOAST),
        };
        let table = super::rel::entry();
        (*rel).rd_backend = (*table).rd_backend;
        (*rel).rd_islocaltemp = (*table).rd_islocaltemp;
        (*rel).rd_refcnt = 1;
        (*rel).rd_isvalid = true;
        (*rel).rd_createSubid = t.created_subid;
        rel
    }
}

/// The TOAST table's name, as pg_class has it.
pub fn name(t: &Table) -> String {
    format!("pg_toast_{}", t.oid)
}

/// The TOAST table's relcache entry, the same pointer at every open.
pub fn entry() -> pg_sys::Relation {
    let mut e = ENTRY.lock().unwrap();
    if *e == 0 {
        let t = TABLE.lock().unwrap();
        *e = build_entry(t.as_ref().expect("a table")) as usize;
    }
    *e as pg_sys::Relation
}

/// The pages of the TOAST table's file (a temporary table's: the test's
/// backend's), from the data directory the process works in.
pub fn pages() -> Vec<Vec<u8>> {
    let temp = TABLE.lock().unwrap().as_ref().is_some_and(|t| t.temp());
    let backend = if temp { "t0_" } else { "" };
    let path = format!("base/{DATABASE}/{backend}{TOAST}");
    let bytes =
        std::fs::read(&path).unwrap_or_else(|e| panic!("the TOAST table's file {path}: {e}"));
    bytes
        .chunks(pg_sys::BLCKSZ as usize)
        .map(<[u8]>::to_vec)
        .collect()
}

/// The TOAST table's chunks, (chunk_id, chunk_seq): none twice.
pub fn chunks() -> HashSet<(u32, u32)> {
    let mut chunks = HashSet::new();
    for page in pages() {
        for data in super::page::tuple_data(&page) {
            let int = |at: usize| u32::from_ne_bytes(data[at..at + 4].try_into().unwrap());
            assert!(chunks.insert((int(0), int(4))), "a chunk of two values");
        }
    }
    chunks
}

#[no_mangle]
pub extern "C-unwind" fn toast_get_valid_index(toastoid: Oid, _lock: c_int) -> Oid {
    assert_eq!(toastoid, Oid::from(TOAST));
    Oid::from(TOAST_INDEX)
}

/// varsup.c's OID counter, one for every process: shared memory mapped
/// before any worker is forked (xact.rs `start_backend`).  `state`'s low 32
/// bits: the next OID; its high 32: 1 more than the OIDs to hand out before
/// the counter is at `wrap_to` (`wrap_oid_counter`), 0 for none.
pub struct OidCounter {
    state: AtomicU64,
    wrap_to: AtomicU32,
}

/// The OID counter, mapped at the first call, past the mock's catalog OIDs.
pub fn oid_counter() -> &'static OidCounter {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    if COUNTER.load(Ordering::Acquire) == 0 {
        // SAFETY: an anonymous shared mapping, zeroed.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size_of::<OidCounter>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED);
        // SAFETY: the mapping just made.
        unsafe { &*p.cast::<OidCounter>() }
            .state
            .store(20000, Ordering::Relaxed);
        COUNTER.store(p as usize, Ordering::Release);
    }
    // SAFETY: the mapping, never unmapped.
    unsafe { &*(COUNTER.load(Ordering::Acquire) as *const OidCounter) }
}

/// The OID the counter hands out next.
pub fn next_oid() -> u32 {
    oid_counter().state.load(Ordering::Relaxed) as u32
}

/// Other sessions taking the rest of the 2^32 OIDs while a load runs: after
/// the counter's next `after` OIDs, it is at `to`.
pub fn wrap_oid_counter(after: u32, to: u32) {
    let c = oid_counter();
    c.wrap_to.store(to, Ordering::Relaxed);
    let next = c.state.load(Ordering::Relaxed) & u64::from(u32::MAX);
    c.state
        .store((u64::from(after + 1) << 32) | next, Ordering::Relaxed);
}

/// varsup.c's GetNewObjectId: the counter's next OID; after 2^32 - 1 the
/// counter goes on from FirstNormalObjectId.
#[no_mangle]
pub extern "C-unwind" fn GetNewObjectId() -> Oid {
    let c = oid_counter();
    let to = u64::from(c.wrap_to.load(Ordering::Relaxed));
    // the OID out of a state, and the state after it
    let take = |s: u64| {
        let oid = if s >> 32 == 1 {
            to
        } else {
            s & u64::from(u32::MAX)
        };
        let next = if oid == u64::from(u32::MAX) {
            u64::from(pg_sys::FirstNormalObjectId)
        } else {
            oid + 1
        };
        (oid, ((s >> 32).saturating_sub(1) << 32) | next)
    };
    let s = c
        .state
        .update(Ordering::Relaxed, Ordering::Relaxed, |s| take(s).1);
    Oid::from(take(s).0 as u32)
}

/// toast_helper.c's toast_tuple_init for an INSERT: a NULL or a by-value
/// column is ignored, a PLAIN one too; a varlena's size is noted.  An
/// external value in the new tuple is left out.
#[no_mangle]
pub unsafe extern "C-unwind" fn toast_tuple_init(ttc: *mut pg_sys::ToastTupleContext) {
    // SAFETY: a context with an entry per attribute of its relation.
    unsafe {
        let ttc = &mut *ttc;
        let desc = (*ttc.ttc_rel).rd_att;
        assert!(ttc.ttc_oldvalues.is_null(), "pg_mock: an INSERT");
        ttc.ttc_flags = 0;
        for i in 0..(*desc).natts as usize {
            let a = &*super::rel::attr(desc, i);
            let info = &mut *ttc.ttc_attr.add(i);
            info.tai_colflags = 0;
            info.tai_oldexternal = std::ptr::null_mut();
            info.tai_compression = a.attcompression;
            if *ttc.ttc_isnull.add(i) {
                info.tai_colflags |= pg_sys::TOASTCOL_IGNORE as u8;
                ttc.ttc_flags |= pg_sys::TOAST_HAS_NULLS as u8;
                continue;
            }
            if a.attlen != -1 {
                info.tai_colflags |= pg_sys::TOASTCOL_IGNORE as u8;
                continue;
            }
            if a.attstorage as u8 == b'p' {
                info.tai_colflags |= pg_sys::TOASTCOL_IGNORE as u8;
            }
            let p = (*ttc.ttc_values.add(i)).cast_mut_ptr::<u8>();
            assert_ne!(*p, 0x01, "pg_mock: no external value in a new tuple");
            info.tai_size = super::tuple::varsize_any(p) as i32;
        }
    }
}

/// toast_helper.c's toast_tuple_find_biggest_attribute.
#[no_mangle]
pub unsafe extern "C-unwind" fn toast_tuple_find_biggest_attribute(
    ttc: *mut pg_sys::ToastTupleContext,
    for_compression: bool,
    check_main: bool,
) -> c_int {
    let mut skip = pg_sys::TOASTCOL_IGNORE as u8;
    if for_compression {
        skip |= pg_sys::TOASTCOL_INCOMPRESSIBLE as u8;
    }
    let mut biggest = -1;
    // MAXALIGN(TOAST_POINTER_SIZE)
    let mut biggest_size = (2 + size_of::<pg_sys::varatt_external>()).next_multiple_of(8) as i32;
    // SAFETY: as toast_tuple_init.
    unsafe {
        let ttc = &*ttc;
        let desc = (*ttc.ttc_rel).rd_att;
        for i in 0..(*desc).natts as usize {
            let a = &*super::rel::attr(desc, i);
            let info = &*ttc.ttc_attr.add(i);
            if info.tai_colflags & skip != 0 {
                continue;
            }
            let p = (*ttc.ttc_values.add(i)).cast_mut_ptr::<u8>();
            if *p == 0x01 || (for_compression && *p & 0x03 == 0x02) {
                continue;
            }
            let storage = a.attstorage as u8;
            if check_main && storage != b'm' {
                continue;
            }
            if !check_main && storage != b'x' && storage != b'e' {
                continue;
            }
            if info.tai_size > biggest_size {
                biggest = i as c_int;
                biggest_size = info.tai_size;
            }
        }
    }
    biggest
}

/// toast_helper.c's toast_tuple_try_compression of a value that does not
/// compress: marked incompressible.
#[no_mangle]
pub unsafe extern "C-unwind" fn toast_tuple_try_compression(
    ttc: *mut pg_sys::ToastTupleContext,
    attribute: c_int,
) {
    // SAFETY: as toast_tuple_init.
    unsafe {
        (*(*ttc).ttc_attr.add(attribute as usize)).tai_colflags |=
            pg_sys::TOASTCOL_INCOMPRESSIBLE as u8;
    }
}

/// toast_helper.c's toast_tuple_cleanup of an INSERT: the values it made
/// freed (no old external value to delete).
#[no_mangle]
pub unsafe extern "C-unwind" fn toast_tuple_cleanup(ttc: *mut pg_sys::ToastTupleContext) {
    // SAFETY: as toast_tuple_init.
    unsafe {
        let ttc = &*ttc;
        assert_eq!(
            ttc.ttc_flags & pg_sys::TOAST_NEEDS_DELETE_OLD as u8,
            0,
            "pg_mock: an INSERT"
        );
        if ttc.ttc_flags & pg_sys::TOAST_NEEDS_FREE as u8 == 0 {
            return;
        }
        for i in 0..(*(*ttc.ttc_rel).rd_att).natts as usize {
            if (*ttc.ttc_attr.add(i)).tai_colflags & pg_sys::TOASTCOL_NEEDS_FREE as u8 != 0 {
                super::memory::pfree((*ttc.ttc_values.add(i)).cast_mut_ptr());
            }
        }
    }
}
