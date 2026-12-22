//! PostgreSQL function input and binary output for the sequential load path.

use std::ffi::{CStr, CString};
use std::ptr;

use pgrx::pg_sys;
use pgrx::PgSqlErrorCode;

use crate::pg::error;
use crate::pg::fd::{last_errno, Stream};
use crate::pg::fmgr::RUsage;
use crate::pg::pgtry::try_pg;
use crate::pg::srf::{Call, Datum};
use crate::pg::tuple::{TupDesc, Tuple, TupleBuf};

use super::binary_sink::BinarySink;
use super::convert::{Checker, TupleCheckStatus, TupleChecker};
use super::queue::{ParallelWriter, QueueReader};
use super::reader::{Reader, ReaderErrorState, ReaderSettings};
use super::writer::Writer;

const PROCOID_CACHE_ID: i32 = pg_sys::SysCacheIdentifier::PROCOID;

struct Selection<'a> {
    input_type: Option<&'a str>,
    writer_type: Option<&'a str>,
    input: Option<&'a str>,
    multi_process: bool,
}

fn select_options<'a>(defs: &'a [(String, String)]) -> Selection<'a> {
    let mut input_type = None;
    let mut writer_type = None;
    let mut input = None;
    let mut multi_process = false;
    for (keyword, value) in defs {
        if crate::options::keyword_is(keyword, "TYPE") {
            crate::options::assert_once(input_type.is_none(), keyword);
            input_type = Some(value.as_str());
        } else if crate::options::keyword_is(keyword, "WRITER")
            || crate::options::keyword_is(keyword, "LOADER")
        {
            crate::options::assert_once(writer_type.is_none(), keyword);
            writer_type = Some(value.as_str());
        } else if crate::options::keyword_is(keyword, "MULTI_PROCESS") {
            multi_process = crate::pg::fmgr::boolin(value);
        } else if crate::options::keyword_is(keyword, "INPUT") {
            crate::options::assert_once(input.is_none(), keyword);
            input = Some(value.as_str());
        }
    }
    if writer_type.is_some_and(|v| v.eq_ignore_ascii_case("PARALLEL")) {
        multi_process = true;
    }
    Selection {
        input_type,
        writer_type,
        input,
        multi_process,
    }
}

fn default_paths(
    reader: &mut ReaderSettings,
    relid: pg_sys::Oid,
    dup_badfile: Option<&str>,
    mut set_dup_badfile: impl FnMut(&str),
    timestamp: i64,
) {
    if reader.logfile().is_some() && reader.parse_badfile().is_some() && dup_badfile.is_some() {
        return;
    }
    let base = crate::options::default_file_base(relid, timestamp);
    let checked = |suffix: &str, what: &str| {
        let path = format!("{base}{suffix}");
        if path.len() >= crate::options::MAXPGPATH {
            error::internal(format!("default {what} file name is too long"));
        }
        path
    };
    if reader.logfile().is_none() {
        reader.set_logfile(&checked("log", "loader log"));
    }
    if reader.parse_badfile().is_none() {
        let infile = reader.infile().unwrap_or_default();
        let ext = match (infile.rfind('/'), infile.rfind('.')) {
            (Some(slash), Some(dot)) if slash < dot => &infile[dot..],
            _ => "",
        };
        reader.set_parse_badfile(&checked(&format!("prs{ext}"), "parse bad"));
    }
    if dup_badfile.is_none() {
        set_dup_badfile(&checked("dup.csv", "duplicate bad"));
    }
    super::validate_lsf_directory();
}

fn reject_same_table_paths(reader: &ReaderSettings, dup_badfile: Option<&str>) {
    let input = reader.infile().expect("checked INPUT");
    let log = reader.logfile().expect("defaulted LOGFILE");
    let parse = reader.parse_badfile().expect("defaulted PARSE_BADFILE");
    let duplicate = dup_badfile.expect("defaulted DUPLICATE_BADFILE");
    if input == log
        || input == parse
        || input == duplicate
        || log == parse
        || log == duplicate
        || parse == duplicate
    {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "INPUT, PARSE_BADFILE, DUPLICATE_BADFILE and LOGFILE cannot set the same file name.",
        );
    }
}

fn reject_same_binary_paths(reader: &ReaderSettings, output: &str) {
    let input = reader.infile().expect("checked INPUT");
    let log = reader.logfile().expect("defaulted LOGFILE");
    let parse = reader.parse_badfile().expect("defaulted PARSE_BADFILE");
    let control = format!("{output}.ctl");
    if input == log
        || input == parse
        || input == output
        || input == control
        || log == parse
        || log == output
        || log == control
        || parse == output
        || parse == control
    {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "INPUT, PARSE_BADFILE, OUTPUT, LOGFILE and sample control file cannot set the same file name.",
        );
    }
}

fn configure_table(
    defs: &[(String, String)],
    selection: &Selection<'_>,
    timestamp: i64,
) -> (ReaderSettings, Writer) {
    let writer = Writer::create(selection.writer_type);
    writer.set_multi_process(selection.multi_process);
    let mut reader = ReaderSettings::default();
    if let Some(input) = selection.input {
        reader.param("INPUT", input);
    }
    for (keyword, value) in defs {
        if crate::options::keyword_is(keyword, "TYPE")
            || crate::options::keyword_is(keyword, "WRITER")
            || crate::options::keyword_is(keyword, "LOADER")
            || crate::options::keyword_is(keyword, "MULTI_PROCESS")
            || crate::options::keyword_is(keyword, "INPUT")
        {
            continue;
        }
        if !writer.param(keyword, value) && !reader.param(keyword, value) {
            error::raise(
                PgSqlErrorCode::ERRCODE_UNDEFINED_OBJECT,
                format!("invalid keyword \"{keyword}\""),
            );
        }
    }
    if reader.infile().is_none() {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "INPUT option required",
        );
    }
    if writer.output_name().is_none() {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "OUTPUT option required",
        );
    }
    let dup_badfile = writer.dup_badfile();
    default_paths(
        &mut reader,
        writer.relid(),
        dup_badfile.as_deref(),
        |path| writer.set_dup_badfile(path),
        timestamp,
    );
    let dup_badfile = writer.dup_badfile();
    reject_same_table_paths(&reader, dup_badfile.as_deref());
    (reader, writer)
}

fn configure_binary(
    defs: &[(String, String)],
    selection: &Selection<'_>,
    timestamp: i64,
) -> (ReaderSettings, BinarySink, bool) {
    let mut sink = BinarySink::new();
    let mut reader = ReaderSettings::default();
    let mut verbose = false;
    if let Some(input) = selection.input {
        reader.param("INPUT", input);
    }
    for (keyword, value) in defs {
        if crate::options::keyword_is(keyword, "TYPE")
            || crate::options::keyword_is(keyword, "WRITER")
            || crate::options::keyword_is(keyword, "LOADER")
            || crate::options::keyword_is(keyword, "MULTI_PROCESS")
            || crate::options::keyword_is(keyword, "INPUT")
        {
            continue;
        }
        if crate::options::keyword_is(keyword, "VERBOSE") {
            verbose = crate::pg::fmgr::boolin(value);
        } else if !sink.param(keyword, value) && !reader.param(keyword, value) {
            error::raise(
                PgSqlErrorCode::ERRCODE_UNDEFINED_OBJECT,
                format!("invalid keyword \"{keyword}\""),
            );
        }
    }
    if reader.infile().is_none() {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "INPUT option required",
        );
    }
    if sink.output().is_none() {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "OUTPUT option required",
        );
    }
    default_paths(&mut reader, pg_sys::Oid::INVALID, None, |_| {}, timestamp);
    reject_same_binary_paths(&reader, sink.output().expect("checked OUTPUT"));
    (reader, sink, verbose)
}

