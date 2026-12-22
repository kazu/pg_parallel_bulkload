//! The catalog and relcache of one table of int4 columns, and the namespace
//! lookups pg_bulkload's OUTPUT goes through.

use std::ffi::{c_char, c_int, CStr};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

use pgrx::pg_sys::{self, Oid};

pub const DATABASE: u32 = 5;
pub const NAMESPACE: u32 = 2200;
pub const INT4: u32 = 23;
pub const TEXT: u32 = 25;

/// The table a test loads into.
pub struct Table {
    pub oid: u32,
    pub name: String,
    pub columns: Vec<String>,
    /// SubTransactionIds of relcache.c: the table was created, or given a new
    /// relfilenumber (TRUNCATE), in this subtransaction
    pub created_subid: u32,
    pub new_relfilenumber_subid: u32,
    pub relfilenumber: u32,
    /// pg_class.relpersistence; a temporary table's files are its backend's,
    /// `t<proc>_<relfilenumber>`
    pub persistence: u8,
    /// a B-tree index on the first column (index.rs), unique or not, and
    /// with that column again as an INCLUDE column or not
    pub indexed: bool,
    pub unique: bool,
    pub include: bool,
    /// the last column is text, stored EXTENDED, with a TOAST table
    /// (toast.rs)
    pub toasted: bool,
    /// the TOAST table lists, beside its index, the invalid one a failed
    /// REINDEX CONCURRENTLY of it leaves (toast.rs), ready (`Some(true)`)
    /// or not; else its index only
    pub invalid_toast_index: Option<bool>,
}

impl Table {
    pub fn temp(&self) -> bool {
        self.persistence == pg_sys::RELPERSISTENCE_TEMP
    }
}

/// lmgr's ProcNumberForTempRelations: the leader's in a parallel worker,
/// else the process's own (its PGPROC's index).
pub fn proc_number_for_temp_relations() -> pg_sys::ProcNumber {
    // SAFETY: the variables' storage (mod.rs), set by parallel.rs.
    unsafe {
        if pg_sys::ParallelLeaderProcNumber != pg_sys::INVALID_PROC_NUMBER {
            pg_sys::ParallelLeaderProcNumber
        } else {
            pg_sys::MyProc.offset_from((*pg_sys::ProcGlobal).allProcs) as pg_sys::ProcNumber
        }
    }
}

pub static TABLE: Mutex<Option<Table>> = Mutex::new(None);
/// The relcache entry, built at the first table_open.
static ENTRY: Mutex<usize> = Mutex::new(0);

pub fn set_table(table: Table) {
    let own = table.created_subid != 0 || table.new_relfilenumber_subid != 0;
    let r = row();
    r.xmin.store(
        if own {
            super::xact::XID.into_inner()
        } else {
            0
        },
        Ordering::Release,
    );
    r.combo_cid.store(-1, Ordering::Release);
    *TABLE.lock().unwrap() = Some(table);
    *ENTRY.lock().unwrap() = 0;
    super::index::forget_entry();
    super::toast::forget_entry();
    super::toast::forget_relfilenumbers();
}

/// relcache.c's invalidation: the next table_open builds the entry anew.
pub fn forget_entry() {
    *ENTRY.lock().unwrap() = 0;
}

/// The table's row in pg_class, as every process reads it: shared memory
/// mapped before any worker is forked.  `xmin`: the transaction that
/// inserted or last updated it, while it runs (0: committed); `combo_cid`:
/// the combo command ID of its version before that update (-1: none).
#[repr(C)]
struct CatalogRow {
    xmin: AtomicU32,
    combo_cid: AtomicI32,
}

fn row() -> &'static CatalogRow {
    static ROW: AtomicUsize = AtomicUsize::new(0);
    if ROW.load(Ordering::Acquire) == 0 {
        // SAFETY: an anonymous shared mapping, zeroed.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size_of::<CatalogRow>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED);
        ROW.store(p as usize, Ordering::Release);
    }
    // SAFETY: the mapping, never unmapped.
    unsafe { &*(ROW.load(Ordering::Acquire) as *const CatalogRow) }
}

