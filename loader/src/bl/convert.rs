//! Row conversion, filtering, and checks using PostgreSQL APIs.

use std::cell::RefCell;
use std::ffi::{c_char, CStr, CString};
use std::mem::{offset_of, MaybeUninit};
use std::ptr;
use std::rc::Rc;
use std::sync::OnceLock;

use pgrx::{pg_sys, PgSqlErrorCode};

use crate::pg::error;
use crate::pg::pgtry::try_pg;
use crate::pg::relation::Rel;
use crate::pg::tuple::{Datum, TupDesc, Tuple};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TupleCheckStatus {
    NoCoercion,
    NeedCoercionCheck,
    NeedCoercion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BinaryNumericKind {
    Int16,
    Int32,
    Int64,
    UInt16,
    UInt32,
    Float4,
    Float8,
}

macro_rules! numeric_call {
    ($wrapper:ident, $postgres:ident) => {
        unsafe extern "C-unwind" fn $wrapper(fcinfo: pg_sys::FunctionCallInfo) -> Datum {
            // SAFETY: PostgreSQL calls the matching numeric conversion with
            // one primitive Datum through DirectFunctionCall1Coll.
            unsafe { pg_sys::$postgres(fcinfo) }
        }
    };
}

numeric_call!(int2_numeric_call, int2_numeric);
numeric_call!(int4_numeric_call, int4_numeric);
numeric_call!(int8_numeric_call, int8_numeric);
numeric_call!(float8_numeric_call, float8_numeric);

unsafe extern "C-unwind" {
    #[link_name = "float4_numeric"]
    fn raw_float4_numeric(fcinfo: pg_sys::FunctionCallInfo) -> Datum;
}

type DatumHeaderFn = unsafe extern "C-unwind" fn(Datum) -> *mut pg_sys::HeapTupleHeaderData;

/// PG18.7 made this an exported function for attribute-version checking.
/// PG18.6 still uses a macro, whose expansion is pg_detoast_datum.
fn datum_heap_tuple_header(value: Datum) -> *mut pg_sys::HeapTupleHeaderData {
    static FUNCTION: OnceLock<Option<DatumHeaderFn>> = OnceLock::new();
    let function = FUNCTION.get_or_init(|| {
        // SAFETY: the name is NUL terminated; the PostgreSQL backend owns the
        // resolved symbol for this process's lifetime.
        let symbol =
            unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"DatumGetHeapTupleHeader".as_ptr()) };
        if symbol.is_null() {
            None
        } else {
            // SAFETY: the symbol has PostgreSQL's DatumGetHeapTupleHeader ABI.
            Some(unsafe { std::mem::transmute::<*mut libc::c_void, DatumHeaderFn>(symbol) })
        }
    });
    // SAFETY: the Datum is a non-NULL composite result of the FILTER function.
    unsafe {
        match function {
            Some(function) => function(value),
            None => pg_sys::pg_detoast_datum(value.cast_mut_ptr::<pg_sys::varlena>()).cast(),
        }
    }
}

struct CoercionState {
    status: TupleCheckStatus,
    source: Option<TupDesc>,
}

/// Checks and, when needed, coerces a FILTER's composite result.
pub struct TupleChecker(Rc<TupleCheckerInner>);

struct TupleCheckerInner {
    target: TupDesc,
    state: RefCell<CoercionState>,
}

impl TupleChecker {
    pub fn create_coercion(target: TupDesc) -> Self {
        Self(Rc::new(TupleCheckerInner {
            target,
            state: RefCell::new(CoercionState {
                status: TupleCheckStatus::NeedCoercionCheck,
                source: None,
            }),
        }))
    }

    pub fn set_status(&self, status: TupleCheckStatus) {
        self.0.state.borrow_mut().status = status;
    }
}

impl TupleCheckerInner {
    fn set_status(&self, status: TupleCheckStatus) {
        self.state.borrow_mut().status = status;
    }