fn configure_binary_file(
    defs: &[(String, String)],
    selection: &Selection<'_>,
    timestamp: i64,
) -> (Reader, BinarySink, bool) {
    let reader = Reader::create(selection.input_type);
    let mut sink = BinarySink::new();
    let mut verbose = false;
    if let Some(input) = selection.input {
        reader.param("INPUT", input);
    }
    for (keyword, value) in defs {
        if crate::options::keyword_is(keyword, "TYPE")
            || crate::options::keyword_is(keyword, "WRITER")
            || crate::options::keyword_is(keyword, "LOADER")
            || crate::options::keyword_is(keyword, "MULTI_PROCESS")
            || crate::options::keyword_is(keyword, "INPUT")
        {
            continue;
        }
        if crate::options::keyword_is(keyword, "VERBOSE") {
            verbose = crate::pg::fmgr::boolin(value);
        } else if !sink.param(keyword, value) && !reader.param(keyword, value) {
            error::raise(
                PgSqlErrorCode::ERRCODE_UNDEFINED_OBJECT,
                format!("invalid keyword \"{keyword}\""),
            );
        }
    }
    if reader.infile().is_none() {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "INPUT option required",
        );
    }
    if sink.output().is_none() {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "OUTPUT option required",
        );
    }
    {
        let mut settings = reader.settings_mut();
        default_paths(&mut settings, pg_sys::Oid::INVALID, None, |_| {}, timestamp);
        reject_same_binary_paths(&settings, sink.output().expect("checked OUTPUT"));
    }
    (reader, sink, verbose)
}

struct ParsedArg {
    text: Option<CString>,
    typ: pg_sys::Oid,
}

struct ParsedCall {
    name: CString,
    args: Vec<ParsedArg>,
}

fn syntax_error(input: &str) -> ! {
    error::raise(
        PgSqlErrorCode::ERRCODE_SYNTAX_ERROR,
        format!("function call syntax error: {input}"),
    )
}

fn parse_call(input: &str) -> ParsedCall {
    let bytes = input.as_bytes();
    let mut pos = 0;
    let mut quoted = false;
    let open = loop {
        let Some(&ch) = bytes.get(pos) else {
            syntax_error(input)
        };
        if ch == b'"' {
            if quoted && bytes.get(pos + 1) == Some(&b'"') {
                pos += 2;
                continue;
            }
            quoted = !quoted;
        } else if ch == b'(' && !quoted {
            break pos;
        }
        pos += 1;
    };
    let name = input[..open].trim();
    if name.is_empty() {
        syntax_error(input)
    }
    let name = CString::new(name).unwrap_or_else(|_| syntax_error(input));
    pos = open + 1;
    let mut args = Vec::new();
    let mut after_comma = false;
    loop {
        while bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
            pos += 1;
        }
        if bytes.get(pos) == Some(&b')') {
            if after_comma {
                syntax_error(input)
            }
            pos += 1;
            if !input[pos..].trim().is_empty() {
                syntax_error(input)
            }
            return ParsedCall { name, args };
        }
        after_comma = false;
        if args.len() >= pg_sys::FUNC_MAX_ARGS as usize {
            error::raise(
                PgSqlErrorCode::ERRCODE_TOO_MANY_ARGUMENTS,
                format!(
                    "functions cannot have more than {} arguments",
                    pg_sys::FUNC_MAX_ARGS
                ),
            );
        }
        let arg = if bytes.get(pos) == Some(&b'\'') {
            pos += 1;
            let mut text = Vec::new();
            loop {
                let Some(&ch) = bytes.get(pos) else {
                    syntax_error(input)
                };
                pos += 1;
                if ch == b'\'' {
                    if bytes.get(pos) == Some(&b'\'') {
                        text.push(b'\'');
                        pos += 1;
                    } else {
                        break;
                    }
                } else {
                    text.push(ch);
                }
            }
            ParsedArg {
                text: Some(CString::new(text).unwrap_or_else(|_| syntax_error(input))),
                typ: pg_sys::UNKNOWNOID,
            }
        } else if bytes
            .get(pos..pos.saturating_add(4))
            .is_some_and(|s| s.eq_ignore_ascii_case(b"NULL"))
        {
            pos += 4;
            ParsedArg {
                text: None,
                typ: pg_sys::UNKNOWNOID,
            }
        } else {
            let mut negative = false;
            while matches!(bytes.get(pos), Some(b'+' | b'-')) {
                if bytes[pos] == b'-' {
                    if bytes.get(pos + 1) == Some(&b'-') {
                        syntax_error(input)
                    }
                    negative = !negative;
                }
                pos += 1;
                while bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
                    pos += 1;
                }
            }
            let begin = pos;
            while bytes
                .get(pos)
                .is_some_and(|ch| !ch.is_ascii_whitespace() && *ch != b',' && *ch != b')')
            {
                pos += 1;
            }
            if begin == pos {
                syntax_error(input)
            }
            let token = &input[begin..pos];
            let text = format!("{}{}", if negative { '-' } else { '+' }, token);
            let typ = match text.parse::<i64>() {
                Ok(v) if i32::try_from(v).is_ok() => pg_sys::INT4OID,
                Ok(_) => pg_sys::INT8OID,
                Err(_) => pg_sys::NUMERICOID,
            };
            ParsedArg {
                text: Some(CString::new(text).unwrap_or_else(|_| syntax_error(input))),
                typ,
            }
        };
        args.push(arg);
        while bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
            pos += 1;
        }
        match bytes.get(pos) {
            Some(b',') => {
                pos += 1;
                after_comma = true;
            }
            Some(b')') => {}
            _ => syntax_error(input),
        }
    }
}

unsafe fn assign_input_arg(
    fcinfo: pg_sys::FunctionCallInfo,
    index: usize,
    arg: &ParsedArg,
    typ: pg_sys::Oid,
    strict: bool,
) {
    let out = (*fcinfo).args.as_mut_ptr().add(index);
    if let Some(text) = &arg.text {
        let mut typinput = pg_sys::Oid::INVALID;
        let mut typioparam = pg_sys::Oid::INVALID;
        pg_sys::getTypeInputInfo(typ, &mut typinput, &mut typioparam);
        (*out).value =
            pg_sys::OidInputFunctionCall(typinput, text.as_ptr() as *mut _, typioparam, -1);
        (*out).isnull = false;
    } else {
        if strict {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                format!("function is strict, but argument {index} is NULL"),
            );
        }
        (*out).isnull = true;
    }
}

pub(crate) struct FunctionSource {
    flinfo: Box<pg_sys::FmgrInfo>,
    fcinfo: pg_sys::FunctionCallInfo,
    result: Box<pg_sys::ReturnSetInfo>,
    arg_econtext: *mut pg_sys::ExprContext,
    estate: *mut pg_sys::EState,
    slot: *mut pg_sys::TupleTableSlot,
    tuple: Box<pg_sys::HeapTupleData>,
    no_coercion: bool,
    count: i64,
}

struct MemorySwitch(pg_sys::MemoryContext);

impl Drop for MemorySwitch {
    fn drop(&mut self) {
        // SAFETY: the previous memory context remains live for this load.
        unsafe { pg_sys::MemoryContextSwitchTo(self.0) };
    }
}

fn load_rows(
    limit: i64,
    context: pg_sys::MemoryContext,
    mut next: impl FnMut() -> Option<Tuple>,
    mut insert: impl FnMut(Tuple),
) -> i64 {
    // SAFETY: WriterInit created a live per-row context. The guard restores
    // the caller's context on normal return and on PostgreSQL ERROR unwind.
    let _restore = MemorySwitch(unsafe { pg_sys::MemoryContextSwitchTo(context) });
    let mut count = 0;
    while count < limit {
        // SAFETY: this is the CHECK_FOR_INTERRUPTS() fast path used by the C
        // loader. ProcessInterrupts only runs when PostgreSQL set the flag.
        unsafe {
            if pg_sys::InterruptPending != 0 {
                pg_sys::ProcessInterrupts();
            }
        }
        let Some(tuple) = next() else { break };
        insert(tuple);
        count += 1;
        // SAFETY: no tuple from this iteration is used after the reset.
        unsafe { crate::pg::raw::MemoryContextReset(context) };
    }
    count
}

