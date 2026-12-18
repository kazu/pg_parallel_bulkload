//! libpgbulkload: thin wrappers over `bulkload` (the bindgen declarations),
//! one invariant each, so the loader's logic calls pg_bulkload's parts
//! without `unsafe`.  The parts (lib/reader.c, writer.c, logger.c) keep
//! their own memory in the current memory context; nothing here frees it.

use std::ffi::{c_char, c_int, CStr, CString};
use std::ptr::NonNull;

use pgrx::pg_sys;

use crate::bulkload;
use crate::pg::relation::Rel;
use crate::pg::srf::Call;
use crate::pg::tuple::{Datum, TupDesc, Tuple};

/// `BULKLOAD_LSF_DIR`.
pub const LSF_DIR: &str = "pg_bulkload";

/// `PG_BULKLOAD_VERSION`.
pub const VERSION: &str = "3.1.24";

/// `DEFAULT_MAX_DUP_ERRORS`.
pub const DEFAULT_MAX_DUP_ERRORS: i64 = 0;

/// pg_bulkload's `ON_DUPLICATE`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum OnDuplicate {
    KeepNew = bulkload::ON_DUPLICATE_ON_DUPLICATE_KEEP_NEW,
    KeepOld = bulkload::ON_DUPLICATE_ON_DUPLICATE_KEEP_OLD,
}

impl OnDuplicate {
    fn from_raw(v: bulkload::ON_DUPLICATE) -> OnDuplicate {
        if v == bulkload::ON_DUPLICATE_ON_DUPLICATE_KEEP_OLD {
            OnDuplicate::KeepOld
        } else {
            OnDuplicate::KeepNew
        }
    }

    pub fn raw(self) -> bulkload::ON_DUPLICATE {
        self as bulkload::ON_DUPLICATE
    }
}

/// `pstrdup`: a C string in the current memory context, for the library to keep.
pub fn palloc_cstring(s: &str) -> *mut c_char {
    let c = CString::new(s).expect("no NUL in a string handed to libpgbulkload");
    // SAFETY: a NUL-terminated string; pstrdup copies it.
    unsafe { pg_sys::pstrdup(c.as_ptr()) }
}

/// A `char *` of the library's as a String (lossy on invalid UTF-8); `None` for NULL.
fn string_of(p: *const c_char) -> Option<String> {
    if p.is_null() {
        None
    } else {
        // SAFETY: a NUL-terminated string the library keeps alive.
        Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    }
}

/// `ValidateLSFDirectory(BULKLOAD_LSF_DIR)`.
pub fn validate_lsf_directory() {
    // SAFETY: a NUL-terminated path.
    guarded(|| unsafe { bulkload::ValidateLSFDirectory(c"pg_bulkload".as_ptr()) })
}

/// `RunBulkLoad(fcinfo)`: pg_bulkload's whole sequential load.
pub fn run_bulk_load(call: Call) -> Datum {
    // SAFETY: the call PostgreSQL made, with the text[] argument and the
    // composite result type RunBulkLoad expects.
    guarded(|| unsafe { bulkload::RunBulkLoad(call.raw()) })
}

/// `VerifyTarget(rel, max_dup_errors)`.
pub fn verify_target(rel: &Rel, max_dup_errors: i64) {
    // SAFETY: an open relation.
    guarded(|| unsafe { bulkload::VerifyTarget(rel.raw(), max_dup_errors) })
}

/// `TruncateTable(relid)`.
pub fn truncate_table(relid: pg_sys::Oid) {
    // SAFETY: plain call.
    guarded(|| unsafe { bulkload::TruncateTable(relid) })
}

/// pg_bulkload's `LoadStatus` record (512 bytes), as the file holds it.
pub struct LoadStatus(bulkload::LoadStatus);

