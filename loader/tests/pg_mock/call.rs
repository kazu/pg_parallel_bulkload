//! dfmgr.c and fmgr.c: a test loads ppbl.so and calls `ppbl_load(text[])` as
//! PostgreSQL does, from the .so's exported symbols.  The text[] of options
//! stands as the list untransformRelOptions would make of it.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::PathBuf;
use std::sync::OnceLock;

use cee_scape::{call_with_sigsetjmp, SigJmpBufFields};
use pgrx::pg_sys::{self, Datum};

use super::elog::Report;

type V1 = unsafe extern "C-unwind" fn(pg_sys::FunctionCallInfo) -> Datum;

/// `ppbl_load` of the loaded ppbl.so.
static PPBL_LOAD: OnceLock<V1> = OnceLock::new();

fn symbol(handle: *mut c_void, name: &CStr) -> *mut c_void {
    // SAFETY: a handle of dlopen.
    let p = unsafe { libc::dlsym(handle, name.as_ptr()) };
    assert!(!p.is_null(), "pg_mock: ppbl.so has no {name:?}");
    p
}

/// `pg_config --pkglibdir`, through the pg_config the build script used.
fn pkglibdir() -> PathBuf {
    let pg_config = std::env::var("PGRX_PG_CONFIG_PATH").unwrap_or_else(|_| "pg_config".into());
    let out = std::process::Command::new(&pg_config)
        .arg("--pkglibdir")
        .output()
        .unwrap();
    assert!(out.status.success(), "{pg_config} --pkglibdir failed");
    PathBuf::from(String::from_utf8(out.stdout).unwrap().trim())
}

/// The newest modification time of the files under `dir`.
fn newest(dir: &std::path::Path) -> std::time::SystemTime {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                newest(&e.path())
            } else {
                e.metadata().unwrap().modified().unwrap()
            }
        })
        .max()
        .unwrap_or(std::time::UNIX_EPOCH)
}

/// The ppbl.so `cargo build -p ppbl` made in this test's profile (cargo test
/// does not build a cdylib), refused when its sources are newer.
fn built_ppbl() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let built = exe.parent().unwrap().parent().unwrap().join("libppbl.so");
    let made = std::fs::metadata(&built)
        .and_then(|m| m.modified())
        .unwrap_or_else(|e| panic!("{}: {e}; run `cargo build -p ppbl` first", built.display()));
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for sources in [manifest.join("src"), manifest.join("../ring/src")] {
        assert!(
            newest(&sources) <= made,
            "{} is older than {}; run `cargo build -p ppbl` first",
            built.display(),
            sources.display()
        );
    }
    built
}