/// heapam_visibility.c for the table's pg_class row: a row of a transaction
/// in progress is seen in that transaction alone, and reading its previous
/// version takes the combo command ID's (cmin, cmax) from the process's
/// combo CID state (GetRealCmin reads past it otherwise).
fn check_visible(relid: Oid) {
    let r = row();
    let xmin = r.xmin.load(Ordering::Acquire);
    let current = super::xact::current().map_or(0, |x| x.into_inner());
    if xmin != 0 && xmin != current {
        super::elog::throw(
            pgrx::PgSqlErrorCode::ERRCODE_INTERNAL_ERROR,
            format!("could not open relation with OID {}", relid.to_u32()),
        );
    }
    let combo_cid = r.combo_cid.load(Ordering::Acquire);
    if combo_cid >= 0 && !super::xact::knows_combo_cid(combo_cid as u32) {
        super::elog::throw(
            pgrx::PgSqlErrorCode::ERRCODE_INTERNAL_ERROR,
            format!(
                "pg_mock: combo command ID {combo_cid} is not in this process's combo CID state"
            ),
        );
    }
}

/// The transaction updates the table's row (inserted in it, a combo command
/// ID on the old version).
fn update_row() {
    let r = row();
    r.xmin
        .store(super::xact::XID.into_inner(), Ordering::Release);
    r.combo_cid
        .store(super::xact::new_combo_cid() as i32, Ordering::Release);
}

/// When the leader opens the indexes for their builds after the workers
/// loaded (its first RelationGetIndexList once workers are registered, from
/// ExecOpenIndices), it updates the table's row, as the indexes' new
/// relfilenumbers update their rows.
static CHANGE_AT_MERGE: AtomicBool = AtomicBool::new(false);

pub fn change_row_at_merge() {
    CHANGE_AT_MERGE.store(true, Ordering::Relaxed);
}

fn with_table<R>(f: impl FnOnce(&mut Table) -> R) -> R {
    f(TABLE.lock().unwrap().as_mut().expect("a table"))
}

fn cstr_to(s: *const c_char) -> String {
    // SAFETY: a NUL-terminated string.
    unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
}

pub fn name_data(s: &str) -> pg_sys::NameData {
    // SAFETY: all-zero is an empty name.
    let mut n: pg_sys::NameData = unsafe { std::mem::zeroed() };
    for (d, b) in n.data.iter_mut().zip(s.bytes()) {
        *d = b as c_char;
    }
    n
}

/// tupdesc.c's CreateTemplateTupleDesc: the compact attributes, then the
/// pg_attribute rows (TupleDescAttr).
#[no_mangle]
pub extern "C-unwind" fn CreateTemplateTupleDesc(natts: c_int) -> pg_sys::TupleDesc {
    let n = natts as usize;
    let bytes = size_of::<pg_sys::TupleDescData>()
        + n * (size_of::<pg_sys::CompactAttribute>() + size_of::<pg_sys::FormData_pg_attribute>());
    // SAFETY: zeroed room for the header and both arrays.
    unsafe {
        let d = libc::calloc(1, bytes).cast::<pg_sys::TupleDescData>();
        (*d).natts = natts;
        (*d).tdtypeid = pg_sys::RECORDOID;
        (*d).tdtypmod = -1;
        (*d).tdrefcount = -1;
        d
    }
}

/// `TupleDescAttr(desc, i)`.
pub fn attr(desc: pg_sys::TupleDesc, i: usize) -> *mut pg_sys::FormData_pg_attribute {
    // SAFETY: a TupleDesc of CreateTemplateTupleDesc's layout.
    unsafe {
        let n = (*desc).natts as usize;
        (*desc)
            .compact_attrs
            .as_mut_ptr()
            .add(n)
            .cast::<pg_sys::FormData_pg_attribute>()
            .add(i)
    }
}

/// populate_compact_attribute.
#[no_mangle]
pub extern "C-unwind" fn populate_compact_attribute(desc: pg_sys::TupleDesc, attnum: c_int) {
    let a = attr(desc, attnum as usize);
    // SAFETY: an attribute of `desc` and its compact twin.
    unsafe {
        let c = &mut *(*desc).compact_attrs.as_mut_ptr().add(attnum as usize);
        c.attcacheoff = -1;
        c.attlen = (*a).attlen;
        c.attbyval = (*a).attbyval;
        c.set_attispackable((*a).attstorage != b'p' as c_char);
        c.set_atthasmissing((*a).atthasmissing);
        c.set_attisdropped((*a).attisdropped);
        c.set_attgenerated((*a).attgenerated != 0);
        c.attnullability = if (*a).attnotnull { b'v' } else { b'f' } as c_char;
        c.attalignby = match (*a).attalign as u8 {
            b'c' => 1,
            b's' => 2,
            b'i' => 4,
            _ => 8,
        };
    }
}