fn load_queue_rows(
    limit: i64,
    context: pg_sys::MemoryContext,
    queue: &mut QueueReader,
    mut insert: impl FnMut(Tuple),
) -> i64 {
    // SAFETY: the writer owns this per-row context until close.
    let _restore = MemorySwitch(unsafe { pg_sys::MemoryContextSwitchTo(context) });
    let mut count = 0;
    while count < limit {
        // SAFETY: PostgreSQL's CHECK_FOR_INTERRUPTS() fast path.
        unsafe {
            if pg_sys::InterruptPending != 0 {
                pg_sys::ProcessInterrupts();
            }
        }
        let Some(image) = queue.next_image() else {
            break;
        };
        let mut tuple_buf = TupleBuf::over(image);
        insert(tuple_buf.tuple());
        count += 1;
        // SAFETY: writer consumed the tuple before queue receives again.
        unsafe { crate::pg::raw::MemoryContextReset(context) };
    }
    count
}

fn begin_log(reader: &ReaderSettings, verbose: bool, ru0: &RUsage) -> String {
    let input = reader.infile().expect("checked INPUT");
    super::logger::create(
        reader.logfile().expect("defaulted LOGFILE"),
        verbose,
        input.starts_with(':'),
    );
    let start = crate::options::timeval_to_cstring(ru0.wall());
    super::logger::log(
        pg_sys::INFO as i32,
        &format!("\npg_bulkload {} on {start}\n\n", super::VERSION),
    );
    super::logger::log(pg_sys::INFO as i32, &reader.dump_common_params());
    start
}

fn begin_file_log(reader: &Reader, verbose: bool, ru0: &RUsage) -> String {
    let input = reader.infile().expect("checked INPUT");
    super::logger::create(
        &reader.logfile().expect("defaulted LOGFILE"),
        verbose,
        input.starts_with(':'),
    );
    let start = crate::options::timeval_to_cstring(ru0.wall());
    super::logger::log(
        pg_sys::INFO as i32,
        &format!("\npg_bulkload {} on {start}\n\n", super::VERSION),
    );
    reader.dump_params();
    start
}

fn dump_binary_writer(sink: &BinarySink, multi_process: bool, verbose: bool) {
    let output = ReaderSettings::quote_string(sink.output().expect("checked OUTPUT"));
    super::logger::log(
        pg_sys::INFO as i32,
        &format!(
            "OUTPUT = {output}\nMULTI_PROCESS = {}\nVERBOSE = {}\n",
            if multi_process { "YES" } else { "NO" },
            if verbose { "YES" } else { "NO" }
        ),
    );
    super::logger::log(pg_sys::INFO as i32, &sink.dump_params());
}

impl FunctionSource {
    pub(crate) fn open(name: &str, desc: TupDesc, collation: pg_sys::Oid) -> Self {
        if name.eq_ignore_ascii_case("stdin") {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "cannot load from STDIN in the case of \"TYPE = FUNCTION\"",
            );
        }
        let parsed = parse_call(name);