impl LoadStatus {
    pub fn new(
        relid: pg_sys::Oid,
        locator: pg_sys::RelFileLocator,
        exist_cnt: pg_sys::BlockNumber,
    ) -> LoadStatus {
        // SAFETY: a zeroed union is pg_bulkload's memset; the `ls` member is
        // then written whole.
        let mut ls: bulkload::LoadStatus = unsafe { std::mem::zeroed() };
        // SAFETY: the `ls` member of a zeroed union, written whole.
        unsafe {
            *ls.ls.as_mut() = bulkload::LoadStatus__bindgen_ty_1 {
                relid,
                rLocator: locator,
                exist_cnt,
                create_cnt: 0,
            }
        };
        LoadStatus(ls)
    }

    /// `ls->ls.create_cnt = n`.
    pub fn set_create_cnt(&mut self, create_cnt: pg_sys::BlockNumber) {
        // SAFETY: the union member the constructor initialised.
        unsafe { self.0.ls.as_mut().create_cnt = create_cnt }
    }

    /// The bytes written to the loadstatus file.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: a 512-byte union of plain data, fully initialised (zeroed, then written).
        unsafe {
            std::slice::from_raw_parts(
                &self.0 as *const bulkload::LoadStatus as *const u8,
                std::mem::size_of::<bulkload::LoadStatus>(),
            )
        }
    }

    /// `BULKLOAD_LSF_PATH`: `pg_bulkload/<dbOid>.<relid>.loadstatus`, the Oids
    /// printed with `%d` as pg_bulkload prints them.
    pub fn path(&self) -> String {
        // SAFETY: reading union members the constructor initialised.
        let (db, relid) = unsafe {
            let ls = self.0.ls.as_ref();
            (ls.rLocator.dbOid, ls.relid)
        };
        format!(
            "{LSF_DIR}/{}.{}.loadstatus",
            db.to_u32() as i32,
            relid.to_u32() as i32
        )
    }
}

/// pg_bulkload's `TupleChecker` (the coercion checker a FILTER's result goes through).
pub struct TupleChecker(NonNull<bulkload::TupleChecker>);

impl TupleChecker {
    /// `CreateTupleChecker(desc)` with `checker = CoercionCheckerTuple`.
    pub fn create_coercion(desc: TupDesc) -> TupleChecker {
        // SAFETY: plain call; the result is palloc'd.
        unsafe {
            let p = guarded(|| bulkload::CreateTupleChecker(desc.raw()));
            (*p).checker = Some(bulkload::CoercionCheckerTuple);
            TupleChecker(NonNull::new(p).expect("CreateTupleChecker returned NULL"))
        }
    }

    /// `tchecker->status = status` (what FilterInit returned).
    pub fn set_status(&self, status: bulkload::TupleCheckStatus) {
        // SAFETY: a live checker.
        unsafe { (*self.0.as_ptr()).status = status }
    }
}

/// pg_bulkload's `Filter`: the FILTER function and its argument defaults.
pub struct Filter(Box<bulkload::Filter>);

impl Filter {
    /// An empty filter (`funcstr` NULL): nothing runs.
    pub fn none() -> Filter {
        // SAFETY: a zeroed Filter is the C code's `{0}`.
        Filter(Box::new(unsafe { std::mem::zeroed() }))
    }

    /// A filter named by pg_bulkload's FILTER value; `init` resolves it.
    pub fn named(funcstr: &str) -> Filter {
        let mut f = Filter::none();
        f.0.funcstr = palloc_cstring(funcstr);
        f
    }

    /// `funcstr != NULL`.
    pub fn is_set(&self) -> bool {
        !self.0.funcstr.is_null()
    }

    /// `FilterInit(filter, desc, collation)`.
    pub fn init(&mut self, desc: TupDesc, collation: pg_sys::Oid) -> bulkload::TupleCheckStatus {
        // SAFETY: a filter with its name set.
        guarded(|| unsafe { bulkload::FilterInit(&mut *self.0, desc.raw(), collation) })
    }

    /// `FilterTerm`.
    pub fn term(&mut self) {
        // SAFETY: an initialised filter.
        guarded(|| unsafe { bulkload::FilterTerm(&mut *self.0) })
    }