/// An int4 column, as TupleDescInitEntry and the type cache make it.
pub fn init_int4(desc: pg_sys::TupleDesc, i: usize, name: &str) {
    let a = attr(desc, i);
    // SAFETY: an attribute of `desc`.
    unsafe {
        (*a).attname = name_data(name);
        (*a).atttypid = Oid::from(INT4);
        (*a).attlen = 4;
        (*a).attnum = (i + 1) as i16;
        (*a).atttypmod = -1;
        (*a).attbyval = true;
        (*a).attalign = b'i' as c_char;
        (*a).attstorage = b'p' as c_char;
        (*a).attislocal = true;
    }
    populate_compact_attribute(desc, i as c_int);
}

/// A varlena column of type `typid`, stored as `storage` (attstorage).
pub fn init_varlena(desc: pg_sys::TupleDesc, i: usize, name: &str, typid: u32, storage: u8) {
    init_int4(desc, i, name);
    let a = attr(desc, i);
    // SAFETY: an attribute of `desc`.
    unsafe {
        (*a).atttypid = Oid::from(typid);
        (*a).attlen = -1;
        (*a).attbyval = false;
        (*a).attstorage = storage as c_char;
    }
    populate_compact_attribute(desc, i as c_int);
}

fn build_entry(t: &Table) -> pg_sys::Relation {
    let desc = CreateTemplateTupleDesc(t.columns.len() as c_int);
    for (i, c) in t.columns.iter().enumerate() {
        if t.toasted && i + 1 == t.columns.len() {
            init_varlena(desc, i, c, TEXT, b'x');
        } else {
            init_int4(desc, i, c);
        }
    }
    // SAFETY: all-zero is a valid relcache entry and pg_class row to fill.
    unsafe {
        (*desc).tdtypeid = Oid::from(t.oid + 1);
        let class = libc::calloc(1, size_of::<pg_sys::FormData_pg_class>())
            .cast::<pg_sys::FormData_pg_class>();
        (*class).oid = Oid::from(t.oid);
        (*class).relname = name_data(&t.name);
        (*class).relnamespace = Oid::from(NAMESPACE);
        (*class).relfilenode = Oid::from(t.relfilenumber);
        (*class).relpersistence = t.persistence as c_char;
        (*class).relkind = pg_sys::RELKIND_RELATION as c_char;
        (*class).relnatts = t.columns.len() as i16;
        (*class).relam = pg_sys::HEAP_TABLE_AM_OID;
        if t.toasted {
            (*class).reltoastrelid = Oid::from(super::toast::TOAST);
        }
        let rel = libc::calloc(1, size_of::<pg_sys::RelationData>()).cast::<pg_sys::RelationData>();
        (*rel).rd_id = Oid::from(t.oid);
        (*rel).rd_rel = class;
        (*rel).rd_att = desc;
        (*rel).rd_locator = pg_sys::RelFileLocator {
            spcOid: pg_sys::DEFAULTTABLESPACE_OID,
            dbOid: Oid::from(DATABASE),
            relNumber: Oid::from(t.relfilenumber),
        };
        (*rel).rd_backend = if t.temp() {
            proc_number_for_temp_relations()
        } else {
            pg_sys::INVALID_PROC_NUMBER
        };
        (*rel).rd_islocaltemp = t.temp();
        (*rel).rd_refcnt = 1;
        (*rel).rd_isvalid = true;
        (*rel).rd_createSubid = t.created_subid;
        (*rel).rd_newRelfilelocatorSubid = t.new_relfilenumber_subid;
        rel
    }
}

/// The relcache entry of the table, the same pointer at every open.
pub fn entry() -> pg_sys::Relation {
    let mut e = ENTRY.lock().unwrap();
    if *e == 0 {
        *e = with_table(|t| build_entry(t)) as usize;
    }
    *e as pg_sys::Relation
}

fn check_oid(relid: Oid) {
    let oid = with_table(|t| t.oid);
    assert_eq!(relid, Oid::from(oid), "pg_mock: only table {oid} exists");
}

#[no_mangle]
pub extern "C-unwind" fn table_open(relid: Oid, _lockmode: c_int) -> pg_sys::Relation {
    if relid == Oid::from(super::toast::TOAST) && with_table(|t| t.toasted) {
        return super::toast::entry();
    }
    check_oid(relid);
    check_visible(relid);
    entry()
}

#[no_mangle]
pub extern "C-unwind" fn table_close(_rel: pg_sys::Relation, _lockmode: c_int) {}

