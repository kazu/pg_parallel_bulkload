//! PostgreSQL writer state used independently of libpgbulkload.

use std::cell::Cell;
use std::ffi::{c_char, CStr, CString};
use std::ptr::{self, NonNull};

use pgrx::pg_sys;
use pgrx::PgSqlErrorCode;

use super::local_direct::LocalDirectWriter;
use super::writer_contract::verify_target;
use super::OnDuplicate;
use crate::pg::error;
use crate::pg::index::{self, OpenIndexes};
use crate::pg::memory::Context;
use crate::pg::pgtry::try_pg;
use crate::pg::relation::Rel;
use crate::pg::relation::ACCESS_EXCLUSIVE_LOCK;
use crate::pg::tuple::{TupDesc, Tuple};
use crate::pg::xact;
use crate::runs::LocalDir;
use crate::sample::Pivots;
use crate::shm;
use crate::{btbuild, dups::Duplicates, merge, spool};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriterKind {
    Direct,
    Buffered,
    Binary,
}

impl WriterKind {
    pub fn as_str(self) -> &'static str {
        match self {
            WriterKind::Direct => "DIRECT",
            WriterKind::Buffered => "BUFFERED",
            WriterKind::Binary => "BINARY",
        }
    }
}

/// Normalized options consumed by the direct loader, queue child, and
/// single-backend writer.
#[derive(Clone, Debug)]
pub struct WriterSettings {
    pub kind: WriterKind,
    pub output_name: Option<String>,
    pub relid: pg_sys::Oid,
    pub on_duplicate: OnDuplicate,
    pub max_dup_errors: i64,
    pub dup_badfile: Option<String>,
    pub truncate: bool,
    pub verbose: bool,
    pub multi_process: bool,
}

/// The counts returned after the index merge resolves duplicate rows.
pub struct WriterResult {
    pub num_dup_new: i64,
    pub num_dup_old: i64,
}

/// PostgreSQL owns the scalar settings. Its memory context discards them on
/// transaction abort even if an ERROR bypasses `close`.
struct WriterState {
    kind: WriterKind,
    relid: Cell<pg_sys::Oid>,
    output_name: Cell<*mut c_char>,
    dup_badfile: Cell<*mut c_char>,
    on_duplicate: Cell<OnDuplicate>,
    max_dup_errors: Cell<i64>,
    truncate: Cell<bool>,
    verbose: Cell<bool>,
    multi_process: Cell<bool>,
    relation: Cell<pg_sys::Relation>,
    tuple_context: Cell<pg_sys::MemoryContext>,
    active: Cell<*mut ActiveState>,
}

struct ActiveState {
    relation: Rel,
    spools: Option<spool::IndexSpools>,
    spool_memory: Vec<u8>,
    _run_dir: LocalDir,
    tuple_context: Context,
    sink: Sink,
}

enum Sink {
    Buffered {
        bulk_insert: pg_sys::BulkInsertState,
        cid: pg_sys::CommandId,
    },
    Direct(LocalDirectWriter),
}

/// Copies refer to one backend-local writer, as the original C handle did.
#[derive(Clone, Copy)]
pub struct Writer(NonNull<WriterState>);