    pub fn funcid(&self) -> pg_sys::Oid {
        self.0.funcid
    }

    pub fn nargs(&self) -> usize {
        self.0.nargs as usize
    }

    /// The first `n` argument types.
    pub fn argtypes(&self, n: usize) -> &[pg_sys::Oid] {
        &self.0.argtypes[..n]
    }

    /// The default of argument `i` of the ones past `minfields`: `(value, isnull)`.
    pub fn default_arg(&self, i: usize) -> (Datum, bool) {
        assert!(i < self.0.fn_ndargs as usize);
        // SAFETY: FilterInit made the default arrays fn_ndargs long.
        unsafe { (*self.0.defaultValues.add(i), *self.0.defaultIsnull.add(i)) }
    }

    /// `FilterTuple(filter, former, parsing_field)`: the FILTER's result as
    /// the filter's one `HeapTupleData`.
    pub fn tuple(&mut self, former: &mut Former, parsing_field: &mut i32) -> Tuple {
        // SAFETY: an initialised filter and former; FilterTuple returns a
        // pointer into the filter.
        unsafe {
            Tuple::from_raw(bulkload::FilterTuple(
                &mut *self.0,
                &mut former.0,
                parsing_field,
            ))
        }
    }
}

/// pg_bulkload's `TupleFormer`: the values of the row being made.
pub struct Former(bulkload::TupleFormer);

impl Former {
    /// `TupleFormerInit(former, filter, desc)`.
    pub fn init(filter: &mut Filter, desc: TupDesc) -> Former {
        // SAFETY: a zeroed former is the C code's `{0}`; TupleFormerInit fills it.
        let mut f: bulkload::TupleFormer = unsafe { std::mem::zeroed() };
        guarded(|| unsafe { bulkload::TupleFormerInit(&mut f, &mut *filter.0, desc.raw()) });
        Former(f)
    }

    /// `TupleFormerTerm`.
    pub fn term(&mut self) {
        // SAFETY: an initialised former.
        guarded(|| unsafe { bulkload::TupleFormerTerm(&mut self.0) })
    }

    pub fn minfields(&self) -> usize {
        self.0.minfields as usize
    }

    pub fn maxfields(&self) -> usize {
        self.0.maxfields as usize
    }

    /// `former->attnum[i]`: the attribute field `i` goes to.
    pub fn attnum(&self, i: usize) -> usize {
        assert!(i < self.maxfields());
        // SAFETY: an array of maxfields entries.
        unsafe { *self.0.attnum.add(i) as usize }
    }

    fn natts(&self) -> usize {
        // SAFETY: an initialised former has its descriptor.
        unsafe { (*self.0.desc).natts as usize }
    }

    /// `former->values`, as long as `values_mut`.
    pub fn values(&self) -> &[Datum] {
        // SAFETY: an array of maxatts Datums.
        unsafe { std::slice::from_raw_parts(self.0.values, self.maxatts()) }
    }

    /// `former->isnull`, as long as `values_mut`.
    pub fn isnull(&self) -> &[bool] {
        // SAFETY: an array of maxatts bools.
        unsafe { std::slice::from_raw_parts(self.0.isnull, self.maxatts()) }
    }

    /// Both arrays, to write at once (heap_deform_tuple).
    pub fn values_isnull_mut(&mut self) -> (&mut [Datum], &mut [bool]) {
        let n = self.maxatts();
        // SAFETY: two distinct arrays of maxatts entries.
        unsafe {
            (
                std::slice::from_raw_parts_mut(self.0.values, n),
                std::slice::from_raw_parts_mut(self.0.isnull, n),
            )
        }
    }

    /// `former->values`, to write: one per column, or per FILTER argument
    /// when there are more of those (TupleFormerInit's maxatts).
    pub fn values_mut(&mut self) -> &mut [Datum] {
        // SAFETY: an array of maxatts Datums.
        unsafe { std::slice::from_raw_parts_mut(self.0.values, self.maxatts()) }
    }