        // SAFETY: all pointers passed to PostgreSQL belong to this backend and
        // remain live until close. The function call and ReturnSetInfo are boxed
        // so that PostgreSQL's pointers to them remain stable.
        unsafe {
            let names = pg_sys::stringToQualifiedNameList(parsed.name.as_ptr(), ptr::null_mut());
            let nargs = parsed.args.len() as i32;
            let mut argtypes: Vec<pg_sys::Oid> = parsed.args.iter().map(|a| a.typ).collect();
            let mut flags = 0;
            let candidates = pg_sys::FuncnameGetCandidates(
                names,
                nargs,
                ptr::null_mut(),
                true,
                true,
                false,
                false,
                &mut flags,
            );
            let mut matches = ptr::null_mut();
            let nmatched =
                pg_sys::func_match_argtypes(nargs, argtypes.as_mut_ptr(), candidates, &mut matches);
            if nmatched != 1 || matches.is_null() {
                let signature =
                    pg_sys::func_signature_string(names, nargs, ptr::null_mut(), argtypes.as_ptr());
                let signature = CStr::from_ptr(signature).to_string_lossy();
                if nmatched == 0 {
                    error::raise(
                        PgSqlErrorCode::ERRCODE_UNDEFINED_FUNCTION,
                        format!("function {signature} does not exist"),
                    );
                }
                error::raise(
                    PgSqlErrorCode::ERRCODE_AMBIGUOUS_FUNCTION,
                    format!("function {signature} is not unique"),
                );
            }
            let oid = (*matches).oid;
            let mut flinfo = Box::new(pg_sys::FmgrInfo::default());
            pg_sys::fmgr_info(oid, flinfo.as_mut());
            assert!(flinfo.fn_addr.is_some(), "fmgr_info set fn_addr");
            if !flinfo.fn_retset {
                error::raise(
                    PgSqlErrorCode::ERRCODE_FEATURE_NOT_SUPPORTED,
                    "function must return set",
                );
            }
            let return_type = pg_sys::get_func_rettype(oid);
            let target_type = (*desc.raw()).tdtypeid;
            let mut no_coercion = return_type == target_type && target_type != pg_sys::RECORDOID;
            if return_type == pg_sys::RECORDOID {
                let ftup =
                    pg_sys::SearchSysCache1(PROCOID_CACHE_ID, pg_sys::Datum::from(u32::from(oid)));
                if ftup.is_null() {
                    error::internal("function pg_proc tuple not found");
                }
                let returned = pg_sys::build_function_result_tupdesc_t(ftup);
                if !returned.is_null() {
                    // The C FUNCTION parser checks the attribute count here
                    // and then selects NO_COERCION for an OUT-parameter row.
                    super::convert::tupledesc_match(desc, TupDesc::from_raw(returned));
                    no_coercion = true;
                    pg_sys::FreeTupleDesc(returned);
                }
                pg_sys::ReleaseSysCache(ftup);
            } else if pg_sys::get_typtype(return_type) as u8 != pg_sys::TYPTYPE_COMPOSITE {
                error::raise(
                    PgSqlErrorCode::ERRCODE_DATATYPE_MISMATCH,
                    "function return data type and target table data type do not match",
                );
            }

            let estate = pg_sys::CreateExecutorState();
            let econtext = pg_sys::MakePerTupleExprContext(estate);
            let expected = pg_sys::CreateTupleDescCopy(desc.raw());
            for i in 0..desc.natts() as i32 {
                (*pg_sys::TupleDescAttr(expected, i)).attnotnull =
                    (*pg_sys::TupleDescAttr(desc.raw(), i)).attnotnull;
                pg_sys::populate_compact_attribute(expected, i);
            }
            let mut result = Box::new(pg_sys::ReturnSetInfo::default());
            result.type_ = pg_sys::NodeTag::T_ReturnSetInfo;
            result.econtext = econtext;
            result.expectedDesc = expected;
            result.allowedModes = (pg_sys::SetFunctionReturnMode::SFRM_ValuePerCall
                | pg_sys::SetFunctionReturnMode::SFRM_Materialize)
                as i32;
            result.returnMode = pg_sys::SetFunctionReturnMode::SFRM_ValuePerCall;
            result.isDone = pg_sys::ExprDoneCond::ExprSingleResult;
            let slot = pg_sys::MakeSingleTupleTableSlot(expected, &pg_sys::TTSOpsHeapTuple);
            let mut declared_types = ptr::null_mut();
            let mut declared_nargs = 0;
            pg_sys::get_func_signature(oid, &mut declared_types, &mut declared_nargs);
            let fcinfo_size = std::mem::offset_of!(pg_sys::FunctionCallInfoBaseData, args)
                + std::mem::size_of::<pg_sys::NullableDatum>() * declared_nargs as usize;
            let fcinfo = pg_sys::palloc0(fcinfo_size) as pg_sys::FunctionCallInfo;
            (*fcinfo).flinfo = flinfo.as_mut();
            (*fcinfo).resultinfo = result.as_mut() as *mut _ as *mut pg_sys::Node;
            (*fcinfo).fncollation = collation;
            (*fcinfo).nargs = declared_nargs as i16;
            let nvargs = (*matches).nvargs as usize;
            let ndargs = (*matches).ndargs as usize;
            let fixed = parsed.args.len() - nvargs;
            for (i, arg) in parsed.args[..fixed].iter().enumerate() {
                assign_input_arg(fcinfo, i, arg, *declared_types.add(i), flinfo.fn_strict);
            }
            let mut assigned = fixed;
            if nvargs > 0 {
                let element_type = pg_sys::get_func_variadictype(oid);
                let mut elmlen = 0;
                let mut elmbyval = false;
                let mut elmalign = 0;
                let mut elmdelim = 0;
                let mut elmioparam = pg_sys::Oid::INVALID;
                let mut input_func = pg_sys::Oid::INVALID;
                pg_sys::get_type_io_data(
                    element_type,
                    pg_sys::IOFuncSelector::IOFunc_input,
                    &mut elmlen,
                    &mut elmbyval,
                    &mut elmalign,
                    &mut elmdelim,
                    &mut elmioparam,
                    &mut input_func,
                );
                let mut elems = vec![pg_sys::Datum::from(0usize); nvargs];
                let mut nulls = vec![false; nvargs];
                for (j, arg) in parsed.args[fixed..].iter().enumerate() {
                    if let Some(text) = &arg.text {
                        elems[j] = pg_sys::OidInputFunctionCall(
                            input_func,
                            text.as_ptr() as *mut _,
                            elmioparam,
                            -1,
                        );
                    } else {
                        nulls[j] = true;
                    }
                }
                let mut dims = [nvargs as i32];
                let mut lbs = [1];
                let array = pg_sys::construct_md_array(
                    elems.as_mut_ptr(),
                    nulls.as_mut_ptr(),
                    1,
                    dims.as_mut_ptr(),
                    lbs.as_mut_ptr(),
                    element_type,
                    elmlen as i32,
                    elmbyval,
                    elmalign,
                );
                let out = (*fcinfo).args.as_mut_ptr().add(assigned);
                (*out).value = pg_sys::Datum::from(array as usize);
                (*out).isnull = false;
                assigned += 1;
            }
            let mut arg_econtext = ptr::null_mut();
            if ndargs > 0 {
                let ftup =
                    pg_sys::SearchSysCache1(PROCOID_CACHE_ID, pg_sys::Datum::from(u32::from(oid)));
                if ftup.is_null() {
                    error::internal("function pg_proc tuple not found");
                }
                let mut isnull = false;
                let defaults_datum = pg_sys::SysCacheGetAttr(
                    PROCOID_CACHE_ID,
                    ftup,
                    pg_sys::Anum_pg_proc_proargdefaults as pg_sys::AttrNumber,
                    &mut isnull,
                );
                if isnull {
                    error::internal("function default arguments missing");
                }
                let defaults_text = pg_sys::DatumGetPointer(defaults_datum) as *const pg_sys::text;
                let defaults_string = pg_sys::text_to_cstring(defaults_text);
                let defaults = pg_sys::stringToNode(defaults_string).cast::<pg_sys::List>();
                let start = pg_sys::list_length(defaults) - ndargs as i32;
                arg_econtext = pg_sys::CreateStandaloneExprContext();
                for j in 0..ndargs {
                    let expr = pg_sys::list_nth(defaults, start + j as i32).cast::<pg_sys::Expr>();
                    let state = pg_sys::ExecInitExpr(expr, ptr::null_mut());
                    let out = (*fcinfo).args.as_mut_ptr().add(assigned + j);
                    (*out).value = pg_sys::ExecEvalExpr(state, arg_econtext, &mut (*out).isnull);
                }
                assigned += ndargs;
                pg_sys::ReleaseSysCache(ftup);
            }
            if assigned != declared_nargs as usize {
                error::internal("function argument count mismatch");
            }
            if !declared_types.is_null() {
                pg_sys::pfree(declared_types.cast());
            }
            Self {
                flinfo,
                fcinfo,
                result,
                arg_econtext,
                estate,
                slot,
                tuple: Box::new(pg_sys::HeapTupleData::default()),
                no_coercion,
                count: 0,
            }
        }
    }

    /// # Safety
    /// The caller must enclose each call in try_pg to catch PostgreSQL ERRORs.
    pub(crate) unsafe fn next(&mut self) -> Option<Tuple> {
        // SAFETY: open prepared PostgreSQL's function call and the
        // tuple header remains valid until the next call or context reset.
        unsafe {
            if !self.result.setResult.is_null() {
                // The caller's try_pg guard covers both PostgreSQL calls.
                if !crate::pg::raw::tuplestore_gettupleslot(
                    self.result.setResult,
                    true,
                    false,
                    self.slot,
                ) {
                    return None;
                }
                let datum = crate::pg::raw::ExecFetchSlotHeapTupleDatum(self.slot);
                return Some(self.set_tuple(datum));
            }
            // PostgreSQL initializes the fields needed by pgstat_end_function_usage.
            // With function tracking disabled, it initializes only fs.
            let mut usage = std::mem::MaybeUninit::uninit();
            let usage = usage.as_mut_ptr();
            crate::pg::raw::pgstat_init_function_usage(self.fcinfo, usage);
            (*self.fcinfo).isnull = false;
            self.result.isDone = pg_sys::ExprDoneCond::ExprSingleResult;
            // FunctionCallInvoke requires a valid address on each invocation.
            // Reload it here because the callee can replace the address.
            let datum = self.flinfo.fn_addr.unwrap_unchecked()(self.fcinfo);
            crate::pg::raw::pgstat_end_function_usage(
                usage,
                self.result.isDone != pg_sys::ExprDoneCond::ExprMultipleResult,
            );
            if self.result.returnMode == pg_sys::SetFunctionReturnMode::SFRM_ValuePerCall {
                if self.result.isDone == pg_sys::ExprDoneCond::ExprEndResult {
                    return None;
                }
                if (*self.fcinfo).isnull {
                    error::raise(
                        PgSqlErrorCode::ERRCODE_NULL_VALUE_NOT_ALLOWED,
                        "function returning set of rows cannot return null value",
                    );
                }
                Some(self.set_tuple(datum))
            } else if self.result.returnMode == pg_sys::SetFunctionReturnMode::SFRM_Materialize {
                if self.result.isDone != pg_sys::ExprDoneCond::ExprSingleResult {
                    error::raise(
                        PgSqlErrorCode::ERRCODE_E_R_I_E_SRF_PROTOCOL_VIOLATED,
                        "table-function protocol for materialize mode was not followed",
                    );
                }
                if self.result.setResult.is_null() {
                    None
                } else {
                    self.next()
                }
            } else {
                error::raise(
                    PgSqlErrorCode::ERRCODE_E_R_I_E_SRF_PROTOCOL_VIOLATED,
                    "unrecognized table-function returnMode",
                )
            }
        }
    }

    pub(crate) fn no_coercion(&self) -> bool {
        self.no_coercion
    }

    pub(crate) fn count(&self) -> i64 {
        self.count
    }

    pub(crate) fn last_record(&mut self, desc: TupDesc) -> Vec<u8> {
        assert!(self.count > 0);
        Tuple::from_raw(self.tuple.as_mut()).format_bulkload_record_bytes(desc)
    }

    unsafe fn set_tuple(&mut self, datum: pg_sys::Datum) -> Tuple {
        // The enclosing try_pg covers PostgreSQL ERROR from detoasting.
        // This is the PG18 DatumGetHeapTupleHeader macro used by the C parser.
        let header: pg_sys::HeapTupleHeader =
            unsafe { crate::pg::raw::pg_detoast_datum(datum.cast_mut_ptr()) }.cast();
        self.tuple.t_data = header;
        self.tuple.t_len = pgrx::varlena::varsize_4b(header.cast()) as u32;
        self.count += 1;
        Tuple::from_raw(self.tuple.as_mut())
    }

    pub(crate) fn close(self) {
        // SAFETY: these resources were allocated by PostgreSQL in open.
        unsafe {
            pg_sys::ExecDropSingleTupleTableSlot(self.slot);
            if !self.result.setResult.is_null() {
                pg_sys::tuplestore_end(self.result.setResult);
            }
            if !self.arg_econtext.is_null() {
                pg_sys::FreeExprContext(self.arg_econtext, true);
            }
            pg_sys::FreeExprContext(self.result.econtext, true);
            pg_sys::FreeExecutorState(self.estate);
            pg_sys::pfree(self.fcinfo as *mut _);
        }
    }
}

struct FunctionReader {
    settings: ReaderSettings,
    source: FunctionSource,
    checker: Checker,
    errors: ReaderErrorState,
    parse_fp: Option<Stream>,
    desc: TupDesc,
    stopped: bool,
}