    fn tuple(&self, tuple: Tuple, parsing_field: &mut i32) -> Tuple {
        let mut state = self.state.borrow_mut();
        if state.status == TupleCheckStatus::NeedCoercionCheck {
            // SAFETY: FILTER returned a composite datum with its type fields.
            let (typeid, typmod) = unsafe {
                let header = (*tuple.raw()).t_data;
                (
                    (*header).t_choice.t_datum.datum_typeid,
                    (*header).t_choice.t_datum.datum_typmod,
                )
            };
            let target_oid = unsafe { (*self.target.raw()).tdtypeid };
            if target_oid == typeid && typeid != pg_sys::RECORDOID {
                state.status = TupleCheckStatus::NoCoercion;
            } else {
                // SAFETY: the type ID and typmod came from a live heap tuple.
                let source =
                    unsafe { TupDesc::from_raw(pg_sys::lookup_rowtype_tupdesc(typeid, typmod)) };
                let same = tupledesc_match(self.target, source);
                if same {
                    state.status = TupleCheckStatus::NoCoercion;
                } else {
                    state.status = TupleCheckStatus::NeedCoercion;
                    // SAFETY: copy the descriptor before releasing its cache reference.
                    state.source = Some(unsafe {
                        TupDesc::from_raw(pg_sys::CreateTupleDescCopy(source.raw()))
                    });
                }
                // SAFETY: lookup_rowtype_tupdesc owns one refcount.
                unsafe { pg_sys::DecrTupleDescRefCount(source.raw()) };
            }
        }
        if state.status == TupleCheckStatus::NoCoercion {
            return tuple;
        }
        let source = state.source.expect("coercion source descriptor");
        let count = self.target.natts();
        let mut values = vec![Datum::from(0usize); count];
        let mut nulls = vec![true; count];
        // heap_deform_tuple is a raw C call. Catch its ERROR here so the
        // vectors and RefCell borrow unwind before the caller handles it.
        try_pg(|| tuple.deform(source, &mut values, &mut nulls))
            .unwrap_or_else(|caught| caught.rethrow());
        for i in 0..count {
            *parsing_field = i as i32 + 1;
            let src = source.attr(i);
            let dst = self.target.attr(i);
            if dst.attisdropped || nulls[i] || src.atttypid == dst.atttypid {
                continue;
            }
            let mut output_oid = pg_sys::Oid::INVALID;
            let mut varlena = false;
            let mut input_oid = pg_sys::Oid::INVALID;
            let mut input_param = pg_sys::Oid::INVALID;
            // SAFETY: both source and target types are valid row attributes.
            unsafe {
                pg_sys::getTypeOutputInfo(src.atttypid, &mut output_oid, &mut varlena);
                pg_sys::getTypeInputInfo(dst.atttypid, &mut input_oid, &mut input_param);
                let text = pg_sys::OidOutputFunctionCall(output_oid, values[i]);
                values[i] =
                    pg_sys::OidInputFunctionCall(input_oid, text, input_param, dst.atttypmod);
                pg_sys::pfree(text.cast());
            }
        }
        *parsing_field = -1;
        // heap_form_tuple is also raw; the same local boundary protects the
        // live vectors and RefCell borrow on an ERROR.
        try_pg(|| Tuple::form(self.target, &values, &nulls))
            .unwrap_or_else(|caught| caught.rethrow())
    }
}

pub(crate) fn tupledesc_match(target: TupDesc, source: TupDesc) -> bool {
    if target.natts() != source.natts() {
        error::raise_with_detail(
            PgSqlErrorCode::ERRCODE_DATATYPE_MISMATCH,
            "function return row and target table row do not match",
            format!(
                "Returned row contains {} attribute(s), but target table expects {}.",
                source.natts(),
                target.natts()
            ),
        );
    }
    for i in 0..target.natts() {
        let dst = target.attr(i);
        let src = source.attr(i);
        if dst.atttypid != src.atttypid
            && (!dst.attisdropped || dst.attlen != src.attlen || dst.attalign != src.attalign)
        {
            return false;
        }
    }
    true
}

unsafe extern "C-unwind" {
    #[link_name = "int4in"]
    fn type_input_int4in(fcinfo: pg_sys::FunctionCallInfo) -> Datum;
}

fn uses_standard_int4in(oid: pg_sys::Oid, fmgr: &pg_sys::FmgrInfo) -> bool {
    oid == pg_sys::INT4OID
        && fmgr.fn_oid.to_u32() == pg_sys::F_INT4IN
        && fmgr.fn_addr.is_some_and(|entry| {
            std::ptr::fn_addr_eq(
                entry,
                type_input_int4in as unsafe extern "C-unwind" fn(pg_sys::FunctionCallInfo) -> Datum,
            )
        })
}

fn parse_canonical_int4(text: &CStr) -> Option<u32> {
    let bytes = text.to_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut parsed = 0u32;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        parsed = parsed.checked_mul(10)?.checked_add((byte - b'0') as u32)?;
        if parsed > i32::MAX as u32 {
            return None;
        }
    }
    Some(parsed)
}

#[cfg(test)]
#[path = "../../tests/support/int4_fast_path.rs"]
mod int4_fast_path_tests;

struct TypeInput {
    oid: pg_sys::Oid,
    io_param: pg_sys::Oid,
    typmod: i32,
    fmgr: pg_sys::FmgrInfo,
    standard_int4in: bool,
}

impl TypeInput {
    fn new(oid: pg_sys::Oid, typmod: i32) -> Self {
        let mut function = pg_sys::Oid::INVALID;
        let mut io_param = pg_sys::Oid::INVALID;
        let mut fmgr = pg_sys::FmgrInfo::default();
        // SAFETY: PostgreSQL fills both output OIDs and the fmgr info.
        unsafe {
            pg_sys::getTypeInputInfo(oid, &mut function, &mut io_param);
            pg_sys::fmgr_info(function, &mut fmgr);
        }
        // A catalog change or fmgr hook can install a different input entry.
        // In that case even canonical digits must go through the selected
        // function, including its side effects and error behavior.
        let standard_int4in = uses_standard_int4in(oid, &fmgr);
        Self {
            oid,
            io_param,
            typmod,
            fmgr,
            standard_int4in,
        }
    }

    fn value(&mut self, text: &CStr) -> Datum {
        // int4in returns this Datum for a nonempty ASCII decimal in range.
        // Keep PostgreSQL's input function for signs, whitespace, underscores,
        // overflow and invalid input so its SQLSTATE and message stay intact.
        if self.standard_int4in {
            if let Some(parsed) = parse_canonical_int4(text) {
                return Datum::from(parsed as usize);
            }
        }
        // SAFETY: the input function and arguments are valid for this type.
        // FunctionCall3Coll preserves the old FunctionCall3 NULL behavior.
        unsafe {
            pg_sys::FunctionCall3Coll(
                &mut self.fmgr,
                pg_sys::Oid::INVALID,
                Datum::from(text.as_ptr() as usize),
                Datum::from(self.io_param.to_u32() as usize),
                Datum::from(self.typmod as usize),
            )
        }
    }
}