    /// `former->isnull`, as long as `values_mut`.
    pub fn isnull_mut(&mut self) -> &mut [bool] {
        // SAFETY: an array of maxatts bools.
        unsafe { std::slice::from_raw_parts_mut(self.0.isnull, self.maxatts()) }
    }

    /// TupleFormerInit's maxatts: the columns, or the FILTER's arguments when
    /// there are more of those.
    fn maxatts(&self) -> usize {
        self.maxfields().max(self.natts())
    }

    /// `TupleFormerTuple(former)`.
    pub fn tuple(&mut self) -> Tuple {
        // SAFETY: an initialised former with its values set.
        unsafe { Tuple::from_raw(bulkload::TupleFormerTuple(&mut self.0)) }
    }

    /// `TupleFormerValue(former, CheckerConversion(checker, text), col)`:
    /// the field text at `offset` of `buf` (NUL-terminated there) converted
    /// to column `col`'s type.
    pub fn value_in_buffer(
        &mut self,
        checker: &mut Checker,
        buf: &[u8],
        offset: usize,
        col: usize,
    ) -> Datum {
        assert!(offset < buf.len());
        // SAFETY: the split (csv::Cursor) NUL-terminates every field it reports
        // inside `buf`, so this is a C string within the buffer.
        unsafe { self.value_of_ptr(checker, buf.as_ptr().add(offset) as *mut c_char, col) }
    }

    /// `TupleFormerValue(former, CheckerConversion(checker, text), col)` for a C string.
    pub fn value_of_cstr(&mut self, checker: &mut Checker, text: &CStr, col: usize) -> Datum {
        // SAFETY: a NUL-terminated string.
        unsafe { self.value_of_ptr(checker, text.as_ptr() as *mut c_char, col) }
    }

    unsafe fn value_of_ptr(
        &mut self,
        checker: &mut Checker,
        text: *mut c_char,
        col: usize,
    ) -> Datum {
        let converted = bulkload::CheckerConversion(&mut *checker.0, text);
        bulkload::TupleFormerValue(&mut self.0, converted, col as c_int)
    }
}

/// pg_bulkload's `Checker`: encoding conversion, the FILTER result's
/// coercion and the constraints.
pub struct Checker(Box<bulkload::Checker>);

impl Checker {
    /// `CheckerInit(checker, rel, tchecker)` with `encoding` and
    /// `check_constraints` set first, as the C code does.
    pub fn init(
        encoding: i32,
        check_constraints: bool,
        rel: &Rel,
        tchecker: Option<&TupleChecker>,
    ) -> Checker {
        // SAFETY: a zeroed checker is the C code's `{0}`; CheckerInit fills it.
        let mut c: Box<bulkload::Checker> = Box::new(unsafe { std::mem::zeroed() });
        c.encoding = encoding;
        c.check_constraints = check_constraints;
        guarded(|| unsafe {
            bulkload::CheckerInit(
                &mut *c,
                rel.raw(),
                tchecker.map_or(std::ptr::null_mut(), |t| t.0.as_ptr()),
            )
        });
        Checker(c)
    }

    /// `CheckerTerm`.
    pub fn term(&mut self) {
        // SAFETY: an initialised checker.
        guarded(|| unsafe { bulkload::CheckerTerm(&mut *self.0) })
    }

    /// `CheckerTuple(checker, tuple, parsing_field)`: the coercion checker's
    /// tuple when there is one, else the tuple itself.
    pub fn tuple(&mut self, tuple: Tuple, parsing_field: &mut i32) -> Tuple {
        let tchecker = self.0.tchecker;
        if tchecker.is_null() {
            return tuple;
        }
        // SAFETY: a TupleChecker with its checker function set.
        unsafe {
            let f = (*tchecker).checker.expect("a TupleChecker's checker");
            Tuple::from_raw(f(tchecker, tuple.raw(), parsing_field))
        }
    }