impl FunctionReader {
    fn new(
        settings: ReaderSettings,
        source: FunctionSource,
        checker: Checker,
        desc: TupDesc,
    ) -> Self {
        let errors = ReaderErrorState::new(&settings);
        Self {
            settings,
            source,
            checker,
            errors,
            parse_fp: None,
            desc,
            stopped: false,
        }
    }

    fn next(&mut self) -> Option<Tuple> {
        if self.stopped {
            return None;
        }
        loop {
            let mut parsing_field = -1;
            let attempted = try_pg(|| {
                let tuple = unsafe { self.source.next() }?;
                let tuple = self.checker.tuple(tuple, &mut parsing_field);
                Some(self.checker.constraints(tuple, &mut parsing_field))
            });
            match attempted {
                Ok(tuple) => return tuple,
                Err(caught) => {
                    let count = self.source.count();
                    let desc = self.desc;
                    let (errors, source, parse_fp) =
                        (&mut self.errors, &mut self.source, &mut self.parse_fp);
                    self.stopped = errors.reject(caught, parsing_field, count, |path| {
                        let stream = parse_fp.get_or_insert_with(|| {
                            let name = CString::new(path).expect("badfile path has no NUL");
                            Stream::allocate(&name, c"w").unwrap_or_else(|errno| {
                                error::raise_file(
                                    errno,
                                    format!("could not open parse bad file \"{path}\""),
                                )
                            })
                        });
                        let record = source.last_record(desc);
                        if !stream.write_all(&record) || !stream.put_byte(b'\n') || !stream.flush()
                        {
                            error::raise_file(
                                last_errno(),
                                format!("could not write parse badfile \"{path}\""),
                            );
                        }
                    });
                    if self.stopped {
                        return None;
                    }
                }
            }
        }
    }

    fn limit(&self) -> i64 {
        self.settings.limit()
    }

    fn parse_errors(&self) -> i64 {
        self.errors.parse_errors()
    }

    fn close(mut self, on_error: bool) -> i64 {
        self.source.close();
        self.checker.term();
        if !on_error {
            if let Some(stream) = self.parse_fp.take() {
                if let Err(errno) = stream.free() {
                    if let Some(path) = self.settings.parse_badfile() {
                        error::warn_file(
                            errno,
                            format!("could not close parse bad file \"{path}\""),
                        );
                    }
                }
            }
        }
        0
    }
}

fn run_function_table(
    call: Call,
    defs: &[(String, String)],
    selection: &Selection<'_>,
    result_desc: TupDesc,
    ru0: RUsage,
) -> Datum {
    let (mut settings, writer) = configure_table(defs, selection, ru0.wall().0);
    let mut reader = None;
    let mut tuple_checker = None;
    let initialized = try_pg(|| {
        settings.init();
        if writer.truncate() {
            super::truncate_table(writer.relid());
        }
        writer.init();
        let rel = writer
            .relation()
            .expect("initialized table writer has relation");
        let desc = writer
            .tupdesc()
            .expect("initialized table writer has descriptor");
        let tchecker = Box::new(TupleChecker::create_coercion(desc));
        let (encoding, check_constraints) = settings.checker_settings();
        let checker = Checker::init(encoding, check_constraints, &rel, Some(&tchecker));
        if encoding != -1 {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"ENCODING\" in \"TYPE = FUNCTION\"",
            );
        }
        let source = FunctionSource::open(
            settings.infile().expect("checked INPUT"),
            desc,
            call.collation(),
        );
        if source.no_coercion() {
            checker.set_tuple_status(TupleCheckStatus::NoCoercion);
        }
        reader = Some(FunctionReader::new(settings, source, checker, desc));
        tuple_checker = Some(tchecker);
    });
    if let Err(caught) = initialized {
        writer.abort();
        caught.rethrow();
    }
    let _keep_tuple_checker_live = tuple_checker.expect("initialized tuple checker");
    let started = try_pg(|| {
        begin_log(
            &reader.as_ref().expect("initialized reader").settings,
            writer.verbose(),
            &ru0,
        )
    });
    let start = match started {
        Ok(start) => start,
        Err(caught) => {
            writer.abort();
            reader.take().expect("initialized reader").close(true);
            super::logger::close();
            caught.rethrow();
        }
    };
    let result = try_pg(|| {
        writer.dump_params();
        super::logger::log(pg_sys::INFO as i32, "\n");
        let rd = reader.as_mut().expect("initialized reader");
        let count = load_rows(
            rd.limit(),
            writer.context(),
            || rd.next(),
            |tuple| writer.insert(tuple),
        );
        let parse_errors = rd.parse_errors();
        let writer_result = writer.close(false);
        let skipped = reader.take().expect("initialized reader").close(false);
        (count, parse_errors, writer_result, skipped)
    });
    let (count, parse_errors, writer_result, skipped) = match result {
        Ok(result) => result,
        Err(caught) => {
            let mut line = caught.message().unwrap_or(b"(null)").to_vec();
            line.push(b'\n');
            super::logger::log_bytes(pg_sys::INFO as i32, &line);
            let cleaned = try_pg(|| {
                writer.abort();
                if let Some(rd) = reader.take() {
                    rd.close(true);
                }
            });
            super::logger::close();
            match cleaned {
                Ok(()) => caught.rethrow(),
                Err(cleanup_error) => cleanup_error.rethrow(),
            }
        }
    };
    crate::options::finish_report(
        result_desc,
        crate::options::ReportStart(ru0, &start),
        skipped,
        count - writer_result.num_dup_new,
        parse_errors,
        writer_result.num_dup_new,
        writer_result.num_dup_old,
    )
}

fn run_function_binary(
    call: Call,
    defs: &[(String, String)],
    selection: &Selection<'_>,
    result_desc: TupDesc,
    ru0: RUsage,
) -> Datum {
    let (mut settings, mut sink, verbose) = configure_binary(defs, selection, ru0.wall().0);
    let mut reader = None;
    let initialized = try_pg(|| {
        settings.init();
        sink.init();
        let desc = sink.tuple_desc();
        let checker = Checker::for_desc(desc);
        let (encoding, _) = settings.checker_settings();
        if encoding != -1 {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"ENCODING\" in \"TYPE = FUNCTION\"",
            );
        }
        let source = FunctionSource::open(
            settings.infile().expect("checked INPUT"),
            desc,
            call.collation(),
        );
        if source.no_coercion() {
            checker.set_tuple_status(TupleCheckStatus::NoCoercion);
        }
        reader = Some(FunctionReader::new(settings, source, checker, desc));
    });
    if let Err(caught) = initialized {
        sink.close(true);
        caught.rethrow();
    }
    let started = try_pg(|| {
        begin_log(
            &reader.as_ref().expect("initialized reader").settings,
            verbose,
            &ru0,
        )
    });
    let start = match started {
        Ok(start) => start,
        Err(caught) => {
            sink.close(true);
            reader.take().expect("initialized reader").close(true);
            super::logger::close();
            caught.rethrow();
        }
    };
    let result = try_pg(|| {
        dump_binary_writer(&sink, selection.multi_process, verbose);
        super::logger::log(pg_sys::INFO as i32, "\n");
        let rd = reader.as_mut().expect("initialized reader");
        let count = load_rows(
            rd.limit(),
            sink.context(),
            || rd.next(),
            |tuple| sink.insert(tuple),
        );
        let parse_errors = rd.parse_errors();
        sink.set_count(count);
        let writer_result = sink.close(false);
        let skipped = reader.take().expect("initialized reader").close(false);
        (count, parse_errors, writer_result, skipped)
    });
    let (count, parse_errors, writer_result, skipped) = match result {
        Ok(result) => result,
        Err(caught) => {
            let mut line = caught.message().unwrap_or(b"(null)").to_vec();
            line.push(b'\n');
            super::logger::log_bytes(pg_sys::INFO as i32, &line);
            let cleaned = try_pg(|| {
                sink.close(true);
                if let Some(rd) = reader.take() {
                    rd.close(true);
                }
            });
            super::logger::close();
            match cleaned {
                Ok(()) => caught.rethrow(),
                Err(cleanup_error) => cleanup_error.rethrow(),
            }
        }
    };
    crate::options::finish_report(
        result_desc,
        crate::options::ReportStart(ru0, &start),
        skipped,
        count - writer_result.num_dup_new,
        parse_errors,
        writer_result.num_dup_new,
        writer_result.num_dup_old,
    )
}