/// Values and type input functions for one target row or one FILTER call.
pub struct Former {
    desc: TupDesc,
    input: Vec<Option<TypeInput>>,
    attnum: Vec<usize>,
    values: Vec<Datum>,
    isnull: Vec<bool>,
    minfields: usize,
}

impl Former {
    /// The binary reader's cast to NUMERIC for one primitive source value.
    pub fn numeric_from_binary(kind: BinaryNumericKind, value: Datum) -> Datum {
        let function: unsafe extern "C-unwind" fn(pg_sys::FunctionCallInfo) -> Datum = match kind {
            BinaryNumericKind::Int16 => int2_numeric_call,
            BinaryNumericKind::Int32 | BinaryNumericKind::UInt16 => int4_numeric_call,
            BinaryNumericKind::Int64 | BinaryNumericKind::UInt32 => int8_numeric_call,
            BinaryNumericKind::Float4 => raw_float4_numeric,
            BinaryNumericKind::Float8 => float8_numeric_call,
        };
        // SAFETY: each callback accepts one Datum of the selected primitive kind.
        // The pgrx DirectFunctionCall1Coll guard also catches errors raised by
        // the raw float4_numeric callback.
        unsafe { pg_sys::DirectFunctionCall1Coll(Some(function), pg_sys::Oid::INVALID, value) }
    }

    pub fn init(filter: &mut Filter, desc: TupDesc) -> Self {
        Self::init_inner(filter, desc)
    }

    fn init_inner(filter: &mut Filter, desc: TupDesc) -> Self {
        let mut input = (0..desc.natts().max(filter.argtypes.len()))
            .map(|_| None)
            .collect::<Vec<_>>();
        let mut attnum = Vec::new();
        let minfields = if filter.is_set() {
            for (i, oid) in filter.argtypes.iter().copied().enumerate() {
                input[i] = Some(TypeInput::new(oid, -1));
                attnum.push(i);
            }
            attnum.len() - filter.defaults.len()
        } else {
            for (i, slot) in input.iter_mut().enumerate().take(desc.natts()) {
                let attr = desc.attr(i);
                if attr.attisdropped {
                    continue;
                }
                *slot = Some(TypeInput::new(attr.atttypid, attr.atttypmod));
                attnum.push(i);
            }
            attnum.len()
        };
        let slots = input.len();
        Self {
            desc,
            input,
            attnum,
            values: vec![Datum::from(0usize); slots],
            isnull: vec![true; slots],
            minfields,
        }
    }

    pub fn term(&mut self) {}

    pub fn minfields(&self) -> usize {
        self.minfields
    }

    pub fn maxfields(&self) -> usize {
        self.attnum.len()
    }

    pub fn attnum(&self, i: usize) -> usize {
        self.attnum[i]
    }

    pub fn type_oid(&self, physical_column: usize) -> pg_sys::Oid {
        self.input[physical_column]
            .as_ref()
            .expect("input type")
            .oid
    }

    pub fn values(&self) -> &[Datum] {
        &self.values
    }

    pub fn isnull(&self) -> &[bool] {
        &self.isnull
    }

    pub fn values_isnull_mut(&mut self) -> (&mut [Datum], &mut [bool]) {
        (&mut self.values, &mut self.isnull)
    }

    pub fn values_mut(&mut self) -> &mut [Datum] {
        &mut self.values
    }

    pub fn isnull_mut(&mut self) -> &mut [bool] {
        &mut self.isnull
    }

    pub fn set_value(&mut self, physical_column: usize, value: Datum, isnull: bool) {
        self.values[physical_column] = value;
        self.isnull[physical_column] = isnull;
    }

    pub fn apply_filter_defaults(&mut self, filter: &Filter, from: usize) {
        assert!(from >= self.minfields && from <= self.maxfields());
        for i in from..self.maxfields() {
            let (value, isnull) = filter.default_arg(i - self.minfields);
            self.set_value(self.attnum(i), value, isnull);
        }
    }

    pub fn tuple(&mut self) -> Tuple {
        // SAFETY: heap_form_tuple may ereport while the reader owns Rust rows.
        unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| self.form_tuple()) }
    }

    /// Form a BINARY row inside an outer PostgreSQL ERROR boundary.
    ///
    /// # Safety
    /// The caller must have an active `pgtry::try_pg` boundary. A PostgreSQL
    /// ERROR longjmps across this frame, so every intervening Rust value must
    /// be borrowed or trivially dropped. Only the audited BINARY path may call
    /// this method.
    pub(crate) unsafe fn tuple_in_row_boundary(&mut self) -> Tuple {
        self.form_tuple()
    }

    fn form_tuple(&mut self) -> Tuple {
        Tuple::form(
            self.desc,
            &self.values[..self.desc.natts()],
            &self.isnull[..self.desc.natts()],
        )
    }

    pub fn value_in_buffer(
        &mut self,
        checker: &mut Checker,
        buf: &[u8],
        offset: usize,
        physical_column: usize,
    ) -> Datum {
        assert!(offset < buf.len());
        // SAFETY: CSV cursor NUL-terminates each reported field in buf.
        let text = unsafe { CStr::from_ptr(buf.as_ptr().add(offset).cast::<c_char>()) };
        self.value_of_cstr(checker, text, physical_column)
    }

    pub fn value_of_cstr(
        &mut self,
        checker: &mut Checker,
        text: &CStr,
        physical_column: usize,
    ) -> Datum {
        let converted = checker.convert_cstr(text);
        self.value_of_converted_cstr(converted.as_ref(), physical_column)
    }

    pub fn value_of_converted_cstr(&mut self, text: &CStr, physical_column: usize) -> Datum {
        self.input[physical_column]
            .as_mut()
            .expect("input type")
            .value(text)
    }
}

