//! What a FILTER runs of PostgreSQL (pg_bulkload's FilterInit and
//! FilterTuple), for the one function `keep(integer, text)`: VOLATILE and
//! PARALLEL UNSAFE, so it runs in the leader (load.rs), returning its
//! arguments as a row of the table (texts.rs).  Its pg_proc and pg_language
//! rows (syscache.c), namespace.c's FuncnameGetCandidates, parse_type.c's
//! parseTypeString, aclchk.c, and the internal subtransaction (xact.c) and
//! function statistics (pgstat_function.c) FilterTuple calls it in.

use std::ffi::{c_char, c_int, CStr};
use std::sync::atomic::{AtomicU64, Ordering};

use pgrx::pg_sys::{self, Datum, Oid};

use super::rel::{name_data, INT4, NAMESPACE, TEXT};

/// The option of a load through `keep`.
pub const FILTER: &str = "FILTER=keep(integer, text)";
/// `keep`'s OID.
pub const KEEP: u32 = 16500;
/// The OID of `keep`'s language, plpgsql (not "sql": FilterInit).
const PLPGSQL: u32 = 13000;

/// The calls of `keep` in this process: a worker is a process of its own
/// (parallel.rs), so these are the leader's.
pub static CALLS: AtomicU64 = AtomicU64::new(0);

/// `keep`: its two arguments as a row of the table.
pub unsafe extern "C-unwind" fn keep(fcinfo: pg_sys::FunctionCallInfo) -> Datum {
    CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: two arguments; the table's descriptor has their two columns.
    unsafe {
        let args = (*fcinfo).args.as_slice(2);
        let values = [args[0].value, args[1].value];
        let isnull = [args[0].isnull, args[1].isnull];
        let desc = (*super::rel::entry()).rd_att;
        let tuple = super::tuple::heap_form_tuple(desc, values.as_ptr(), isnull.as_ptr());
        Datum::from((*tuple).t_data)
    }
}

/// `keep`'s pg_proc row.
fn proc() -> pg_sys::FormData_pg_proc {
    pg_sys::FormData_pg_proc {
        oid: Oid::from(KEEP),
        proname: name_data("keep"),
        pronamespace: Oid::from(NAMESPACE),
        prolang: Oid::from(PLPGSQL),
        prokind: b'f' as c_char,
        provolatile: pg_sys::PROVOLATILE_VOLATILE as c_char,
        proparallel: pg_sys::PROPARALLEL_UNSAFE as c_char,
        pronargs: 2,
        // SAFETY: the table's relcache entry.
        prorettype: unsafe { (*(*super::rel::entry()).rd_att).tdtypeid },
        ..Default::default()
    }
}

/// A catalog tuple whose data (GETSTRUCT) is `data`, in one allocation.
fn catalog_tuple<T>(data: T) -> pg_sys::HeapTuple {
    let hoff = std::mem::offset_of!(pg_sys::HeapTupleHeaderData, t_bits).next_multiple_of(8);
    // SAFETY: room for the HeapTupleData, the header and the data.
    unsafe {
        let size = size_of::<pg_sys::HeapTupleData>() + hoff + size_of::<T>();
        let tuple = libc::calloc(1, size).cast::<pg_sys::HeapTupleData>();
        let header = tuple.add(1).cast::<pg_sys::HeapTupleHeaderData>();
        (*header).t_hoff = hoff as u8;
        header.cast::<u8>().add(hoff).cast::<T>().write(data);
        (*tuple).t_len = (hoff + size_of::<T>()) as u32;
        (*tuple).t_data = header;
        tuple
    }
}