    /// `CheckerConstraints(checker, tuple, parsing_field)`.
    pub fn constraints(&mut self, tuple: Tuple, parsing_field: &mut i32) -> Tuple {
        // SAFETY: an initialised checker and a live tuple.
        unsafe {
            Tuple::from_raw(bulkload::CheckerConstraints(
                &mut *self.0,
                tuple.raw(),
                parsing_field,
            ))
        }
    }

    fn raw(&mut self) -> *mut bulkload::Checker {
        &mut *self.0
    }
}

/// A binary record's field: its offset and length.
#[derive(Clone, Copy)]
pub struct BinaryField {
    pub offset: usize,
    pub len: usize,
}

/// pg_bulkload's `Parser`, here always its BinaryParser (TYPE = BINARY / FIXED).
pub struct Parser(NonNull<bulkload::Parser>);

impl Parser {
    /// `CreateBinaryParser()`.
    pub fn create_binary() -> Parser {
        // SAFETY: plain call; the result is palloc'd.
        let p = guarded(|| unsafe { bulkload::CreateBinaryParser() });
        Parser(NonNull::new(p).expect("CreateBinaryParser returned NULL"))
    }

    /// `CreateCSVParser()`.
    pub fn create_csv() -> Parser {
        // SAFETY: plain call; the result is palloc'd.
        let p = guarded(|| unsafe { bulkload::CreateCSVParser() });
        Parser(NonNull::new(p).expect("CreateCSVParser returned NULL"))
    }

    /// `ReadCSVFields(parser)`: the next record's fields (NULL for SQL NULL)
    /// into `out`, `parsing_field` of them; false at the end of the input.
    pub fn read_csv_fields<'p>(&'p self, out: &mut Vec<Option<&'p CStr>>) -> bool {
        // SAFETY: an initialised CSV parser; the array holds parsing_field
        // NUL-terminated strings (or NULLs) owned by the parser until its next read.
        unsafe {
            let fields = bulkload::ReadCSVFields(self.0.as_ptr());
            if fields.is_null() {
                return false;
            }
            out.clear();
            for i in 0..self.parsing_field().max(0) as usize {
                let p = *fields.add(i);
                out.push(if p.is_null() {
                    None
                } else {
                    Some(CStr::from_ptr(p))
                });
            }
            true
        }
    }

    fn vtable(&self) -> &bulkload::Parser {
        // SAFETY: a live parser.
        unsafe { &*self.0.as_ptr() }
    }

    /// `ParserParam(parser, keyword, value)`.
    pub fn param(&self, keyword: &str, value: &str) -> bool {
        let k = CString::new(keyword).expect("no NUL in a keyword");
        let v = palloc_cstring(value);
        // SAFETY: NUL-terminated strings; the parser keeps `v` (palloc'd).
        guarded(|| unsafe {
            self.vtable().param.expect("a parser's param")(self.0.as_ptr(), k.as_ptr(), v)
        })
    }

    /// `ParserInit(parser, checker, infile, desc, false, collation)`.
    pub fn init(&self, checker: &mut Checker, infile: &str, desc: TupDesc, collation: pg_sys::Oid) {
        let infile = palloc_cstring(infile);
        // SAFETY: an initialised checker and a NUL-terminated path.
        guarded(|| unsafe {
            self.vtable().init.expect("a parser's init")(
                self.0.as_ptr(),
                checker.raw(),
                infile,
                desc.raw(),
                false,
                collation,
            )
        })
    }

    /// `ParserTerm`.
    pub fn term(&self) {
        // SAFETY: an initialised parser.
        guarded(|| unsafe { self.vtable().term.expect("a parser's term")(self.0.as_ptr()) });
    }

    pub fn parsing_field(&self) -> i32 {
        self.vtable().parsing_field
    }

    pub fn set_parsing_field(&self, field: i32) {
        // SAFETY: a live parser.
        unsafe { (*self.0.as_ptr()).parsing_field = field }
    }

    /// `ConvertBinaryRecord(parser, checker, record)`.
    pub fn convert_binary_record(&self, checker: &mut Checker, record: &[u8]) -> Tuple {
        // SAFETY: `record` holds the parser's stride (the caller cuts it so).
        unsafe {
            Tuple::from_raw(bulkload::ConvertBinaryRecord(
                self.0.as_ptr(),
                checker.raw(),
                record.as_ptr() as *mut c_char,
            ))
        }
    }

    /// `GetBinaryFields(parser, &count)`: offset and length of each COL.
    pub fn binary_fields(&self) -> Vec<BinaryField> {
        let mut n: c_int = 0;
        // SAFETY: an initialised binary parser; the array is `n` long.
        unsafe {
            let fields = bulkload::GetBinaryFields(self.0.as_ptr(), &mut n);
            (0..n as usize)
                .map(|i| {
                    let f = &*fields.add(i);
                    BinaryField {
                        offset: f.offset as usize,
                        len: f.len as usize,
                    }
                })
                .collect()
        }
    }
}