impl Writer {
    pub fn create(type_: Option<&str>) -> Writer {
        let name = type_.unwrap_or("DIRECT");
        let (kind, multi_process) = if name.eq_ignore_ascii_case("PARALLEL") {
            (WriterKind::Direct, true)
        } else if name.eq_ignore_ascii_case("DIRECT") {
            (WriterKind::Direct, false)
        } else if name.eq_ignore_ascii_case("BUFFERED") {
            (WriterKind::Buffered, false)
        } else {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                format!("invalid WRITER \"{name}\""),
            )
        };
        let state = WriterState {
            kind,
            relid: Cell::new(pg_sys::Oid::INVALID),
            output_name: Cell::new(ptr::null_mut()),
            dup_badfile: Cell::new(ptr::null_mut()),
            on_duplicate: Cell::new(OnDuplicate::KeepNew),
            max_dup_errors: Cell::new(-2),
            truncate: Cell::new(false),
            verbose: Cell::new(false),
            multi_process: Cell::new(multi_process),
            relation: Cell::new(ptr::null_mut()),
            tuple_context: Cell::new(ptr::null_mut()),
            active: Cell::new(ptr::null_mut()),
        };
        // SAFETY: palloc allocates aligned backend-local storage until the
        // current memory context is reset; every field is initialized here.
        unsafe {
            let p = pg_sys::palloc(std::mem::size_of::<WriterState>()) as *mut WriterState;
            p.write(state);
            Writer(NonNull::new_unchecked(p))
        }
    }

    fn state(&self) -> &WriterState {
        // SAFETY: this handle is only used in its PostgreSQL backend while
        // its allocation context is live. Mutation uses Cell fields.
        unsafe { self.0.as_ref() }
    }

    pub fn param(&self, keyword: &str, value: &str) -> bool {
        use crate::options::{keyword_is, parse_int64};
        let state = self.state();
        if keyword_is(keyword, "VERBOSE") {
            state.verbose.set(crate::pg::fmgr::boolin(value));
        } else if keyword_is(keyword, "TABLE") || keyword_is(keyword, "OUTPUT") {
            if !state.output_name.get().is_null() {
                error::raise(
                    PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    format!("duplicate {keyword} specified"),
                );
            }
            let name = CString::new(value).expect("no NUL in table name");
            // SAFETY: the CString stays live through qualified-name parsing;
            // PostgreSQL's own error boundary handles lookup errors.
            let relid = unsafe {
                let names = pg_sys::stringToQualifiedNameList(name.as_ptr(), ptr::null_mut());
                let range = pg_sys::makeRangeVarFromNameList(names);
                pg_sys::RangeVarGetRelidExtended(
                    range,
                    pg_sys::NoLock as pg_sys::LOCKMODE,
                    0,
                    None,
                    ptr::null_mut(),
                )
            };
            state.relid.set(relid);
            state
                .output_name
                .set(palloc_cstring(&crate::pg::fmgr::rel_name(relid)));
        } else if keyword_is(keyword, "DUPLICATE_BADFILE") {
            if !state.dup_badfile.get().is_null() {
                error::raise(
                    PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    format!("duplicate {keyword} specified"),
                );
            }
            state.dup_badfile.set(palloc_cstring(value));
        } else if keyword_is(keyword, "DUPLICATE_ERRORS") {
            if state.max_dup_errors.get() >= -1 {
                error::raise(
                    PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    format!("duplicate {keyword} specified"),
                );
            }
            let count = parse_int64(value, -1);
            state
                .max_dup_errors
                .set(if count == -1 { i64::MAX } else { count });
        } else if keyword_is(keyword, "ON_DUPLICATE_KEEP") {
            let keep = if value.eq_ignore_ascii_case("NEW") {
                OnDuplicate::KeepNew
            } else if value.eq_ignore_ascii_case("OLD") {
                OnDuplicate::KeepOld
            } else {
                error::raise(
                    PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    format!("invalid {keyword} \"{value}\""),
                )
            };
            state.on_duplicate.set(keep);
        } else if keyword_is(keyword, "TRUNCATE") {
            state.truncate.set(crate::pg::fmgr::boolin(value));
        } else {
            return false;
        }
        true
    }

    pub fn settings(&self) -> WriterSettings {
        let state = self.state();
        let max_dup_errors = self.max_dup_errors();
        WriterSettings {
            kind: state.kind,
            output_name: self.output_name(),
            relid: state.relid.get(),
            on_duplicate: state.on_duplicate.get(),
            max_dup_errors,
            dup_badfile: self.dup_badfile(),
            truncate: state.truncate.get(),
            verbose: state.verbose.get(),
            multi_process: state.multi_process.get(),
        }
    }

    pub fn output_name(&self) -> Option<String> {
        string_of(self.state().output_name.get())
    }

    pub fn relid(&self) -> pg_sys::Oid {
        self.state().relid.get()
    }

    pub fn truncate(&self) -> bool {
        self.state().truncate.get()
    }

    pub fn verbose(&self) -> bool {
        self.state().verbose.get()
    }

    pub fn multi_process(&self) -> bool {
        self.state().multi_process.get()
    }

    pub fn set_multi_process(&self, value: bool) {
        self.state().multi_process.set(value);
    }

    pub fn max_dup_errors(&self) -> i64 {
        let state = self.state();
        let count = state.max_dup_errors.get();
        if count < -1 {
            state.max_dup_errors.set(super::DEFAULT_MAX_DUP_ERRORS);
            super::DEFAULT_MAX_DUP_ERRORS
        } else {
            count
        }
    }

    pub fn set_max_dup_errors(&self, value: i64) {
        self.state().max_dup_errors.set(value);
    }

    pub fn on_duplicate(&self) -> OnDuplicate {
        self.state().on_duplicate.get()
    }

    pub fn dup_badfile(&self) -> Option<String> {
        string_of(self.state().dup_badfile.get())
    }

    pub fn set_dup_badfile(&self, path: &str) {
        self.state().dup_badfile.set(palloc_cstring(path));
    }

    /// Borrowed relation handle. The caller must not close it.
    pub fn relation(&self) -> Option<Rel> {
        NonNull::new(self.state().relation.get()).map(|p| Rel::from_raw(p.as_ptr()))
    }

    pub fn tupdesc(&self) -> Option<TupDesc> {
        self.relation().map(|rel| rel.descr())
    }

    pub fn context(&self) -> pg_sys::MemoryContext {
        self.state().tuple_context.get()
    }

    pub fn init(&self) {
        if !self.state().active.get().is_null() {
            error::internal("writer initialized twice");
        }
        let settings = self.settings();
        let active = ActiveState::open(&settings);
        let active = Box::into_raw(Box::new(active));
        // SAFETY: Box owns the live relation until close or abort.
        self.state()
            .relation
            .set(unsafe { (*active).relation.raw() });
        self.state()
            .tuple_context
            .set(unsafe { (*active).tuple_context.raw() });
        self.state().active.set(active);
    }

    pub fn insert(&self, tuple: Tuple) {
        let mut active = self.active();
        match try_pg(|| {
            // SAFETY: the writer is backend-local and this call is serialized.
            // PostgreSQL calls in insert use their generated guards.
            unsafe { active.as_mut().insert(tuple) }
        }) {
            Ok(()) => {}
            Err(caught) => {
                self.abort();
                caught.rethrow()
            }
        }
    }

    pub fn close(&self, on_error: bool) -> WriterResult {
        if on_error {
            self.abort();
            return WriterResult {
                num_dup_new: 0,
                num_dup_old: 0,
            };
        }
        let mut active = self.active();
        match try_pg(|| {
            // SAFETY: the writer is backend-local and this call is serialized.
            // PostgreSQL calls in close use their generated guards.
            unsafe { active.as_mut().close(self.settings()) }
        }) {
            Ok(result) => {
                self.state().active.set(ptr::null_mut());
                self.state().relation.set(ptr::null_mut());
                self.state().tuple_context.set(ptr::null_mut());
                // SAFETY: close gave up the active pointer exactly once.
                unsafe { drop(Box::from_raw(active.as_ptr())) };
                result
            }
            Err(caught) => {
                self.abort();
                caught.rethrow()
            }
        }
    }

    /// Release Rust-owned state after an ERROR without attempting index build.
    pub fn abort(&self) {
        let p = self.state().active.replace(ptr::null_mut());
        if p.is_null() {
            return;
        }
        self.state().relation.set(ptr::null_mut());
        self.state().tuple_context.set(ptr::null_mut());
        // SAFETY: this pointer was installed by init and is removed once.
        let mut active = unsafe { Box::from_raw(p) };
        active.abort();
    }

    fn active(&self) -> NonNull<ActiveState> {
        let p = self.state().active.get();
        NonNull::new(p).unwrap_or_else(|| error::internal("writer is not initialized"))
    }

    pub fn dump_params(&self) {
        let settings = self.settings();
        let yes_no = |value| if value { "YES" } else { "NO" };
        super::logger::log(
            pg_sys::INFO as i32,
            &format!(
                "OUTPUT = {}\nMULTI_PROCESS = {}\nVERBOSE = {}\n",
                quote_string(settings.output_name.as_deref().unwrap_or("")),
                yes_no(settings.multi_process),
                yes_no(settings.verbose),
            ),
        );
        super::logger::log(
            pg_sys::INFO as i32,
            &format!(
                "WRITER = {}\nDUPLICATE_BADFILE = {}\nDUPLICATE_ERRORS = {}\nON_DUPLICATE_KEEP = {}\nTRUNCATE = {}\n",
                settings.kind.as_str(),
                quote_string(settings.dup_badfile.as_deref().unwrap_or("")),
                if settings.max_dup_errors == i64::MAX {
                    "INFINITE".to_owned()
                } else {
                    settings.max_dup_errors.to_string()
                },
                if settings.on_duplicate == OnDuplicate::KeepNew {
                    "NEW"
                } else {
                    "OLD"
                },
                yes_no(settings.truncate),
            ),
        );
    }
}