#[no_mangle]
pub extern "C-unwind" fn relation_close(_rel: pg_sys::Relation, _lockmode: c_int) {}

/// regproc.c's stringToQualifiedNameList: String nodes split at the dots.
#[no_mangle]
pub unsafe extern "C-unwind" fn stringToQualifiedNameList(
    string: *const c_char,
    _escontext: *mut pg_sys::Node,
) -> *mut pg_sys::List {
    let name = cstr_to(string);
    if name == "public.numbers_rows" {
        super::elog::throw(
            pgrx::PgSqlErrorCode::ERRCODE_INTERNAL_ERROR,
            super::call::FUNCTION_SOURCE_BEGUN.into(),
        );
    }
    let names: Vec<String> = name.split('.').map(str::to_string).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    super::call::string_list(&refs)
}

/// namespace.c's makeRangeVarFromNameList.
#[no_mangle]
pub unsafe extern "C-unwind" fn makeRangeVarFromNameList(
    names: *const pg_sys::List,
) -> *mut pg_sys::RangeVar {
    // SAFETY: a List of String nodes.
    unsafe {
        let n = (*names).length as usize;
        let sval =
            |i: usize| (*((*(*names).elements.add(i)).ptr_value as *const pg_sys::String)).sval;
        let rv = libc::calloc(1, size_of::<pg_sys::RangeVar>()).cast::<pg_sys::RangeVar>();
        (*rv).type_ = pg_sys::NodeTag::T_RangeVar;
        (*rv).relname = sval(n - 1);
        if n > 1 {
            (*rv).schemaname = sval(n - 2);
        }
        (*rv).relpersistence = pg_sys::RELPERSISTENCE_PERMANENT as c_char;
        rv
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn RangeVarGetRelidExtended(
    relation: *const pg_sys::RangeVar,
    _lockmode: c_int,
    _flags: u32,
    _callback: pg_sys::RangeVarGetRelidCallback,
    _arg: *mut std::ffi::c_void,
) -> Oid {
    // SAFETY: a RangeVar.
    let name = cstr_to(unsafe { (*relation).relname });
    with_table(|t| {
        assert_eq!(name, t.name, "pg_mock: only table {} exists", t.name);
        Oid::from(t.oid)
    })
}

#[no_mangle]
pub extern "C-unwind" fn get_rel_name(relid: Oid) -> *mut c_char {
    if relid == Oid::from(super::toast::TOAST) && with_table(|t| t.toasted) {
        return super::memory::cstr(&with_table(|t| super::toast::name(t)));
    }
    check_oid(relid);
    super::memory::cstr(&with_table(|t| t.name.clone()))
}

#[no_mangle]
pub extern "C-unwind" fn get_rel_namespace(relid: Oid) -> Oid {
    check_oid(relid);
    Oid::from(NAMESPACE)
}

#[no_mangle]
pub extern "C-unwind" fn get_namespace_name(nspid: Oid) -> *mut c_char {
    assert_eq!(nspid, Oid::from(NAMESPACE));
    super::memory::cstr("public")
}

#[no_mangle]
pub extern "C-unwind" fn get_database_name(dbid: Oid) -> *mut c_char {
    assert_eq!(dbid, Oid::from(DATABASE));
    super::memory::cstr("postgres")
}

#[no_mangle]
pub unsafe extern "C-unwind" fn quote_qualified_identifier(
    qualifier: *const c_char,
    ident: *const c_char,
) -> *mut c_char {
    let q = if qualifier.is_null() {
        String::new()
    } else {
        format!("{}.", cstr_to(qualifier))
    };
    super::memory::cstr(&format!("{q}{}", cstr_to(ident)))
}

/// The table's indexes: its B-tree when it has one (index.rs), else none;
/// its TOAST table's (toast.rs).
#[no_mangle]
pub extern "C-unwind" fn RelationGetIndexList(relation: pg_sys::Relation) -> *mut pg_sys::List {
    // SAFETY: an open relation.
    if unsafe { (*relation).rd_id } == Oid::from(super::toast::TOAST) {
        return super::toast::index_list();
    }
    // SAFETY: the variable's storage (mod.rs): set in a worker's process.
    let leader = unsafe { pg_sys::MyBgworkerEntry }.is_null();
    if leader && super::parallel::registered() > 0 && CHANGE_AT_MERGE.swap(false, Ordering::Relaxed)
    {
        update_row();
    }
    super::index::index_list()
}

#[no_mangle]
pub extern "C-unwind" fn makeRangeVar(
    schemaname: *mut c_char,
    relname: *mut c_char,
    location: c_int,
) -> *mut pg_sys::RangeVar {
    // SAFETY: room for a RangeVar.
    unsafe {
        let rv = libc::calloc(1, size_of::<pg_sys::RangeVar>()).cast::<pg_sys::RangeVar>();
        (*rv).type_ = pg_sys::NodeTag::T_RangeVar;
        (*rv).schemaname = schemaname;
        (*rv).relname = relname;
        (*rv).inh = true;
        (*rv).relpersistence = pg_sys::RELPERSISTENCE_PERMANENT as c_char;
        (*rv).location = location;
        rv
    }
}

#[no_mangle]
pub extern "C-unwind" fn list_make1_impl(
    _t: pg_sys::NodeTag,
    datum1: pg_sys::ListCell,
) -> *mut pg_sys::List {
    // SAFETY: a pointer cell.
    super::call::list(vec![unsafe { datum1.ptr_value }])
}

/// tablecmds.c's ExecuteTruncate of the table: a new relfilenumber, made in
/// this subtransaction, as RelationSetNewRelfilenumber leaves the relcache.
#[no_mangle]
pub extern "C-unwind" fn ExecuteTruncate(_stmt: *mut pg_sys::TruncateStmt) {
    let (relfilenumber, created) = with_table(|t| {
        t.relfilenumber += 1;
        t.new_relfilenumber_subid = super::xact::SUBXID;
        (t.relfilenumber, t.created_subid != 0)
    });
    if created {
        update_row();
    } else {
        row()
            .xmin
            .store(super::xact::XID.into_inner(), Ordering::Release);
    }
    let e = *ENTRY.lock().unwrap();
    if e != 0 {
        let rel = e as pg_sys::Relation;
        // SAFETY: the relcache entry built here.
        unsafe {
            (*rel).rd_locator.relNumber = Oid::from(relfilenumber);
            (*(*rel).rd_rel).relfilenode = Oid::from(relfilenumber);
            (*rel).rd_newRelfilelocatorSubid = super::xact::SUBXID;
        }
    }
}

#[no_mangle]
pub extern "C-unwind" fn CommandCounterIncrement() {}

#[no_mangle]
pub extern "C-unwind" fn GetUserId() -> Oid {
    Oid::from(pg_sys::BOOTSTRAP_SUPERUSERID)
}

/// The superuser holds every privilege.
#[no_mangle]
pub extern "C-unwind" fn pg_class_aclmask(
    _table_oid: Oid,
    _roleid: Oid,
    mask: pg_sys::AclMode,
    _how: c_int,
) -> pg_sys::AclMode {
    mask
}

#[no_mangle]
pub extern "C-unwind" fn GetDatabaseEncoding() -> c_int {
    pg_sys::pg_enc::PG_UTF8 as c_int
}

#[no_mangle]
pub extern "C-unwind" fn LockRelation(_relation: pg_sys::Relation, _lockmode: c_int) {}

#[no_mangle]
pub extern "C-unwind" fn LockRelationOid(_relid: Oid, _lockmode: c_int) {}

#[no_mangle]
pub extern "C-unwind" fn UnlockRelationOid(_relid: Oid, _lockmode: c_int) {}

/// The relations whose blocks were counted, in order.
static SIZED: Mutex<Vec<Oid>> = Mutex::new(Vec::new());

/// The relations whose blocks were counted since the last call.
pub fn take_sized() -> Vec<Oid> {
    std::mem::take(&mut SIZED.lock().unwrap())
}

/// The blocks of a fork, from its file's size (smgrnblocks).
#[no_mangle]
pub unsafe extern "C-unwind" fn RelationGetNumberOfBlocksInFork(
    relation: pg_sys::Relation,
    fork_num: pg_sys::ForkNumber::Type,
) -> pg_sys::BlockNumber {
    // SAFETY: an open relation.
    let (l, backend) = unsafe { ((*relation).rd_locator, (*relation).rd_backend) };
    // SAFETY: as above.
    SIZED.lock().unwrap().push(unsafe { (*relation).rd_id });
    let path = super::file::GetRelationPath(l.dbOid, l.spcOid, l.relNumber, backend, fork_num);
    // SAFETY: a NUL-terminated path.
    let name = unsafe { CStr::from_ptr(path.str_.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    std::fs::metadata(name).map_or(0, |m| (m.len() / pg_sys::BLCKSZ as u64) as u32)
}

#[no_mangle]
pub extern "C-unwind" fn DataChecksumsEnabled() -> bool {
    false
}