/// pg_bulkload's `Source` (INPUT = stdin: the COPY stream from the client).
pub struct Source(NonNull<bulkload::Source>);

impl Source {
    /// `CreateSource(path, desc, false)`: for "stdin", sends CopyInResponse.
    pub fn create(path: &str, desc: TupDesc) -> Source {
        let p = palloc_cstring(path);
        // SAFETY: a NUL-terminated path.
        let s = guarded(|| unsafe { bulkload::CreateSource(p, desc.raw(), false) });
        Source(NonNull::new(s).expect("CreateSource returned NULL"))
    }

    /// `SourceRead(source, buf, len)`: bytes read, 0 at the end.
    pub fn read(&self, buf: &mut [u8]) -> usize {
        // SAFETY: a live source; `buf` is writable for its length.
        guarded(|| unsafe {
            (*self.0.as_ptr()).read.expect("a source's read")(
                self.0.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        })
    }

    /// `SourceClose`.
    pub fn close(self) {
        // SAFETY: a live source the caller gives up.
        guarded(|| unsafe { (*self.0.as_ptr()).close.expect("a source's close")(self.0.as_ptr()) });
    }
}

/// pg_bulkload's `Reader`: the input-side options, validated by the library.
pub struct Reader(NonNull<bulkload::Reader>);

impl Reader {
    /// `ReaderCreate(type)`.
    pub fn create(type_: Option<&str>) -> Reader {
        let t = type_.map_or(std::ptr::null_mut(), palloc_cstring);
        // SAFETY: a NUL-terminated type name or NULL (CSV).
        let r = guarded(|| unsafe { bulkload::ReaderCreate(t) });
        Reader(NonNull::new(r).expect("ReaderCreate returned NULL"))
    }

    fn data(&self) -> &bulkload::Reader {
        // SAFETY: a live reader.
        unsafe { &*self.0.as_ptr() }
    }

    /// `ReaderParam(rd, keyword, value)`: whether the keyword was the reader's.
    pub fn param(&self, keyword: &str, value: &str) -> bool {
        let k = CString::new(keyword).expect("no NUL in a keyword");
        let v = palloc_cstring(value);
        // SAFETY: NUL-terminated strings; the reader copies what it keeps.
        guarded(|| unsafe { bulkload::ReaderParam(self.0.as_ptr(), k.as_ptr(), v) })
    }

    /// `ReaderInit`.
    pub fn init(&self) {
        // SAFETY: a reader whose params are set.
        guarded(|| unsafe { bulkload::ReaderInit(self.0.as_ptr()) })
    }

    /// `ReaderDumpParams`.
    pub fn dump_params(&self) {
        // SAFETY: an initialised reader.
        guarded(|| unsafe { bulkload::ReaderDumpParams(self.0.as_ptr()) })
    }