/// load_external_function's dlopen of `$libdir/ppbl`: the ppbl.so cargo built,
/// in a directory of its own next to libpgbulkload.so, as `$libdir` holds them
/// (ppbl.so finds it through its rpath, `$ORIGIN`); then the magic block and
/// `pg_finfo_ppbl_load`, as PostgreSQL checks them.
fn load_ppbl() -> V1 {
    let built = built_ppbl();
    let libdir = std::env::temp_dir().join(format!("ppbl-loader-libdir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&libdir);
    std::fs::create_dir_all(&libdir).unwrap();
    std::fs::copy(&built, libdir.join("ppbl.so")).unwrap();
    std::os::unix::fs::symlink(
        pkglibdir().join("libpgbulkload.so"),
        libdir.join("libpgbulkload.so"),
    )
    .unwrap();
    let path = CString::new(libdir.join("ppbl.so").to_str().unwrap()).unwrap();
    // SAFETY: plain calls; dfmgr.c's flags.
    let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
    std::fs::remove_dir_all(&libdir).unwrap();
    if handle.is_null() {
        // SAFETY: dlopen failed just now.
        panic!("pg_mock: dlopen: {:?}", unsafe {
            CStr::from_ptr(libc::dlerror())
        });
    }
    // SAFETY: the symbols' types as PostgreSQL calls them.
    unsafe {
        let magic: extern "C" fn() -> *const pg_sys::Pg_magic_struct =
            std::mem::transmute(symbol(handle, c"Pg_magic_func"));
        let m = &*magic();
        assert_eq!(m.len as usize, size_of::<pg_sys::Pg_magic_struct>());
        assert_eq!(m.abi_fields.version, pg_sys::PG_VERSION_NUM as c_int / 100);
        let finfo: extern "C" fn() -> &'static pg_sys::Pg_finfo_record =
            std::mem::transmute(symbol(handle, c"pg_finfo_ppbl_load"));
        assert_eq!(finfo().api_version, 1);
        std::mem::transmute::<*mut c_void, V1>(symbol(handle, c"ppbl_load"))
    }
}

/// Call `f` as PostgreSQL's executor calls a function: an ERROR longjmps to
/// the `PG_exception_stack` set here.
pub fn catching(f: impl FnOnce() -> Datum) -> Result<Datum, Report> {
    let mut result = None;
    // SAFETY: the jump buffer is PG_exception_stack while `f` runs, and the
    // previous one is back before this returns.
    unsafe {
        let previous = pg_sys::PG_exception_stack;
        let context = pg_sys::error_context_stack;
        let jumped = call_with_sigsetjmp(false, |buffer| {
            pg_sys::PG_exception_stack = (buffer as *const SigJmpBufFields).cast_mut().cast();
            result = Some(f());
            0
        });
        pg_sys::PG_exception_stack = previous;
        pg_sys::error_context_stack = context;
        if jumped != 0 {
            return Err(super::elog::take_thrown().expect("the ERROR thrown"));
        }
    }
    Ok(result.expect("a result"))
}

/// A V1 call's argument block over `args`, kept for the program's life.
pub fn fcinfo(args: &[Datum]) -> pg_sys::FunctionCallInfo {
    let bytes = size_of::<pg_sys::FunctionCallInfoBaseData>()
        + args.len() * size_of::<pg_sys::NullableDatum>();
    // SAFETY: zeroed room for the header and the arguments.
    unsafe {
        let fc = libc::calloc(1, bytes).cast::<pg_sys::FunctionCallInfoBaseData>();
        (*fc).nargs = args.len() as i16;
        for (slot, &value) in (*fc).args.as_mut_slice(args.len()).iter_mut().zip(args) {
            *slot = pg_sys::NullableDatum {
                value,
                isnull: false,
            };
        }
        fc
    }
}

fn leak<T>(value: T) -> *mut T {
    Box::into_raw(Box::new(value))
}

/// A pointer List of `items`.
pub fn list(items: Vec<*mut std::ffi::c_void>) -> *mut pg_sys::List {
    let mut cells: Box<[pg_sys::ListCell]> = items
        .into_iter()
        .map(|p| pg_sys::ListCell { ptr_value: p })
        .collect();
    // SAFETY: all-zero is a valid List header.
    let mut list = unsafe { std::mem::zeroed::<pg_sys::List>() };
    list.type_ = pg_sys::NodeTag::T_List;
    list.length = cells.len() as i32;
    list.max_length = cells.len() as i32;
    list.elements = cells.as_mut_ptr();
    std::mem::forget(cells);
    leak(list)
}

/// The lists here live as long as the test.
#[no_mangle]
pub extern "C-unwind" fn list_free(_list: *mut pg_sys::List) {}

fn string_node(s: &str) -> *mut pg_sys::String {
    // SAFETY: all-zero is a valid String node.
    let mut node = unsafe { std::mem::zeroed::<pg_sys::String>() };
    node.type_ = pg_sys::NodeTag::T_String;
    node.sval = super::memory::cstr(s);
    leak(node)
}

/// A List of String nodes.
pub fn string_list(items: &[&str]) -> *mut pg_sys::List {
    list(items.iter().map(|s| string_node(s).cast()).collect())
}

/// `KEY=VALUE` entries as untransformRelOptions lists them: DefElems whose arg
/// is a String node.
pub fn options(entries: &[&str]) -> Datum {
    let defs = entries
        .iter()
        .map(|e| {
            let (key, value) = e.split_once('=').expect("KEY=VALUE");
            // SAFETY: all-zero is a valid DefElem.
            let mut def = unsafe { std::mem::zeroed::<pg_sys::DefElem>() };
            def.type_ = pg_sys::NodeTag::T_DefElem;
            def.defname = super::memory::cstr(key);
            def.arg = string_node(value).cast();
            leak(def).cast()
        })
        .collect();
    Datum::from(list(defs))
}

/// `SELECT ppbl_load(ARRAY[...])`: the row's Datum, or the ERROR it raised.
pub fn ppbl_load(entries: &[&str]) -> Result<Datum, Report> {
    let f = *PPBL_LOAD.get_or_init(load_ppbl);
    let fc = fcinfo(&[options(entries)]);
    // SAFETY: the call block PostgreSQL would pass.
    catching(|| unsafe { f(fc) })
}

/// `SELECT name(args)` of a probe feature's entry point (loader/src/lib.rs
/// `probe_exports`): its Datum, or the ERROR it raised.
pub fn probe(name: &CStr, args: &[Datum]) -> Result<Datum, Report> {
    PPBL_LOAD.get_or_init(load_ppbl);
    // SAFETY: a V1 function of ppbl.so, loaded RTLD_GLOBAL.
    let f = unsafe { std::mem::transmute::<*mut c_void, V1>(symbol(libc::RTLD_DEFAULT, name)) };
    let fc = fcinfo(args);
    // SAFETY: the call block PostgreSQL would pass.
    catching(|| unsafe { f(fc) })
}

#[no_mangle]
pub extern "C-unwind" fn superuser() -> bool {
    true
}

/// The ERROR `pg_rusage_init` raises.
pub const RUN_BULK_LOAD_BEGUN: &str = "pg_mock: pg_bulkload's RunBulkLoad begun";

/// pg_rusage.c's pg_rusage_init, the first call of pg_bulkload's RunBulkLoad
/// (lib/bulkload.c) after its result type, which ppbl does not call: no test
/// goes on into RunBulkLoad, so the load stops here with an ERROR.
#[no_mangle]
pub extern "C-unwind" fn pg_rusage_init() -> ! {
    super::elog::throw(
        pgrx::PgSqlErrorCode::ERRCODE_INTERNAL_ERROR,
        RUN_BULK_LOAD_BEGUN.into(),
    )
}

#[no_mangle]
pub unsafe extern "C-unwind" fn untransformRelOptions(options: Datum) -> *mut pg_sys::List {
    options.cast_mut_ptr()
}

#[no_mangle]
pub unsafe extern "C-unwind" fn get_call_result_type(
    _fcinfo: pg_sys::FunctionCallInfo,
    _result_type_id: *mut pg_sys::Oid,
    result_tuple_desc: *mut pg_sys::TupleDesc,
) -> pg_sys::TypeFuncClass::Type {
    // SAFETY: an out-pointer; a TupleDesc of no attributes stands for the row
    unsafe { *result_tuple_desc = libc::calloc(1, size_of::<pg_sys::TupleDescData>()).cast() };
    pg_sys::TypeFuncClass::TYPEFUNC_COMPOSITE
}

#[no_mangle]
pub unsafe extern "C-unwind" fn DirectFunctionCall1Coll(
    func: pg_sys::PGFunction,
    collation: pg_sys::Oid,
    arg1: Datum,
) -> Datum {
    let fc = fcinfo(&[arg1]);
    // SAFETY: a V1 function and its argument block.
    unsafe {
        (*fc).fncollation = collation;
        let datum = func.expect("a function")(fc);
        libc::free(fc.cast());
        datum
    }
}

/// int8.c's int8in (an option's number, as DUPLICATE_ERRORS).
#[no_mangle]
pub unsafe extern "C-unwind" fn int8in(fcinfo: pg_sys::FunctionCallInfo) -> Datum {
    // SAFETY: a cstring argument.
    let s = unsafe { CStr::from_ptr((*fcinfo).args.as_slice(1)[0].value.cast_mut_ptr::<c_char>()) };
    let s = s.to_string_lossy();
    match s.trim().parse::<i64>() {
        Ok(v) => Datum::from(v),
        Err(_) => super::elog::throw(
            pgrx::PgSqlErrorCode::ERRCODE_INVALID_TEXT_REPRESENTATION,
            format!("invalid input syntax for type bigint: \"{s}\""),
        ),
    }
}

/// bool.c's parse_bool over the whole string.
#[no_mangle]
pub unsafe extern "C-unwind" fn boolin(fcinfo: pg_sys::FunctionCallInfo) -> Datum {
    // SAFETY: a cstring argument.
    let s = unsafe { CStr::from_ptr((*fcinfo).args.as_slice(1)[0].value.cast_mut_ptr::<c_char>()) };
    let s = s.to_string_lossy().to_ascii_lowercase();
    match s.as_str() {
        "t" | "true" | "y" | "yes" | "on" | "1" => Datum::from(true),
        "f" | "false" | "n" | "no" | "off" | "0" => Datum::from(false),
        _ => super::elog::throw(
            pgrx::PgSqlErrorCode::ERRCODE_INVALID_TEXT_REPRESENTATION,
            format!("invalid input syntax for type boolean: \"{s}\""),
        ),
    }
}