fn run_function_parallel(
    call: Call,
    defs: &[(String, String)],
    selection: &Selection<'_>,
    result_desc: TupDesc,
    ru0: RUsage,
) -> Datum {
    let (mut settings, writer) = configure_table(defs, selection, ru0.wall().0);
    let mut reader = None;
    let mut parallel = None;
    let initialized = try_pg(|| {
        settings.init();
        if writer.truncate() {
            super::truncate_table(writer.relid());
        }
        parallel = Some(ParallelWriter::init(
            &writer.settings(),
            settings.logfile().expect("defaulted LOGFILE"),
        ));
        let p = parallel.as_ref().expect("initialized parallel writer");
        let (encoding, check_constraints) = settings.checker_settings();
        let checker = Checker::init(
            encoding,
            check_constraints,
            p.relation(),
            Some(p.tuple_checker()),
        );
        if encoding != -1 {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"ENCODING\" in \"TYPE = FUNCTION\"",
            );
        }
        let desc = p.tupdesc();
        let source = FunctionSource::open(
            settings.infile().expect("checked INPUT"),
            desc,
            call.collation(),
        );
        if source.no_coercion() {
            checker.set_tuple_status(TupleCheckStatus::NoCoercion);
        }
        reader = Some(FunctionReader::new(settings, source, checker, desc));
    });
    if let Err(caught) = initialized {
        if let Some(p) = parallel.as_mut() {
            p.abort();
        }
        caught.rethrow();
    }
    let started = try_pg(|| {
        begin_log(
            &reader.as_ref().expect("initialized reader").settings,
            writer.verbose(),
            &ru0,
        )
    });
    let start = match started {
        Ok(start) => start,
        Err(caught) => {
            if let Some(p) = parallel.as_mut() {
                p.abort();
            }
            reader.take().expect("initialized reader").close(true);
            super::logger::close();
            caught.rethrow();
        }
    };
    let result = try_pg(|| {
        writer.dump_params();
        super::logger::log(pg_sys::INFO as i32, "\n");
        let rd = reader.as_mut().expect("initialized reader");
        let p = parallel.as_mut().expect("initialized parallel writer");
        let count = load_rows(
            rd.limit(),
            p.context(),
            || rd.next(),
            |tuple| p.insert(tuple),
        );
        let parse_errors = rd.parse_errors();
        let (_, writer_result) = parallel
            .as_mut()
            .expect("initialized parallel writer")
            .close();
        drop(parallel.take());
        let skipped = reader.take().expect("initialized reader").close(false);
        (count, parse_errors, writer_result, skipped)
    });
    let (count, parse_errors, writer_result, skipped) = match result {
        Ok(result) => result,
        Err(caught) => {
            let mut line = caught.message().unwrap_or(b"(null)").to_vec();
            line.push(b'\n');
            super::logger::log_bytes(pg_sys::INFO as i32, &line);
            let cleaned = try_pg(|| {
                if let Some(p) = parallel.as_mut() {
                    p.abort();
                }
                drop(parallel.take());
                if let Some(rd) = reader.take() {
                    rd.close(true);
                }
            });
            super::logger::close();
            match cleaned {
                Ok(()) => caught.rethrow(),
                Err(cleanup_error) => cleanup_error.rethrow(),
            }
        }
    };
    crate::options::finish_report(
        result_desc,
        crate::options::ReportStart(ru0, &start),
        skipped,
        count - writer_result.num_dup_new,
        parse_errors,
        writer_result.num_dup_new,
        writer_result.num_dup_old,
    )
}

fn run_file_binary(
    call: Call,
    defs: &[(String, String)],
    selection: &Selection<'_>,
    result_desc: TupDesc,
    ru0: RUsage,
) -> Datum {
    let (rd, mut sink, verbose) = configure_binary_file(defs, selection, ru0.wall().0);
    let mut reader = Some(rd);
    let initialized = try_pg(|| {
        let rd = reader.as_ref().expect("created reader");
        rd.init();
        sink.init();
        let desc = sink.tuple_desc();
        rd.checker_init_for_desc(desc);
        rd.parser_init(&rd.infile().expect("checked INPUT"), desc, call.collation());
    });
    if let Err(caught) = initialized {
        reader.take().expect("created reader").close(true);
        sink.close(true);
        caught.rethrow();
    }
    let started =
        try_pg(|| begin_file_log(reader.as_ref().expect("initialized reader"), verbose, &ru0));
    let start = match started {
        Ok(start) => start,
        Err(caught) => {
            sink.close(true);
            reader.take().expect("initialized reader").close(true);
            super::logger::close();
            caught.rethrow();
        }
    };
    let result = try_pg(|| {
        dump_binary_writer(&sink, false, verbose);
        super::logger::log(pg_sys::INFO as i32, "\n");
        let rd = reader.as_mut().expect("initialized reader");
        let count = load_rows(
            rd.limit(),
            sink.context(),
            || rd.next(),
            |tuple| sink.insert(tuple),
        );
        let parse_errors = rd.parse_errors();
        sink.set_count(count);
        let writer_result = sink.close(false);
        let skipped = reader.take().expect("initialized reader").close(false);
        (count, parse_errors, writer_result, skipped)
    });
    let (count, parse_errors, writer_result, skipped) = match result {
        Ok(result) => result,
        Err(caught) => {
            let mut line = caught.message().unwrap_or(b"(null)").to_vec();
            line.push(b'\n');
            super::logger::log_bytes(pg_sys::INFO as i32, &line);
            let cleaned = try_pg(|| {
                sink.close(true);
                if let Some(rd) = reader.take() {
                    rd.close(true);
                }
            });
            super::logger::close();
            match cleaned {
                Ok(()) => caught.rethrow(),
                Err(cleanup_error) => cleanup_error.rethrow(),
            }
        }
    };
    crate::options::finish_report(
        result_desc,
        crate::options::ReportStart(ru0, &start),
        skipped,
        count - writer_result.num_dup_new,
        parse_errors,
        writer_result.num_dup_new,
        writer_result.num_dup_old,
    )
}

fn run_tuple_table(
    defs: &[(String, String)],
    selection: &Selection<'_>,
    result_desc: TupDesc,
    ru0: RUsage,
) -> Datum {
    // Joining the parent's lock group must precede OUTPUT's relation lookup.
    let input = selection.input.unwrap_or_else(|| {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "INPUT option required",
        )
    });
    let mut queue = QueueReader::open_child(input);
    let (mut settings, writer) = configure_table(defs, selection, ru0.wall().0);
    let initialized = try_pg(|| {
        settings.init();
        if writer.truncate() {
            super::truncate_table(writer.relid());
        }
        writer.init();
        let (encoding, constraints) = settings.checker_settings();
        if constraints {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"CHECK_CONSTRAINTS\" in \"TYPE = TUPLE\"",
            );
        }
        if encoding != -1 {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"ENCODING\" in \"TYPE = TUPLE\"",
            );
        }
    });
    if let Err(caught) = initialized {
        queue.close();
        writer.abort();
        caught.rethrow();
    }
    let started = try_pg(|| begin_log(&settings, writer.verbose(), &ru0));
    let start = match started {
        Ok(start) => start,
        Err(caught) => {
            writer.abort();
            queue.close();
            super::logger::close();
            caught.rethrow();
        }
    };
    let result = try_pg(|| {
        writer.dump_params();
        super::logger::log(pg_sys::INFO as i32, "\n");
        let count = load_queue_rows(settings.limit(), writer.context(), &mut queue, |tuple| {
            writer.insert(tuple)
        });
        let writer_result = writer.close(false);
        queue.close();
        (count, writer_result)
    });
    let (count, writer_result) = match result {
        Ok(result) => result,
        Err(caught) => {
            let mut line = caught.message().unwrap_or(b"(null)").to_vec();
            line.push(b'\n');
            super::logger::log_bytes(pg_sys::INFO as i32, &line);
            let cleaned = try_pg(|| {
                writer.abort();
                queue.close();
            });
            super::logger::close();
            match cleaned {
                Ok(()) => caught.rethrow(),
                Err(cleanup_error) => cleanup_error.rethrow(),
            }
        }
    };
    crate::options::finish_report(
        result_desc,
        crate::options::ReportStart(ru0, &start),
        0,
        count - writer_result.num_dup_new,
        0,
        writer_result.num_dup_new,
        writer_result.num_dup_old,
    )
}