    /// `ReaderClose(rd, onError)`: the rows skipped.
    pub fn close(self, on_error: bool) -> i64 {
        // SAFETY: an initialised reader the caller gives up.
        guarded(|| unsafe { bulkload::ReaderClose(self.0.as_ptr(), on_error) })
    }

    pub fn infile(&self) -> Option<String> {
        string_of(self.data().infile)
    }

    pub fn logfile(&self) -> Option<String> {
        string_of(self.data().logfile)
    }

    pub fn set_logfile(&self, path: &str) {
        // SAFETY: a live reader; the string is palloc'd for it.
        unsafe { (*self.0.as_ptr()).logfile = palloc_cstring(path) }
    }

    pub fn parse_badfile(&self) -> Option<String> {
        string_of(self.data().parse_badfile)
    }

    pub fn set_parse_badfile(&self, path: &str) {
        // SAFETY: as set_logfile.
        unsafe { (*self.0.as_ptr()).parse_badfile = palloc_cstring(path) }
    }

    pub fn limit(&self) -> i64 {
        self.data().limit
    }

    pub fn max_parse_errors(&self) -> i64 {
        self.data().max_parse_errors
    }

    /// `rd->checker.encoding` and `rd->checker.check_constraints`.
    pub fn checker_settings(&self) -> (i32, bool) {
        let c = &self.data().checker;
        (c.encoding, c.check_constraints)
    }

    /// `CheckerInit(&rd->checker, rel, NULL)`.
    pub fn checker_init(&self, rel: &Rel) {
        // SAFETY: a live reader's checker.
        guarded(|| unsafe {
            bulkload::CheckerInit(
                &mut (*self.0.as_ptr()).checker,
                rel.raw(),
                std::ptr::null_mut(),
            )
        })
    }

    /// `ParserInit(rd->parser, &rd->checker, infile, desc, false, collation)`.
    pub fn parser_init(&self, infile: &str, desc: TupDesc, collation: pg_sys::Oid) {
        let infile = palloc_cstring(infile);
        // SAFETY: the reader's parser and checker; a NUL-terminated path.
        guarded(|| unsafe {
            let rd = self.0.as_ptr();
            let parser = (*rd).parser;
            (*parser).init.expect("a parser's init")(
                parser,
                &mut (*rd).checker,
                infile,
                desc.raw(),
                false,
                collation,
            )
        })
    }

    /// The reader's parser (the BinaryParser, for `GetBinaryFields`).
    pub fn parser(&self) -> Parser {
        Parser(NonNull::new(self.data().parser).expect("a reader's parser"))
    }
}

/// `WriterClose`'s counts.
pub struct WriterResult {
    pub num_dup_new: i64,
    pub num_dup_old: i64,
}

/// pg_bulkload's `Writer`: the output-side options, and the BufferedWriter
/// when the load inserts through it.  A handle: copies refer to the same writer.
#[derive(Clone, Copy)]
pub struct Writer(NonNull<bulkload::Writer>);

impl Writer {
    /// `WriterCreate(type, false)`.
    pub fn create(type_: Option<&str>) -> Writer {
        let t = type_.map_or(std::ptr::null_mut(), palloc_cstring);
        // SAFETY: a NUL-terminated type name or NULL (DIRECT).
        let w = guarded(|| unsafe { bulkload::WriterCreate(t, false) });
        Writer(NonNull::new(w).expect("WriterCreate returned NULL"))
    }

    fn data(&self) -> &bulkload::Writer {
        // SAFETY: a live writer.
        unsafe { &*self.0.as_ptr() }
    }

    /// `WriterParam(wt, keyword, value)`: whether the keyword was the writer's.
    pub fn param(&self, keyword: &str, value: &str) -> bool {
        let k = CString::new(keyword).expect("no NUL in a keyword");
        let v = palloc_cstring(value);
        // SAFETY: NUL-terminated strings; the writer copies what it keeps.
        guarded(|| unsafe { bulkload::WriterParam(self.0.as_ptr(), k.as_ptr(), v) })
    }