pub(crate) enum Converted<'a> {
    Borrowed(&'a CStr),
    Allocated(*const c_char),
}

impl AsRef<CStr> for Converted<'_> {
    fn as_ref(&self) -> &CStr {
        match self {
            Self::Borrowed(text) => text,
            // SAFETY: pg_do_encoding_conversion returns NUL-terminated PG memory.
            Self::Allocated(ptr) => unsafe { CStr::from_ptr(*ptr) },
        }
    }
}

/// A FILTER function and the defaults for its trailing arguments.
pub struct Filter {
    name: Option<CString>,
    funcid: pg_sys::Oid,
    argtypes: Vec<pg_sys::Oid>,
    defaults: Vec<(Datum, bool)>,
    strict: bool,
    collation: pg_sys::Oid,
    tuple: Box<pg_sys::HeapTupleData>,
    econtext: *mut pg_sys::ExprContext,
}

#[repr(C)]
struct FilterCall {
    base: pg_sys::FunctionCallInfoBaseData,
    args: [MaybeUninit<pg_sys::NullableDatum>; pg_sys::FUNC_MAX_ARGS as usize],
}

const _: () =
    assert!(offset_of!(FilterCall, args) == offset_of!(pg_sys::FunctionCallInfoBaseData, args));

impl Filter {
    pub fn none() -> Self {
        Self {
            name: None,
            funcid: pg_sys::Oid::INVALID,
            argtypes: Vec::new(),
            defaults: Vec::new(),
            strict: false,
            collation: pg_sys::Oid::INVALID,
            tuple: Box::new(pg_sys::HeapTupleData::default()),
            econtext: ptr::null_mut(),
        }
    }

    pub fn named(name: &str) -> Self {
        let mut filter = Self::none();
        filter.name = Some(CString::new(name).expect("FILTER contains no NUL"));
        filter
    }

    pub fn is_set(&self) -> bool {
        self.name.is_some()
    }

    pub fn funcid(&self) -> pg_sys::Oid {
        self.funcid
    }

    pub fn nargs(&self) -> usize {
        self.argtypes.len()
    }

    pub fn argtypes(&self, n: usize) -> &[pg_sys::Oid] {
        &self.argtypes[..n]
    }

    pub fn default_arg(&self, i: usize) -> (Datum, bool) {
        self.defaults[i]
    }

    pub fn init(&mut self, desc: TupDesc, collation: pg_sys::Oid) -> TupleCheckStatus {
        self.init_inner(desc, collation)
    }