impl ActiveState {
    fn open(settings: &WriterSettings) -> ActiveState {
        if settings.relid == pg_sys::Oid::INVALID {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "OUTPUT option required",
            );
        }
        let relation = Rel::open_table(settings.relid, ACCESS_EXCLUSIVE_LOCK);
        verify_target(&relation, settings.max_dup_errors);
        let run_dir = LocalDir::create("buffered", None);
        let mut spool_memory = vec![0u8; spool::estimate_shared(1, 0)];
        let region = shm::Region::from_slice(&mut spool_memory);
        spool::init_shared(
            region,
            &relation,
            1,
            None,
            settings.max_dup_errors,
            0,
            run_dir.path(),
            0,
            ppbl_ring::runfile::default_level(),
        );
        let spools =
            spool::IndexSpools::open(&relation, region, None, 1, 0, Pivots::Fixed(Vec::new()));
        let tuple_context = Context::create(Context::current(), c"ppbl writer row");
        let sink = match settings.kind {
            WriterKind::Buffered => {
                // SAFETY: the relation is open and PostgreSQL owns this
                // backend's BulkInsertState until close or abort.
                let bulk_insert = unsafe { pg_sys::GetBulkInsertState() };
                Sink::Buffered {
                    bulk_insert,
                    cid: xact::current_cid(true),
                }
            }
            // pg_bulkload's single-backend DIRECT writer buffers 1024 pages.
            WriterKind::Direct => Sink::Direct(LocalDirectWriter::open(&relation, 1024)),
            WriterKind::Binary => error::internal("BINARY uses BinarySink"),
        };
        ActiveState {
            relation,
            spools: Some(spools),
            spool_memory,
            _run_dir: run_dir,
            tuple_context,
            sink,
        }
    }

    fn insert(&mut self, tuple: Tuple) {
        let tuple = match &mut self.sink {
            Sink::Buffered { bulk_insert, cid } => {
                // SAFETY: heap_insert sets the TID before the tuple is spooled.
                unsafe {
                    pg_sys::heap_insert(self.relation.raw(), tuple.raw(), *cid, 0, *bulk_insert)
                };
                tuple
            }
            Sink::Direct(writer) => {
                let tuple = if tuple.size() > crate::pg::toast::TOAST_TUPLE_THRESHOLD {
                    // SAFETY: the relation and tuple are live; the result
                    // remains in this writer's per-row memory context.
                    let toasted = unsafe {
                        pg_sys::heap_toast_insert_or_update(
                            self.relation.raw(),
                            tuple.raw(),
                            ptr::null_mut(),
                            0,
                        )
                    };
                    Tuple::from_raw(toasted)
                } else {
                    tuple
                };
                writer.add(tuple);
                tuple
            }
        };
        self.spools
            .as_mut()
            .expect("an initialized writer's spools")
            .spool(tuple);
    }

    fn close(&mut self, settings: WriterSettings) -> WriterResult {
        match &mut self.sink {
            Sink::Buffered { bulk_insert, .. } => {
                // SAFETY: GetBulkInsertState created this and it is freed once.
                unsafe { pg_sys::FreeBulkInsertState(*bulk_insert) };
                *bulk_insert = ptr::null_mut();
            }
            Sink::Direct(writer) => {
                writer.close();
            }
        }
        let files = self
            .spools
            .take()
            .expect("an initialized writer's spools")
            .close()
            .expect("the single backend has local run files");
        let nindexes = index::index_count(&self.relation);
        let mut merge_memory = vec![0u8; merge::estimate(nindexes, 0, 1, 1)];
        let merge_region = shm::Region::from_slice(&mut merge_memory);
        // The single-backend DIRECT path has one index builder at a time.
        // Claim exactly each page it writes, as pg_bulkload does, so the last
        // index extent leaves no zero pages behind. Keep BUFFERED's budget.
        let index_extent_blocks = if settings.kind == WriterKind::Direct {
            1
        } else {
            64
        };
        merge::init(merge_region, nindexes, 0, 1, index_extent_blocks, 1, false);
        merge::set_merge_bytes(merge_region, 8 * 1024 * 1024);
        crate::load::prepare_builds(&self.relation, None, merge_region, settings.max_dup_errors);

        let mut duplicates = Duplicates::new(
            settings.on_duplicate,
            settings.max_dup_errors,
            settings.dup_badfile,
        );
        let indexes = OpenIndexes::open(&self.relation);
        let mut sink =
            |build: usize, new: &[pg_sys::ItemPointerData], old: &[pg_sys::ItemPointerData]| {
                let index = indexes.index(build).expect("an open index");
                duplicates.resolve_group(&self.relation, index, new, old);
            };
        let mut after_build = |build: usize| {
            if merge::build(merge_region, build).resolve != 0 {
                merge::resolved_one(merge_region, std::iter::empty());
            }
        };
        let no_pivots = Pivots::Fixed(Vec::new());
        merge::work(
            merge_region,
            &self.relation,
            None,
            &files,
            None,
            &no_pivots,
            &mut merge::Jobs {
                sink: &mut sink,
                leader_latch: None,
                after_build: Some(&mut after_build),
            },
        );
        indexes.close();
        files.close();
        btbuild::build_indexes(
            &self.relation,
            shm::Region::from_slice(&mut self.spool_memory),
            btbuild::Builds {
                region: merge_region,
                base: 0,
                pivots: &no_pivots,
            },
        );
        if let Some(fp) = duplicates.dup_fp.take() {
            if let Err(errno) = fp.free() {
                error::warn_file(
                    errno,
                    format!(
                        "could not close duplicate bad file \"{}\"",
                        duplicates.dup_badfile.as_deref().unwrap_or("")
                    ),
                );
            }
        }
        Rel::from_raw(self.relation.raw()).close(ACCESS_EXCLUSIVE_LOCK);
        self.tuple_context.delete();
        WriterResult {
            num_dup_new: duplicates.dup_new,
            num_dup_old: duplicates.dup_old,
        }
    }

    fn abort(&mut self) {
        match &mut self.sink {
            Sink::Buffered { bulk_insert, .. } if !bulk_insert.is_null() => {
                // SAFETY: this state still owns the bulk-insert handle.
                unsafe { pg_sys::FreeBulkInsertState(*bulk_insert) };
                *bulk_insert = ptr::null_mut();
            }
            Sink::Direct(writer) => writer.abort(),
            _ => {}
        }
        drop(self.spools.take());
        self.tuple_context.delete();
        // A failed statement rolls back its relation lock and relcache
        // resources. Do not run the index builder during abort.
    }
}

fn quote_string(value: &str) -> String {
    if !value.chars().any(|ch| matches!(ch, '"' | '#' | ' ' | '\t')) {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len() * 2 + 2);
    out.push('"');
    for ch in value.chars() {
        if matches!(ch, '"' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn palloc_cstring(value: &str) -> *mut c_char {
    let c = CString::new(value).expect("no NUL in a writer option");
    // SAFETY: pstrdup copies the value into PostgreSQL's current context.
    unsafe { pg_sys::pstrdup(c.as_ptr()) }
}

fn string_of(p: *const c_char) -> Option<String> {
    NonNull::new(p.cast_mut()).map(|p| {
        // SAFETY: a NUL-terminated string allocated in a live context.
        unsafe { CStr::from_ptr(p.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    })
}