fn run_tuple_binary(
    defs: &[(String, String)],
    selection: &Selection<'_>,
    result_desc: TupDesc,
    ru0: RUsage,
) -> Datum {
    let input = selection.input.unwrap_or_else(|| {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "INPUT option required",
        )
    });
    let mut queue = QueueReader::open_child(input);
    let (mut settings, mut sink, verbose) = configure_binary(defs, selection, ru0.wall().0);
    let initialized = try_pg(|| {
        settings.init();
        sink.init();
        let (encoding, constraints) = settings.checker_settings();
        if constraints {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"CHECK_CONSTRAINTS\" in \"TYPE = TUPLE\"",
            );
        }
        if encoding != -1 {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"ENCODING\" in \"TYPE = TUPLE\"",
            );
        }
    });
    if let Err(caught) = initialized {
        queue.close();
        sink.close(true);
        caught.rethrow();
    }
    let started = try_pg(|| begin_log(&settings, verbose, &ru0));
    let start = match started {
        Ok(start) => start,
        Err(caught) => {
            sink.close(true);
            queue.close();
            super::logger::close();
            caught.rethrow();
        }
    };
    let result = try_pg(|| {
        dump_binary_writer(&sink, false, verbose);
        super::logger::log(pg_sys::INFO as i32, "\n");
        let count = load_queue_rows(settings.limit(), sink.context(), &mut queue, |tuple| {
            sink.insert(tuple)
        });
        sink.set_count(count);
        let writer_result = sink.close(false);
        queue.close();
        (count, writer_result)
    });
    let (count, writer_result) = match result {
        Ok(result) => result,
        Err(caught) => {
            let mut line = caught.message().unwrap_or(b"(null)").to_vec();
            line.push(b'\n');
            super::logger::log_bytes(pg_sys::INFO as i32, &line);
            let cleaned = try_pg(|| {
                sink.close(true);
                queue.close();
            });
            super::logger::close();
            match cleaned {
                Ok(()) => caught.rethrow(),
                Err(cleanup_error) => cleanup_error.rethrow(),
            }
        }
    };
    crate::options::finish_report(
        result_desc,
        crate::options::ReportStart(ru0, &start),
        0,
        count - writer_result.num_dup_new,
        0,
        writer_result.num_dup_new,
        writer_result.num_dup_old,
    )
}

fn run_function_parallel_binary(
    call: Call,
    defs: &[(String, String)],
    selection: &Selection<'_>,
    result_desc: TupDesc,
    ru0: RUsage,
) -> Datum {
    let (mut settings, sink, verbose) = configure_binary(defs, selection, ru0.wall().0);
    let mut reader = None;
    let mut parallel = None;
    let initialized = try_pg(|| {
        settings.init();
        parallel = Some(ParallelWriter::init_binary(
            sink,
            settings.logfile().expect("defaulted LOGFILE"),
            verbose,
        ));
        let p = parallel.as_ref().expect("initialized parallel writer");
        let (encoding, constraints) = settings.checker_settings();
        let checker = Checker::for_desc_with_settings(p.tupdesc(), encoding, constraints);
        if encoding != -1 {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"ENCODING\" in \"TYPE = FUNCTION\"",
            );
        }
        let desc = p.tupdesc();
        let source = FunctionSource::open(
            settings.infile().expect("checked INPUT"),
            desc,
            call.collation(),
        );
        if source.no_coercion() {
            checker.set_tuple_status(TupleCheckStatus::NoCoercion);
        }
        reader = Some(FunctionReader::new(settings, source, checker, desc));
    });
    if let Err(caught) = initialized {
        if let Some(p) = parallel.as_mut() {
            p.abort();
        }
        caught.rethrow();
    }
    let started = try_pg(|| {
        begin_log(
            &reader.as_ref().expect("initialized reader").settings,
            verbose,
            &ru0,
        )
    });
    let start = match started {
        Ok(start) => start,
        Err(caught) => {
            if let Some(p) = parallel.as_mut() {
                p.abort();
            }
            reader.take().expect("initialized reader").close(true);
            super::logger::close();
            caught.rethrow();
        }
    };
    let result = try_pg(|| {
        let p = parallel.as_ref().expect("initialized parallel writer");
        dump_binary_writer(
            p.binary_sink().expect("binary parallel writer"),
            true,
            verbose,
        );
        super::logger::log(pg_sys::INFO as i32, "\n");
        let rd = reader.as_mut().expect("initialized reader");
        let p = parallel.as_mut().expect("initialized parallel writer");
        let count = load_rows(
            rd.limit(),
            p.context(),
            || rd.next(),
            |tuple| p.insert(tuple),
        );
        let parse_errors = rd.parse_errors();
        let (_, writer_result) = p.close();
        drop(parallel.take());
        let skipped = reader.take().expect("initialized reader").close(false);
        (count, parse_errors, writer_result, skipped)
    });
    let (count, parse_errors, writer_result, skipped) = match result {
        Ok(result) => result,
        Err(caught) => {
            let mut line = caught.message().unwrap_or(b"(null)").to_vec();
            line.push(b'\n');
            super::logger::log_bytes(pg_sys::INFO as i32, &line);
            let cleaned = try_pg(|| {
                if let Some(p) = parallel.as_mut() {
                    p.abort();
                }
                drop(parallel.take());
                if let Some(rd) = reader.take() {
                    rd.close(true);
                }
            });
            super::logger::close();
            match cleaned {
                Ok(()) => caught.rethrow(),
                Err(cleanup_error) => cleanup_error.rethrow(),
            }
        }
    };
    crate::options::finish_report(
        result_desc,
        crate::options::ReportStart(ru0, &start),
        skipped,
        count - writer_result.num_dup_new,
        parse_errors,
        writer_result.num_dup_new,
        writer_result.num_dup_old,
    )
}

fn run_file_parallel_binary(
    call: Call,
    defs: &[(String, String)],
    selection: &Selection<'_>,
    result_desc: TupDesc,
    ru0: RUsage,
) -> Datum {
    let (rd, sink, verbose) = configure_binary_file(defs, selection, ru0.wall().0);
    let mut reader = Some(rd);
    let mut parallel = None;
    let initialized = try_pg(|| {
        let rd = reader.as_ref().expect("created reader");
        rd.init();
        parallel = Some(ParallelWriter::init_binary(
            sink,
            &rd.logfile().expect("defaulted LOGFILE"),
            verbose,
        ));
        let desc = parallel
            .as_ref()
            .expect("initialized parallel writer")
            .tupdesc();
        rd.checker_init_for_desc(desc);
        rd.parser_init(&rd.infile().expect("checked INPUT"), desc, call.collation());
    });
    if let Err(caught) = initialized {
        reader.take().expect("created reader").close(true);
        if let Some(p) = parallel.as_mut() {
            p.abort();
        }
        caught.rethrow();
    }
    let started =
        try_pg(|| begin_file_log(reader.as_ref().expect("initialized reader"), verbose, &ru0));
    let start = match started {
        Ok(start) => start,
        Err(caught) => {
            if let Some(p) = parallel.as_mut() {
                p.abort();
            }
            reader.take().expect("initialized reader").close(true);
            super::logger::close();
            caught.rethrow();
        }
    };
    let result = try_pg(|| {
        let p = parallel.as_ref().expect("initialized parallel writer");
        dump_binary_writer(
            p.binary_sink().expect("binary parallel writer"),
            true,
            verbose,
        );
        super::logger::log(pg_sys::INFO as i32, "\n");
        let rd = reader.as_mut().expect("initialized reader");
        let p = parallel.as_mut().expect("initialized parallel writer");
        let count = load_rows(
            rd.limit(),
            p.context(),
            || rd.next(),
            |tuple| p.insert(tuple),
        );
        let parse_errors = rd.parse_errors();
        let (_, writer_result) = p.close();
        drop(parallel.take());
        let skipped = reader.take().expect("initialized reader").close(false);
        (count, parse_errors, writer_result, skipped)
    });
    let (count, parse_errors, writer_result, skipped) = match result {
        Ok(result) => result,
        Err(caught) => {
            let mut line = caught.message().unwrap_or(b"(null)").to_vec();
            line.push(b'\n');
            super::logger::log_bytes(pg_sys::INFO as i32, &line);
            let cleaned = try_pg(|| {
                if let Some(p) = parallel.as_mut() {
                    p.abort();
                }
                drop(parallel.take());
                if let Some(rd) = reader.take() {
                    rd.close(true);
                }
            });
            super::logger::close();
            match cleaned {
                Ok(()) => caught.rethrow(),
                Err(cleanup_error) => cleanup_error.rethrow(),
            }
        }
    };
    crate::options::finish_report(
        result_desc,
        crate::options::ReportStart(ru0, &start),
        skipped,
        count - writer_result.num_dup_new,
        parse_errors,
        writer_result.num_dup_new,
        writer_result.num_dup_old,
    )
}