    fn init_inner(&mut self, desc: TupDesc, collation: pg_sys::Oid) -> TupleCheckStatus {
        let Some(name) = self.name.as_ref() else {
            return TupleCheckStatus::NoCoercion;
        };
        let (funcid, args) = resolve_filter(name);

        // SAFETY: a valid OID returned by FuncnameGetCandidates has a pg_proc
        // syscache row. The tuple is held until all fixed attributes are read.
        unsafe {
            let proc_tuple = pg_sys::SearchSysCache(
                pg_sys::SysCacheIdentifier::PROCOID as _,
                Datum::from(funcid.to_u32() as usize),
                Datum::from(0usize),
                Datum::from(0usize),
                Datum::from(0usize),
            );
            assert!(!proc_tuple.is_null(), "resolved FILTER has pg_proc row");
            let header = (*proc_tuple).t_data;
            let proc = (header.cast::<u8>())
                .add((*header).t_hoff as usize)
                .cast::<pg_sys::FormData_pg_proc>();
            let role = pg_sys::GetUserId();
            let namespace_acl = pg_sys::object_aclcheck(
                pg_sys::NamespaceRelationId,
                (*proc).pronamespace,
                role,
                pg_sys::ACL_USAGE.into(),
            );
            if namespace_acl != pg_sys::AclResult::ACLCHECK_OK {
                pg_sys::aclcheck_error(
                    namespace_acl,
                    pg_sys::ObjectType::OBJECT_SCHEMA,
                    pg_sys::get_namespace_name((*proc).pronamespace),
                );
            }
            let function_acl = pg_sys::object_aclcheck(
                pg_sys::ProcedureRelationId,
                funcid,
                role,
                pg_sys::ACL_EXECUTE.into(),
            );
            if function_acl != pg_sys::AclResult::ACLCHECK_OK {
                pg_sys::aclcheck_error(
                    function_acl,
                    pg_sys::ObjectType::OBJECT_FUNCTION,
                    pg_sys::get_func_name(funcid),
                );
            }
            self.funcid = funcid;
            self.argtypes = args;
            self.collation = collation;
            for oid in &self.argtypes {
                if [
                    pg_sys::ANYARRAYOID,
                    pg_sys::ANYELEMENTOID,
                    pg_sys::ANYNONARRAYOID,
                    pg_sys::ANYENUMOID,
                    pg_sys::ANYRANGEOID,
                    pg_sys::ANYMULTIRANGEOID,
                    pg_sys::ANYCOMPATIBLEOID,
                    pg_sys::ANYCOMPATIBLEARRAYOID,
                    pg_sys::ANYCOMPATIBLENONARRAYOID,
                    pg_sys::ANYCOMPATIBLERANGEOID,
                    pg_sys::ANYCOMPATIBLEMULTIRANGEOID,
                    pg_sys::INTERNALOID,
                ]
                .contains(oid)
                {
                    error::raise(
                        PgSqlErrorCode::ERRCODE_FEATURE_NOT_SUPPORTED,
                        format!(
                            "filter function does not support a polymorphic function and having a internal pseudo-type argument function: {}",
                            CStr::from_ptr(pg_sys::get_func_name(funcid)).to_string_lossy()
                        ),
                    );
                }
            }
            if (*proc).proretset {
                error::raise(
                    PgSqlErrorCode::ERRCODE_FEATURE_NOT_SUPPORTED,
                    "filter function must not return set",
                );
            }
            self.strict = (*proc).proisstrict;
            if (*proc).provariadic != pg_sys::Oid::INVALID {
                error::raise(
                    PgSqlErrorCode::ERRCODE_FEATURE_NOT_SUPPORTED,
                    format!(
                        "filter function does not support a valiadic function {}",
                        CStr::from_ptr(pg_sys::get_func_name(funcid)).to_string_lossy()
                    ),
                );
            }
            let target_oid = (*desc.raw()).tdtypeid;
            let return_oid = (*proc).prorettype;
            let status = if return_oid == target_oid && return_oid != pg_sys::RECORDOID {
                TupleCheckStatus::NoCoercion
            } else if return_oid == pg_sys::RECORDOID {
                let result_desc = pg_sys::build_function_result_tupdesc_t(proc_tuple);
                if result_desc.is_null() {
                    TupleCheckStatus::NeedCoercionCheck
                } else {
                    let same = tupledesc_match(desc, TupDesc::from_raw(result_desc));
                    pg_sys::FreeTupleDesc(result_desc);
                    if same {
                        TupleCheckStatus::NoCoercion
                    } else {
                        TupleCheckStatus::NeedCoercionCheck
                    }
                }
            } else {
                if pg_sys::get_typtype(return_oid) != pg_sys::TYPTYPE_COMPOSITE as c_char {
                    error::raise(
                        PgSqlErrorCode::ERRCODE_DATATYPE_MISMATCH,
                        "function return data type and target table data type do not match",
                    );
                }
                TupleCheckStatus::NeedCoercionCheck
            };
            let default_count = (*proc).pronargdefaults as usize;
            if default_count != 0 {
                self.econtext = pg_sys::CreateStandaloneExprContext();
                let mut isnull = false;
                let serialized = pg_sys::SysCacheGetAttr(
                    pg_sys::SysCacheIdentifier::PROCOID as _,
                    proc_tuple,
                    pg_sys::Anum_pg_proc_proargdefaults as i16,
                    &mut isnull,
                );
                assert!(!isnull, "pg_proc defaults are present");
                let text = pg_sys::text_to_cstring(serialized.cast_mut_ptr());
                let defaults = pg_sys::stringToNode(text).cast::<pg_sys::List>();
                pg_sys::pfree(text.cast());
                assert_eq!(pg_sys::list_length(defaults) as usize, default_count);
                for i in 0..default_count {
                    let expr = pg_sys::list_nth(defaults, i as i32).cast::<pg_sys::Expr>();
                    let state = pg_sys::ExecInitExpr(expr, ptr::null_mut());
                    let mut isnull = false;
                    let value = pg_sys::ExecEvalExpr(state, self.econtext, &mut isnull);
                    self.defaults.push((value, isnull));
                }
            }
            pg_sys::ReleaseSysCache(proc_tuple);
            status
        }
    }

    pub fn term(&mut self) {
        if !self.econtext.is_null() {
            // SAFETY: this context was allocated by Filter::init.
            unsafe { pg_sys::FreeExprContext(self.econtext, true) };
            self.econtext = ptr::null_mut();
        }
    }

    fn null_tuple(&mut self, former: &mut Former) -> Tuple {
        for (value, isnull) in former.values[..former.desc.natts()]
            .iter_mut()
            .zip(&mut former.isnull[..former.desc.natts()])
        {
            *value = Datum::from(0usize);
            *isnull = true;
        }
        former.tuple()
    }

    pub fn tuple(&mut self, former: &mut Former, parsing_field: &mut i32) -> Tuple {
        // The function pointer is protected by tuple_inner's try_pg. The
        // remaining pg_sys calls have pgrx's own boundary; wrapping this
        // method again aborts when a FILTER error is rethrown.
        self.tuple_inner(former, parsing_field)
    }