    /// `WriterInit`.
    pub fn init(&self) {
        // SAFETY: a writer whose params are set.
        guarded(|| unsafe { bulkload::WriterInit(self.0.as_ptr()) })
    }

    /// `WriterInsert(wt, tuple)`.
    pub fn insert(&self, tuple: Tuple) {
        // SAFETY: an initialised writer and a live tuple.
        unsafe { self.data().insert.expect("a writer's insert")(self.0.as_ptr(), tuple.raw()) }
    }

    /// `WriterClose(wt, onError)`.
    pub fn close(&self, on_error: bool) -> WriterResult {
        // SAFETY: an initialised writer.
        let r = guarded(|| unsafe { bulkload::WriterClose(self.0.as_ptr(), on_error) });
        WriterResult {
            num_dup_new: r.num_dup_new,
            num_dup_old: r.num_dup_old,
        }
    }

    /// `WriterDumpParams`.
    pub fn dump_params(&self) {
        // SAFETY: a live writer.
        guarded(|| unsafe { bulkload::WriterDumpParams(self.0.as_ptr()) })
    }

    pub fn set_multi_process(&self, v: bool) {
        // SAFETY: a live writer.
        unsafe { (*self.0.as_ptr()).multi_process = v }
    }

    pub fn relid(&self) -> pg_sys::Oid {
        self.data().relid
    }

    pub fn truncate(&self) -> bool {
        self.data().truncate
    }

    pub fn verbose(&self) -> bool {
        self.data().verbose
    }

    pub fn max_dup_errors(&self) -> i64 {
        self.data().max_dup_errors
    }

    pub fn set_max_dup_errors(&self, v: i64) {
        // SAFETY: a live writer.
        unsafe { (*self.0.as_ptr()).max_dup_errors = v }
    }

    pub fn on_duplicate(&self) -> OnDuplicate {
        OnDuplicate::from_raw(self.data().on_duplicate)
    }

    pub fn dup_badfile(&self) -> Option<String> {
        string_of(self.data().dup_badfile)
    }

    pub fn set_dup_badfile(&self, path: &str) {
        // SAFETY: a live writer; the string is palloc'd for it.
        unsafe { (*self.0.as_ptr()).dup_badfile = palloc_cstring(path) }
    }
}

/// pg_bulkload's logger (LOGFILE), one per backend.
pub mod logger {
    use super::*;

    /// `CreateLogger(path, verbose, writer)`.
    pub fn create(path: &str, verbose: bool, writer: bool) {
        let p = CString::new(path).expect("no NUL in the LOGFILE path");
        // SAFETY: a NUL-terminated path; the logger copies it.
        guarded(|| unsafe { bulkload::CreateLogger(p.as_ptr(), verbose, writer) })
    }

    /// `LoggerLog(elevel, "%s", text)`: the text as formatted here.
    pub fn log(elevel: i32, text: &str) {
        log_bytes(elevel, text.as_bytes())
    }

    /// `LoggerLog(elevel, "%s", text)` for a line already in the server encoding.
    pub fn log_bytes(elevel: i32, text: &[u8]) {
        let t = CString::new(text).expect("no NUL in a log line");
        // SAFETY: a printf format with its one string argument.
        guarded(|| unsafe { bulkload::LoggerLog(elevel, c"%s".as_ptr(), t.as_ptr()) })
    }

    /// `LoggerClose`.
    pub fn close() {
        // SAFETY: plain call.
        guarded(|| unsafe { bulkload::LoggerClose() })
    }
}
/// A libpgbulkload call off the row path, inside pgrx's boundary: its ERROR
/// arrives as pgrx's panic, so the Rust frames above unwind (the row path
/// pays one sigsetjmp per slot in `load::Run::run_slots` instead).
fn guarded<R>(f: impl FnOnce() -> R) -> R {
    // SAFETY: the boundary is pgrx's own; `f` makes one C call.
    unsafe { pg_sys::ffi::pg_guard_ffi_boundary(f) }
}