fn run_tuple_parallel_table(
    defs: &[(String, String)],
    selection: &Selection<'_>,
    result_desc: TupDesc,
    ru0: RUsage,
) -> Datum {
    let input = selection.input.unwrap_or_else(|| {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "INPUT option required",
        )
    });
    let mut queue = QueueReader::open_child(input);
    let (mut settings, writer) = configure_table(defs, selection, ru0.wall().0);
    let mut parallel = None;
    let initialized = try_pg(|| {
        settings.init();
        if writer.truncate() {
            super::truncate_table(writer.relid());
        }
        parallel = Some(ParallelWriter::init(
            &writer.settings(),
            settings.logfile().expect("defaulted LOGFILE"),
        ));
        let (encoding, constraints) = settings.checker_settings();
        if constraints {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"CHECK_CONSTRAINTS\" in \"TYPE = TUPLE\"",
            );
        }
        if encoding != -1 {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"ENCODING\" in \"TYPE = TUPLE\"",
            );
        }
    });
    if let Err(caught) = initialized {
        queue.close();
        if let Some(p) = parallel.as_mut() {
            p.abort();
        }
        caught.rethrow();
    }
    let started = try_pg(|| begin_log(&settings, writer.verbose(), &ru0));
    let start = match started {
        Ok(start) => start,
        Err(caught) => {
            if let Some(p) = parallel.as_mut() {
                p.abort();
            }
            queue.close();
            super::logger::close();
            caught.rethrow();
        }
    };
    let result = try_pg(|| {
        writer.dump_params();
        super::logger::log(pg_sys::INFO as i32, "\n");
        let p = parallel.as_mut().expect("initialized parallel writer");
        let count = load_queue_rows(settings.limit(), p.context(), &mut queue, |tuple| {
            p.insert(tuple)
        });
        let (_, writer_result) = p.close();
        drop(parallel.take());
        queue.close();
        (count, writer_result)
    });
    let (count, writer_result) = match result {
        Ok(result) => result,
        Err(caught) => {
            let mut line = caught.message().unwrap_or(b"(null)").to_vec();
            line.push(b'\n');
            super::logger::log_bytes(pg_sys::INFO as i32, &line);
            let cleaned = try_pg(|| {
                if let Some(p) = parallel.as_mut() {
                    p.abort();
                }
                drop(parallel.take());
                queue.close();
            });
            super::logger::close();
            match cleaned {
                Ok(()) => caught.rethrow(),
                Err(cleanup_error) => cleanup_error.rethrow(),
            }
        }
    };
    crate::options::finish_report(
        result_desc,
        crate::options::ReportStart(ru0, &start),
        0,
        count - writer_result.num_dup_new,
        0,
        writer_result.num_dup_new,
        writer_result.num_dup_old,
    )
}

fn run_tuple_parallel_binary(
    defs: &[(String, String)],
    selection: &Selection<'_>,
    result_desc: TupDesc,
    ru0: RUsage,
) -> Datum {
    let input = selection.input.unwrap_or_else(|| {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "INPUT option required",
        )
    });
    let mut queue = QueueReader::open_child(input);
    let (mut settings, sink, verbose) = configure_binary(defs, selection, ru0.wall().0);
    let mut parallel = None;
    let initialized = try_pg(|| {
        settings.init();
        parallel = Some(ParallelWriter::init_binary(
            sink,
            settings.logfile().expect("defaulted LOGFILE"),
            verbose,
        ));
        let (encoding, constraints) = settings.checker_settings();
        if constraints {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"CHECK_CONSTRAINTS\" in \"TYPE = TUPLE\"",
            );
        }
        if encoding != -1 {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "does not support parameter \"ENCODING\" in \"TYPE = TUPLE\"",
            );
        }
    });
    if let Err(caught) = initialized {
        queue.close();
        if let Some(p) = parallel.as_mut() {
            p.abort();
        }
        caught.rethrow();
    }
    let started = try_pg(|| begin_log(&settings, verbose, &ru0));
    let start = match started {
        Ok(start) => start,
        Err(caught) => {
            if let Some(p) = parallel.as_mut() {
                p.abort();
            }
            queue.close();
            super::logger::close();
            caught.rethrow();
        }
    };
    let result = try_pg(|| {
        let p = parallel.as_ref().expect("initialized parallel writer");
        dump_binary_writer(
            p.binary_sink().expect("binary parallel writer"),
            true,
            verbose,
        );
        super::logger::log(pg_sys::INFO as i32, "\n");
        let p = parallel.as_mut().expect("initialized parallel writer");
        let count = load_queue_rows(settings.limit(), p.context(), &mut queue, |tuple| {
            p.insert(tuple)
        });
        let (_, writer_result) = p.close();
        drop(parallel.take());
        queue.close();
        (count, writer_result)
    });
    let (count, writer_result) = match result {
        Ok(result) => result,
        Err(caught) => {
            let mut line = caught.message().unwrap_or(b"(null)").to_vec();
            line.push(b'\n');
            super::logger::log_bytes(pg_sys::INFO as i32, &line);
            let cleaned = try_pg(|| {
                if let Some(p) = parallel.as_mut() {
                    p.abort();
                }
                drop(parallel.take());
                queue.close();
            });
            super::logger::close();
            match cleaned {
                Ok(()) => caught.rethrow(),
                Err(cleanup_error) => cleanup_error.rethrow(),
            }
        }
    };
    crate::options::finish_report(
        result_desc,
        crate::options::ReportStart(ru0, &start),
        0,
        count - writer_result.num_dup_new,
        0,
        writer_result.num_dup_new,
        writer_result.num_dup_old,
    )
}

pub(crate) fn run(
    call: Call,
    defs: &[(String, String)],
    result_desc: TupDesc,
    ru0: RUsage,
) -> Datum {
    let selection = select_options(defs);
    let binary = selection
        .writer_type
        .is_some_and(|writer| writer.eq_ignore_ascii_case("BINARY"));
    let function = selection
        .input_type
        .is_some_and(|input| input.eq_ignore_ascii_case("FUNCTION"));
    let tuple = selection
        .input_type
        .is_some_and(|input| input.eq_ignore_ascii_case("TUPLE"));
    match (tuple, function, binary, selection.multi_process) {
        (true, _, true, true) => run_tuple_parallel_binary(defs, &selection, result_desc, ru0),
        (true, _, true, false) => run_tuple_binary(defs, &selection, result_desc, ru0),
        (true, _, false, true) => run_tuple_parallel_table(defs, &selection, result_desc, ru0),
        (true, _, false, false) => run_tuple_table(defs, &selection, result_desc, ru0),
        (false, true, true, true) => {
            run_function_parallel_binary(call, defs, &selection, result_desc, ru0)
        }
        (false, true, true, false) => run_function_binary(call, defs, &selection, result_desc, ru0),
        (false, true, false, true) => {
            run_function_parallel(call, defs, &selection, result_desc, ru0)
        }
        (false, true, false, false) => run_function_table(call, defs, &selection, result_desc, ru0),
        (false, false, true, true) => {
            run_file_parallel_binary(call, defs, &selection, result_desc, ru0)
        }
        (false, false, true, false) => run_file_binary(call, defs, &selection, result_desc, ru0),
        _ => error::internal("special loader called for an ordinary load"),
    }
}