    fn tuple_inner(&mut self, former: &mut Former, parsing_field: &mut i32) -> Tuple {
        assert!(self.is_set(), "FILTER is initialized");
        if self.strict && former.isnull[..self.nargs()].contains(&true) {
            return self.null_tuple(former);
        }
        let mut flinfo = pg_sys::FmgrInfo::default();
        let nargs = self.nargs();
        let mut fcinfo = FilterCall {
            base: pg_sys::FunctionCallInfoBaseData::default(),
            args: [MaybeUninit::uninit(); pg_sys::FUNC_MAX_ARGS as usize],
        };
        // SAFETY: function OID and arguments were validated by Filter::init.
        unsafe {
            pg_sys::fmgr_info(self.funcid, &mut flinfo);
            fcinfo.base.flinfo = &mut flinfo;
            fcinfo.base.fncollation = self.collation;
            fcinfo.base.nargs = nargs as i16;
            for (i, arg) in fcinfo.args[..nargs].iter_mut().enumerate() {
                arg.write(pg_sys::NullableDatum {
                    value: former.values[i],
                    isnull: former.isnull[i],
                });
            }
            // PostgreSQL reads the header and the first nargs entries of its
            // flexible array. Keep the pointer rooted in that entire allocation.
            let call = (&raw mut fcinfo).cast::<pg_sys::FunctionCallInfoBaseData>();

            let old_context = pg_sys::CurrentMemoryContext;
            let old_owner = pg_sys::CurrentResourceOwner;
            pg_sys::BeginInternalSubTransaction(ptr::null());
            pg_sys::MemoryContextSwitchTo(old_context);
            *parsing_field = 0;
            let mut usage = MaybeUninit::uninit();
            let track_usage = pg_sys::pgstat_track_functions > i32::from(flinfo.fn_stats);
            if track_usage {
                pg_sys::pgstat_init_function_usage(call, usage.as_mut_ptr());
            }
            let result = try_pg(|| {
                (*call).isnull = false;
                flinfo.fn_addr.expect("FILTER has fmgr function")(call)
            });
            if track_usage {
                pg_sys::pgstat_end_function_usage(usage.as_mut_ptr(), true);
            }
            let datum = match result {
                Ok(datum) => datum,
                Err(caught) => {
                    pg_sys::RollbackAndReleaseCurrentSubTransaction();
                    pg_sys::MemoryContextSwitchTo(old_context);
                    pg_sys::CurrentResourceOwner = old_owner;
                    caught.rethrow();
                }
            };
            *parsing_field = -1;
            pg_sys::ReleaseCurrentSubTransaction();
            pg_sys::MemoryContextSwitchTo(old_context);
            pg_sys::CurrentResourceOwner = old_owner;
            if (*call).isnull {
                return self.null_tuple(former);
            }
            let header = datum_heap_tuple_header(datum);
            self.tuple.t_data = header;
            self.tuple.t_len = pgrx::varlena::varsize_4b(header.cast()) as u32;
            Tuple::from_raw(&mut *self.tuple)
        }
    }
}

/// Parse the FILTER signature and resolve the one exact pg_proc candidate.
fn resolve_filter(name: &CStr) -> (pg_sys::Oid, Vec<pg_sys::Oid>) {
    let source = name.to_string_lossy();
    let mut quote = false;
    let open = source.char_indices().find_map(|(i, ch)| {
        if ch == '"' {
            quote = !quote;
        }
        (ch == '(' && !quote).then_some(i)
    });
    let (func_name, signature) = if let Some(open) = open {
        let end = source.rfind(')').unwrap_or_else(|| {
            error::raise(
                PgSqlErrorCode::ERRCODE_SYNTAX_ERROR,
                format!("function call syntax error: {source}"),
            )
        });
        if !source[end + 1..].trim().is_empty() || end < open {
            error::raise(
                PgSqlErrorCode::ERRCODE_SYNTAX_ERROR,
                format!("function call syntax error: {source}"),
            );
        }
        (&source[..open], Some(&source[open + 1..end]))
    } else {
        (source.as_ref(), None)
    };
    let function = CString::new(func_name.trim()).expect("FILTER name has no NUL");
    let mut requested = Vec::new();
    if let Some(signature) = signature {
        let mut depth = 0;
        let mut quote = false;
        let mut begin = 0;
        let mut parts = Vec::new();
        for (i, ch) in signature.char_indices() {
            match ch {
                '"' => quote = !quote,
                '(' if !quote => depth += 1,
                ')' if !quote => depth -= 1,
                ',' if !quote && depth == 0 => {
                    parts.push(&signature[begin..i]);
                    begin = i + 1;
                }
                _ => {}
            }
        }
        parts.push(&signature[begin..]);
        for arg in parts.into_iter().filter(|part| !part.trim().is_empty()) {
            let arg = CString::new(arg.trim()).expect("FILTER type has no NUL");
            let mut oid = pg_sys::Oid::INVALID;
            let mut typmod = -1;
            // SAFETY: parseTypeString reports SQL errors through PostgreSQL.
            unsafe {
                pg_sys::parseTypeString(arg.as_ptr(), &mut oid, &mut typmod, ptr::null_mut())
            };
            requested.push(oid);
        }
    }
    // SAFETY: PostgreSQL owns the name list and candidate list in the current
    // memory context; both are valid through this selection.
    unsafe {
        let names = pg_sys::stringToQualifiedNameList(function.as_ptr(), ptr::null_mut());
        let nargs = if signature.is_some() {
            requested.len() as i32
        } else {
            -1
        };
        let expand_defaults = signature.is_some();
        let mut flags = 0;
        let candidates = pg_sys::FuncnameGetCandidates(
            names,
            nargs,
            ptr::null_mut(),
            expand_defaults,
            expand_defaults,
            false,
            false,
            &mut flags,
        );
        let mut found = pg_sys::Oid::INVALID;
        let mut args = Vec::new();
        let mut candidate = candidates;
        while !candidate.is_null() {
            let available = (*candidate).args.as_slice((*candidate).nargs as usize);
            if signature.is_none() || requested.is_empty() || available.starts_with(&requested) {
                if found != pg_sys::Oid::INVALID {
                    error::raise(
                        PgSqlErrorCode::ERRCODE_AMBIGUOUS_FUNCTION,
                        format!("function {source} is not unique"),
                    );
                }
                found = (*candidate).oid;
                args.extend_from_slice(available);
                if !requested.is_empty() {
                    break;
                }
            }
            candidate = (*candidate).next;
        }
        if found == pg_sys::Oid::INVALID {
            error::raise(
                PgSqlErrorCode::ERRCODE_UNDEFINED_FUNCTION,
                format!("function {source} does not exist"),
            );
        }
        (found, args)
    }
}