/// syscache.c's SearchSysCache of `keep`'s pg_proc row and its language's.
#[no_mangle]
pub extern "C-unwind" fn SearchSysCache(
    cache_id: c_int,
    key1: Datum,
    _key2: Datum,
    _key3: Datum,
    _key4: Datum,
) -> pg_sys::HeapTuple {
    let oid = key1.value() as u32;
    match cache_id {
        pg_sys::SysCacheIdentifier::PROCOID if oid == KEEP => catalog_tuple(proc()),
        pg_sys::SysCacheIdentifier::LANGOID if oid == PLPGSQL => {
            catalog_tuple(pg_sys::FormData_pg_language {
                oid: Oid::from(PLPGSQL),
                lanname: name_data("plpgsql"),
                ..Default::default()
            })
        }
        _ => panic!("pg_mock: keep's pg_proc row and its language's only"),
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn ReleaseSysCache(tuple: pg_sys::HeapTuple) {
    // SAFETY: a tuple of SearchSysCache, one allocation.
    unsafe { libc::free(tuple.cast()) }
}

/// namespace.c's FuncnameGetCandidates: `keep`.
#[no_mangle]
pub extern "C-unwind" fn FuncnameGetCandidates(
    _names: *mut pg_sys::List,
    nargs: c_int,
    _argnames: *mut pg_sys::List,
    _expand_variadic: bool,
    _expand_defaults: bool,
    _include_out_arguments: bool,
    _missing_ok: bool,
) -> pg_sys::FuncCandidateList {
    assert_eq!(nargs, 2, "pg_mock: keep(integer, text) only");
    // SAFETY: room for the candidate and its two argument types.
    unsafe {
        let size = size_of::<pg_sys::_FuncCandidateList>() + 2 * size_of::<Oid>();
        let c = libc::calloc(1, size).cast::<pg_sys::_FuncCandidateList>();
        (*c).oid = Oid::from(KEEP);
        (*c).nominalnargs = 2;
        (*c).nargs = 2;
        (*c).args
            .as_mut_slice(2)
            .copy_from_slice(&[Oid::from(INT4), Oid::from(TEXT)]);
        c
    }
}

/// parse_type.c's parseTypeString of `keep`'s argument types.
#[no_mangle]
pub unsafe extern "C-unwind" fn parseTypeString(
    s: *const c_char,
    typeid_p: *mut Oid,
    typmod_p: *mut i32,
    _escontext: *mut pg_sys::Node,
) -> bool {
    // SAFETY: a C string; the two results to set.
    unsafe {
        *typeid_p = Oid::from(match CStr::from_ptr(s).to_str().map(str::trim) {
            Ok("integer") => INT4,
            Ok("text") => TEXT,
            other => panic!("pg_mock: integer and text only, not {other:?}"),
        });
        *typmod_p = -1;
    }
    true
}

/// aclchk.c's object_aclcheck: the superuser may use and run all.
#[no_mangle]
pub extern "C-unwind" fn object_aclcheck(
    _classid: Oid,
    _objectid: Oid,
    _roleid: Oid,
    _mode: pg_sys::AclMode,
) -> pg_sys::AclResult::Type {
    pg_sys::AclResult::ACLCHECK_OK
}

#[no_mangle]
pub extern "C-unwind" fn func_parallel(funcid: Oid) -> c_char {
    assert_eq!(funcid, Oid::from(KEEP));
    proc().proparallel
}

#[no_mangle]
pub extern "C-unwind" fn func_volatile(funcid: Oid) -> c_char {
    assert_eq!(funcid, Oid::from(KEEP));
    proc().provolatile
}

/// TupleDescInitEntry of `keep`'s argument types.
#[no_mangle]
pub extern "C-unwind" fn TupleDescInitEntry(
    desc: pg_sys::TupleDesc,
    attno: pg_sys::AttrNumber,
    _name: *const c_char,
    typid: Oid,
    _typmod: i32,
    _ndims: c_int,
) {
    let i = attno as usize - 1;
    match typid.to_u32() {
        INT4 => super::rel::init_int4(desc, i, ""),
        TEXT => super::rel::init_varlena(desc, i, "", TEXT, b'x'),
        t => panic!("pg_mock: integer and text only, not {t}"),
    }
}

/// fmgr.c's pg_detoast_datum of `keep`'s rows, which are not toasted.
#[no_mangle]
pub extern "C-unwind" fn pg_detoast_datum(datum: *mut pg_sys::varlena) -> *mut pg_sys::varlena {
    datum
}

#[no_mangle]
#[allow(non_snake_case)]
pub unsafe extern "C-unwind" fn DatumGetHeapTupleHeader(
    datum: Datum,
) -> *mut pg_sys::HeapTupleHeaderData {
    pg_detoast_datum(datum.cast_mut_ptr::<pg_sys::varlena>()).cast()
}

#[no_mangle]
pub extern "C-unwind" fn BeginInternalSubTransaction(_name: *const c_char) {}

#[no_mangle]
pub extern "C-unwind" fn ReleaseCurrentSubTransaction() {}

#[no_mangle]
pub extern "C-unwind" fn SubTransactionIsActive(_subxid: pg_sys::SubTransactionId) -> bool {
    false
}

#[no_mangle]
pub static mut pgstat_track_functions: std::ffi::c_int = 0;

#[no_mangle]
pub extern "C-unwind" fn pgstat_init_function_usage(
    _fcinfo: pg_sys::FunctionCallInfo,
    _fcu: *mut pg_sys::PgStat_FunctionCallUsage,
) {
}

#[no_mangle]
pub extern "C-unwind" fn pgstat_end_function_usage(
    _fcu: *mut pg_sys::PgStat_FunctionCallUsage,
    _finalize: bool,
) {
}