pub struct Checker {
    encoding: i32,
    db_encoding: i32,
    check_encoding: bool,
    check_constraints: bool,
    rel: pg_sys::Relation,
    desc: TupDesc,
    tchecker: Option<Rc<TupleCheckerInner>>,
    has_constraints: bool,
    has_not_null: bool,
    result_rel_info: *mut pg_sys::ResultRelInfo,
    estate: *mut pg_sys::EState,
    slot: *mut pg_sys::TupleTableSlot,
}

impl Checker {
    pub fn init(
        encoding: i32,
        check_constraints: bool,
        rel: &Rel,
        tchecker: Option<&TupleChecker>,
    ) -> Self {
        Self::init_inner(encoding, check_constraints, rel, tchecker)
    }

    fn init_inner(
        encoding: i32,
        check_constraints: bool,
        rel: &Rel,
        tchecker: Option<&TupleChecker>,
    ) -> Self {
        // SAFETY: GetDatabaseEncoding reads backend state.
        let db_encoding = unsafe { pg_sys::GetDatabaseEncoding() };
        let mut checker = Self {
            encoding,
            db_encoding,
            check_encoding: encoding != -1
                && (encoding != pg_sys::pg_enc::PG_SQL_ASCII as i32
                    || db_encoding != pg_sys::pg_enc::PG_SQL_ASCII as i32),
            check_constraints,
            rel: rel.raw(),
            desc: rel.descr(),
            tchecker: tchecker.map(|value| Rc::clone(&value.0)),
            has_constraints: false,
            has_not_null: false,
            result_rel_info: ptr::null_mut(),
            estate: ptr::null_mut(),
            slot: ptr::null_mut(),
        };
        checker.init_constraints();
        checker
    }

    /// Equivalent to CheckerInit with a NULL target relation.
    pub fn for_desc(desc: TupDesc) -> Self {
        Self::for_desc_with_settings(desc, -1, false)
    }

    pub fn for_desc_with_settings(desc: TupDesc, encoding: i32, check_constraints: bool) -> Self {
        let tchecker = Some(TupleChecker::create_coercion(desc).0);
        // SAFETY: reads the backend's database encoding.
        let db_encoding = unsafe { pg_sys::GetDatabaseEncoding() };
        Self {
            encoding,
            db_encoding,
            check_encoding: encoding != -1
                && (encoding != pg_sys::pg_enc::PG_SQL_ASCII as i32
                    || db_encoding != pg_sys::pg_enc::PG_SQL_ASCII as i32),
            check_constraints,
            rel: ptr::null_mut(),
            desc,
            tchecker,
            has_constraints: false,
            has_not_null: false,
            result_rel_info: ptr::null_mut(),
            estate: ptr::null_mut(),
            slot: ptr::null_mut(),
        }
    }

    pub fn set_tuple_status(&self, status: TupleCheckStatus) {
        if let Some(tchecker) = &self.tchecker {
            tchecker.set_status(status);
        }
    }

    fn init_constraints(&mut self) {
        if self.rel.is_null() {
            return;
        }
        // SAFETY: relation and descriptor are held by the loader.
        unsafe {
            let constr = (*self.desc.raw()).constr;
            if constr.is_null() {
                return;
            }
            self.has_not_null = (*constr).has_not_null;
            self.has_constraints = self.check_constraints;
            if !self.has_constraints {
                return;
            }
            self.result_rel_info =
                pg_sys::palloc0(size_of::<pg_sys::ResultRelInfo>()).cast::<pg_sys::ResultRelInfo>();
            (*self.result_rel_info).type_ = pg_sys::NodeTag::T_ResultRelInfo;
            (*self.result_rel_info).ri_RangeTableIndex = 1;
            (*self.result_rel_info).ri_RelationDesc = self.rel;
            self.estate = pg_sys::CreateExecutorState();
            (*self.estate).es_opened_result_relations = pg_sys::lappend(
                (*self.estate).es_opened_result_relations,
                self.result_rel_info.cast(),
            );
            let rte =
                pg_sys::palloc0(size_of::<pg_sys::RangeTblEntry>()).cast::<pg_sys::RangeTblEntry>();
            (*rte).type_ = pg_sys::NodeTag::T_RangeTblEntry;
            (*rte).rtekind = pg_sys::RTEKind::RTE_RELATION;
            (*rte).relid = (*self.rel).rd_id;
            (*rte).relkind = (*(*self.rel).rd_rel).relkind;
            (*rte).perminfoindex = 1;
            let permission = pg_sys::palloc0(size_of::<pg_sys::RTEPermissionInfo>())
                .cast::<pg_sys::RTEPermissionInfo>();
            (*permission).type_ = pg_sys::NodeTag::T_RTEPermissionInfo;
            (*permission).relid = (*rte).relid;
            (*permission).inh = (*rte).inh;
            (*permission).requiredPerms = pg_sys::ACL_INSERT.into();
            for i in 0..=self.desc.natts() {
                (*permission).insertedCols =
                    pg_sys::bms_add_member((*permission).insertedCols, i as i32);
            }
            let range_table = pg_sys::lappend(ptr::null_mut(), rte.cast());
            let permission_list = pg_sys::lappend(ptr::null_mut(), permission.cast());
            pg_sys::LockRelationOid((*rte).relid, pg_sys::AccessShareLock as i32);
            pg_sys::ExecCheckPermissions(range_table, permission_list, true);
            pg_sys::UnlockRelationOid((*rte).relid, pg_sys::AccessShareLock as i32);
            pg_sys::ExecInitRangeTable(
                self.estate,
                range_table,
                permission_list,
                pg_sys::bms_make_singleton(1),
            );
            self.slot = pg_sys::MakeSingleTupleTableSlot(
                self.desc.raw(),
                &raw const pg_sys::TTSOpsHeapTuple,
            );
        }
    }

    pub fn term(&mut self) {
        // SAFETY: both objects were created only by init_constraints.
        unsafe {
            if !self.slot.is_null() {
                pg_sys::ExecDropSingleTupleTableSlot(self.slot);
                self.slot = ptr::null_mut();
            }
            if !self.estate.is_null() {
                pg_sys::FreeExecutorState(self.estate);
                self.estate = ptr::null_mut();
            }
        }
    }

    pub fn tuple(&mut self, tuple: Tuple, parsing_field: &mut i32) -> Tuple {
        // pg_sys calls and error::raise already unwind through their own
        // boundary. Raw deform/form calls are protected inside tuple_inner.
        self.tuple_inner(tuple, parsing_field)
    }

    fn tuple_inner(&mut self, tuple: Tuple, parsing_field: &mut i32) -> Tuple {
        match &self.tchecker {
            Some(tchecker) => tchecker.tuple(tuple, parsing_field),
            None => tuple,
        }
    }

    pub fn constraints(&mut self, tuple: Tuple, parsing_field: &mut i32) -> Tuple {
        self.constraints_inner(tuple, parsing_field)
    }

    fn constraints_inner(&mut self, tuple: Tuple, parsing_field: &mut i32) -> Tuple {
        if self.has_constraints {
            *parsing_field = 0;
            // SAFETY: the slot, relation info, and estate belong to this checker.
            unsafe {
                pg_sys::ExecStoreHeapTuple(tuple.raw(), self.slot, false);
                pg_sys::ExecConstraints(self.result_rel_info, self.slot, self.estate);
            }
        } else if self.has_not_null
            && unsafe { (*(*tuple.raw()).t_data).t_infomask & pg_sys::HEAP_HASNULL as u16 != 0 }
        {
            let count = self.desc.natts();
            let mut values = vec![Datum::from(0usize); count];
            let mut nulls = vec![true; count];
            tuple.deform(self.desc, &mut values, &mut nulls);
            for (i, isnull) in nulls.iter().enumerate() {
                if *isnull && self.desc.attr(i).attnotnull {
                    *parsing_field = i as i32 + 1;
                    error::raise(
                        PgSqlErrorCode::ERRCODE_NOT_NULL_VIOLATION,
                        format!(
                            "null value in column \"{}\" violates not-null constraint",
                            self.desc.attr_name(i)
                        ),
                    );
                }
            }
        }
        tuple
    }

    pub(crate) fn convert_cstr<'a>(&self, text: &'a CStr) -> Converted<'a> {
        if !self.check_encoding {
            return Converted::Borrowed(text);
        }
        let len = text.to_bytes().len() as i32;
        let ascii = pg_sys::pg_enc::PG_SQL_ASCII as i32;
        if self.encoding == self.db_encoding || self.encoding == ascii {
            // SAFETY: the text pointer is valid for len bytes.
            unsafe { pg_sys::pg_verify_mbstr(self.db_encoding, text.as_ptr(), len, false) };
            return Converted::Borrowed(text);
        }
        if self.db_encoding == ascii {
            // PostgreSQL only supports validation under a backend encoding.
            // For unsupported source encodings, reject any high-bit byte.
            if self.encoding >= 0 && self.encoding < pg_sys::pg_enc::PG_SJIS as i32 {
                unsafe { pg_sys::pg_verify_mbstr(self.encoding, text.as_ptr(), len, false) };
            } else if let Some(byte) = text.to_bytes().iter().find(|&&byte| byte & 0x80 != 0) {
                error::raise(
                    PgSqlErrorCode::ERRCODE_CHARACTER_NOT_IN_REPERTOIRE,
                    format!("invalid byte value for encoding \"SQL_ASCII\": 0x{byte:02x}"),
                );
            }
            return Converted::Borrowed(text);
        }
        // SAFETY: PostgreSQL allocates the converted NUL-terminated buffer.
        let ptr = unsafe {
            pg_sys::pg_do_encoding_conversion(
                text.as_ptr().cast::<u8>().cast_mut(),
                len,
                self.encoding,
                self.db_encoding,
            )
        };
        Converted::Allocated(ptr.cast())
    }
}
