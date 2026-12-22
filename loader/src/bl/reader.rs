//! Input reader settings and fixed-width field descriptions.

use std::cell::{OnceCell, RefCell, RefMut};
use std::ffi::{c_char, CStr, CString};

use pgrx::{pg_sys, PgSqlErrorCode};

use crate::options::{keyword_is, parse_int64};
use crate::pg::tuple::{Datum, TupDesc, Tuple};
use crate::pg::{error, fmgr, pgtry};

use super::convert::{BinaryNumericKind, Checker, Filter, Former};
use super::source::{CsvParser, Source};

/// Shared ReaderNext rejection accounting for file and function inputs.
pub(crate) struct ReaderErrorState {
    parse_errors: i64,
    max_parse_errors: i64,
    parse_badfile: Option<String>,
}

impl ReaderErrorState {
    pub(crate) fn new(settings: &ReaderSettings) -> Self {
        Self {
            parse_errors: 0,
            max_parse_errors: settings.max_parse_errors(),
            parse_badfile: settings.parse_badfile().map(str::to_owned),
        }
    }

    pub(crate) fn parse_errors(&self) -> i64 {
        self.parse_errors
    }

    /// Return true when PARSE_ERRORS has been exceeded and the reader must stop.
    pub(crate) fn reject(
        &mut self,
        caught: pgtry::Caught,
        parsing_field: i32,
        input_record: i64,
        dump_record: impl FnOnce(&str),
    ) -> bool {
        if parsing_field < 0
            || caught.is_rust_panic()
            || matches!(
                caught.sqlerrcode(),
                PgSqlErrorCode::ERRCODE_ADMIN_SHUTDOWN | PgSqlErrorCode::ERRCODE_QUERY_CANCELED
            )
        {
            caught.rethrow();
        }
        let message = caught.message().unwrap_or(b"<no error message>").to_vec();
        caught.flush();
        self.parse_errors += 1;
        let mut line = format!(
            "Parse error Record {}: Input Record {input_record}: Rejected",
            self.parse_errors
        )
        .into_bytes();
        if parsing_field > 0 {
            line.extend_from_slice(format!(" - column {parsing_field}").as_bytes());
        }
        line.extend_from_slice(b". ");
        line.extend_from_slice(&message);
        line.push(b'\n');
        super::logger::log_bytes(pg_sys::WARNING as i32, &line);
        let stop = self.parse_errors > self.max_parse_errors;
        if stop {
            super::logger::log(
                pg_sys::WARNING as i32,
                &format!(
                    "Maximum parse error count exceeded - {} error(s) found in input file\n",
                    self.parse_errors
                ),
            );
        }
        if let Some(path) = &self.parse_badfile {
            dump_record(path);
        }
        // ReaderNext is called in the writer's per-row memory context.
        // SAFETY: parser and checker were initialized in its parent context.
        unsafe { pg_sys::MemoryContextReset(pg_sys::CurrentMemoryContext) };
        stop
    }
}

fn duplicate(keyword: &str) -> ! {
    error::raise(
        PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
        format!("duplicate {keyword} specified"),
    )
}

#[derive(Clone, Debug)]
pub(crate) struct ReaderSettings {
    infile: Option<String>,
    logfile: Option<String>,
    parse_badfile: Option<String>,
    limit: i64,
    max_parse_errors: i64,
    encoding: i32,
    check_constraints: bool,
}

impl Default for ReaderSettings {
    fn default() -> Self {
        Self {
            infile: None,
            logfile: None,
            parse_badfile: None,
            limit: i64::MAX,
            max_parse_errors: -2,
            encoding: -1,
            check_constraints: false,
        }
    }
}

impl ReaderSettings {
    pub(crate) fn quote_string(value: &str) -> String {
        let needs_quotes = value
            .bytes()
            .any(|byte| matches!(byte, b'"' | b'#' | b' ' | b'\t'));
        if !needs_quotes {
            return value.to_owned();
        }
        let mut out = String::with_capacity(value.len() * 2 + 2);
        out.push('"');
        for ch in value.chars() {
            if ch == '"' || ch == '\\' {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('"');
        out
    }

    pub(crate) fn dump_common_params(&self) -> String {
        let input = Self::quote_string(self.infile.as_deref().unwrap_or(""));
        let badfile = Self::quote_string(self.parse_badfile.as_deref().unwrap_or(""));
        let logfile = Self::quote_string(self.logfile.as_deref().unwrap_or(""));
        let limit = if self.limit == i64::MAX {
            "INFINITE".to_owned()
        } else {
            self.limit.to_string()
        };
        let errors = if self.max_parse_errors == i64::MAX {
            "INFINITE".to_owned()
        } else {
            self.max_parse_errors.to_string()
        };
        let mut out = format!(
            "INPUT = {input}\nPARSE_BADFILE = {badfile}\nLOGFILE = {logfile}\nLIMIT = {limit}\nPARSE_ERRORS = {errors}\n"
        );
        if self.encoding >= 0 {
            // SAFETY: a valid PostgreSQL encoding id from pg_valid_client_encoding.
            let name =
                unsafe { CStr::from_ptr(pg_sys::pg_encoding_to_char_private(self.encoding)) };
            out.push_str("ENCODING = ");
            out.push_str(&name.to_string_lossy());
            out.push('\n');
        }
        out.push_str(if self.check_constraints {
            "CHECK_CONSTRAINTS = YES\n"
        } else {
            "CHECK_CONSTRAINTS = NO\n"
        });
        out
    }

    pub(crate) fn infile(&self) -> Option<&str> {
        self.infile.as_deref()
    }

    pub(crate) fn logfile(&self) -> Option<&str> {
        self.logfile.as_deref()
    }

    pub(crate) fn parse_badfile(&self) -> Option<&str> {
        self.parse_badfile.as_deref()
    }

    pub(crate) fn set_logfile(&mut self, path: &str) {
        self.logfile = Some(path.to_owned());
    }

    pub(crate) fn set_parse_badfile(&mut self, path: &str) {
        self.parse_badfile = Some(path.to_owned());
    }

    pub(crate) fn limit(&self) -> i64 {
        self.limit
    }

    pub(crate) fn max_parse_errors(&self) -> i64 {
        self.max_parse_errors
    }

    pub(crate) fn checker_settings(&self) -> (i32, bool) {
        (self.encoding, self.check_constraints)
    }

    /// Returns false only for a parameter owned by the selected parser.
    pub(crate) fn param(&mut self, keyword: &str, value: &str) -> bool {
        if keyword_is(keyword, "INFILE") || keyword_is(keyword, "INPUT") {
            if self.infile.is_some() {
                duplicate(keyword);
            }
            self.infile = Some(value.to_owned());
        } else if keyword_is(keyword, "LOGFILE") {
            if self.logfile.is_some() {
                duplicate(keyword);
            }
            self.logfile = Some(value.to_owned());
        } else if keyword_is(keyword, "PARSE_BADFILE") {
            if self.parse_badfile.is_some() {
                duplicate(keyword);
            }
            self.parse_badfile = Some(value.to_owned());
        } else if keyword_is(keyword, "PARSE_ERRORS") || keyword_is(keyword, "MAX_ERR_CNT") {
            if self.max_parse_errors >= -1 {
                duplicate(keyword);
            }
            let parsed = parse_int64(value, -1);
            self.max_parse_errors = if parsed == -1 { i64::MAX } else { parsed };
        } else if keyword_is(keyword, "LOAD") || keyword_is(keyword, "LIMIT") {
            if self.limit != i64::MAX {
                duplicate(keyword);
            }
            self.limit = parse_int64(value, 0);
        } else if keyword_is(keyword, "CHECK_CONSTRAINTS") {
            self.check_constraints = fmgr::boolin(value);
        } else if keyword_is(keyword, "ENCODING") {
            if self.encoding >= 0 {
                duplicate(keyword);
            }
            let name = std::ffi::CString::new(value).expect("ENCODING has no NUL");
            // SAFETY: pg_valid_client_encoding reads the NUL-terminated name.
            let encoding = unsafe { pg_sys::pg_valid_client_encoding(name.as_ptr()) };
            if encoding < 0 {
                error::raise(
                    PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    format!("invalid encoding for parameter \"ENCODING\": \"{value}\""),
                );
            }
            self.encoding = encoding;
        } else {
            return false;
        }
        true
    }

    pub(crate) fn init(&mut self) {
        if self.max_parse_errors < -1 {
            self.max_parse_errors = 0;
        }
        if self.encoding < 0
            && self
                .infile
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case("stdin"))
        {
            // SAFETY: the backend's client encoding is available during a load.
            self.encoding = unsafe { pg_sys::pg_get_client_encoding() };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FieldKind {
    Char,
    Varchar,
    Int2,
    Int4,
    Int8,
    Uint2,
    Uint4,
    Float4,
    Float8,
}

impl FieldKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Char => "CHAR",
            Self::Varchar => "VARCHAR",
            Self::Int2 => "SMALLINT",
            Self::Int4 => "INTEGER",
            Self::Int8 => "BIGINT",
            Self::Uint2 => "UNSIGNED SMALLINT",
            Self::Uint4 => "UNSIGNED INTEGER",
            Self::Float4 => "FLOAT",
            Self::Float8 => "DOUBLE",
        }
    }

    pub(crate) fn size(self) -> Option<usize> {
        match self {
            Self::Char | Self::Varchar => None,
            Self::Int2 | Self::Uint2 => Some(2),
            Self::Int4 | Self::Uint4 | Self::Float4 => Some(4),
            Self::Int8 | Self::Float8 => Some(8),
        }
    }

    pub(crate) fn type_oid(self) -> pg_sys::Oid {
        match self {
            Self::Char | Self::Varchar => pg_sys::CSTRINGOID,
            Self::Int2 => pg_sys::INT2OID,
            Self::Int4 | Self::Uint2 => pg_sys::INT4OID,
            Self::Int8 | Self::Uint4 => pg_sys::INT8OID,
            Self::Float4 => pg_sys::FLOAT4OID,
            Self::Float8 => pg_sys::FLOAT8OID,
        }
    }

    pub(crate) fn character(self) -> bool {
        matches!(self, Self::Char | Self::Varchar)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinaryField {
    pub offset: usize,
    pub len: usize,
    pub(crate) nullif: Vec<u8>,
    pub(crate) kind: FieldKind,
}

impl BinaryField {
    pub(crate) fn extent(&self) -> usize {
        self.offset + self.len
    }

    /// The representation BinaryDumpParam writes into a .ctl file.
    pub(crate) fn dump_param(&self, preceding_extent: usize) -> String {
        let location = if self.offset == preceding_extent {
            self.len.to_string()
        } else {
            format!("{} + {}", self.offset + 1, self.len)
        };
        let mut text = format!("{} ({location})", self.kind.name());
        if !self.nullif.is_empty() {
            text.push_str(" NULLIF ");
            if self
                .nullif
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b.is_ascii_whitespace())
            {
                text.push('\'');
                text.push_str(&String::from_utf8_lossy(&self.nullif));
                text.push('\'');
            } else {
                for byte in &self.nullif {
                    use std::fmt::Write;
                    write!(text, "{byte:02X}").unwrap();
                }
            }
        }
        text
    }
}

#[derive(Debug)]
pub(crate) struct FieldError {
    pub(crate) message: String,
    pub(crate) code: PgSqlErrorCode,
}

impl FieldError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
        }
    }

    fn syntax(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: PgSqlErrorCode::ERRCODE_SYNTAX_ERROR,
        }
    }

    fn invalid_text(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: PgSqlErrorCode::ERRCODE_INVALID_TEXT_REPRESENTATION,
        }
    }
}

fn kind_of(name: &str) -> Option<FieldKind> {
    let kind = match name {
        "CHAR" | "CHARACTER" => FieldKind::Char,
        "VARCHAR" | "CHARACTER VARYING" => FieldKind::Varchar,
        "SMALLINT" | "SHORT" => FieldKind::Int2,
        "INTEGER" | "INT" => FieldKind::Int4,
        "BIGINT" | "LONG" => FieldKind::Int8,
        "UNSIGNED SMALLINT" | "UNSIGNED SHORT" => FieldKind::Uint2,
        "UNSIGNED INTEGER" | "UNSIGNED INT" => FieldKind::Uint4,
        "FLOAT" | "REAL" => FieldKind::Float4,
        "DOUBLE" => FieldKind::Float8,
        _ => return None,
    };
    Some(kind)
}

fn number(value: &str) -> Result<usize, FieldError> {
    let value = value.trim();
    let (base, digits) = if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        (16, hex)
    } else if value.starts_with('0') && value.len() > 1 {
        (8, value)
    } else {
        (10, value)
    };
    usize::from_str_radix(digits, base)
        .map_err(|_| FieldError::new(format!("invalid field length or offset: {value}")))
}

fn location(
    spec: &str,
    previous_extent: usize,
    length_only: bool,
) -> Result<(usize, usize), FieldError> {
    let spec = spec.trim();
    let syntax = || {
        if length_only {
            FieldError::syntax("TYPE argument must be ( L )")
        } else {
            FieldError::syntax("TYPE argument must be ( { L | B+L | B:E } )")
        }
    };
    if let Some((begin, len)) = spec.split_once('+') {
        if length_only {
            return Err(FieldError::syntax("TYPE argument must be ( L )"));
        }
        let begin = number(begin).map_err(|_| syntax())?;
        let offset = begin
            .checked_sub(1)
            .ok_or_else(|| FieldError::new("TYPE offset must be positive"))?;
        return Ok((offset, number(len).map_err(|_| syntax())?));
    }
    if let Some((begin, end)) = spec.split_once(':') {
        if length_only {
            return Err(FieldError::syntax("TYPE argument must be ( L )"));
        }
        let begin = number(begin).map_err(|_| syntax())?;
        let end = number(end).map_err(|_| syntax())?;
        let offset = begin
            .checked_sub(1)
            .ok_or_else(|| FieldError::new("TYPE offset must be positive"))?;
        let len = end
            .checked_sub(begin)
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| FieldError::new("TYPE length must be positive"))?;
        return Ok((offset, len));
    }
    Ok((previous_extent, number(spec).map_err(|_| syntax())?))
}

fn nullif(value: &str, full: &str) -> Result<Vec<u8>, FieldError> {
    let value = value.trim();
    if let Some(quote) = value
        .as_bytes()
        .first()
        .copied()
        .filter(|b| *b == b'\'' || *b == b'"')
    {
        let rest = &value[1..];
        let end = rest.find(char::from(quote)).ok_or_else(|| {
            FieldError::syntax(format!("NULLIF argument is not terminated : {full}"))
        })?;
        if !rest[end + 1..].trim().is_empty() {
            return Err(FieldError::syntax(format!(
                "syntax error at or near \"{}\" : {full}",
                &rest[end + 1..]
            )));
        }
        return Ok(rest.as_bytes()[..end].to_vec());
    }
    let digits = value.trim_end();
    if !digits.len().is_multiple_of(2) {
        return Err(FieldError::syntax(
            "NULLIF argument must be '...' or hex digits",
        ));
    }
    digits
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let text = std::str::from_utf8(pair).unwrap();
            u8::from_str_radix(text, 16)
                .map_err(|_| FieldError::syntax("NULLIF argument must be '...' or hex digits"))
        })
        .collect()
}

/// Parse one COL parameter with BinaryParam's defaults and byte positions.
pub(crate) fn parse_binary_col(
    value: &str,
    previous_extent: usize,
    preserve_blanks: bool,
    length_only: bool,
) -> Result<BinaryField, FieldError> {
    let value = value.trim();
    if value.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        if length_only {
            return Err(FieldError::syntax(format!("invalid typename : {value}")));
        }
        let len = value.parse::<i32>().map_err(|_| {
            FieldError::invalid_text(format!(
                "invalid input syntax for type integer: \"{value}\""
            ))
        })?;
        if len < 1 {
            return Err(FieldError::new(format!(
                "value \"{value}\" is out of range"
            )));
        }
        return Ok(BinaryField {
            offset: previous_extent,
            len: len as usize,
            nullif: Vec::new(),
            kind: if preserve_blanks {
                FieldKind::Varchar
            } else {
                FieldKind::Char
            },
        });
    }
    let upper = value.to_ascii_uppercase();
    let type_end = upper
        .find(|ch: char| ch == '(' || ch.is_ascii_whitespace())
        .unwrap_or(upper.len());
    let mut type_name = upper[..type_end].to_string();
    let mut tail = &value[type_end..];
    while !tail.trim_start().starts_with('(')
        && !tail.trim_start().to_ascii_uppercase().starts_with("NULLIF")
        && !tail.trim().is_empty()
    {
        tail = tail.trim_start();
        let next = tail
            .find(|ch: char| ch == '(' || ch.is_ascii_whitespace())
            .unwrap_or(tail.len());
        type_name.push(' ');
        type_name.push_str(&tail[..next].to_ascii_uppercase());
        tail = &tail[next..];
    }
    let mut kind = kind_of(&type_name)
        .ok_or_else(|| FieldError::syntax(format!("invalid typename : {type_name}")))?;
    tail = tail.trim_start();
    let (offset, len) = if let Some(rest) = tail.strip_prefix('(') {
        let close = rest
            .find(')')
            .ok_or_else(|| FieldError::syntax("TYPE argument must be ( { L | B+L | B:E } )"))?;
        let result = location(&rest[..close], previous_extent, length_only)?;
        tail = &rest[close + 1..];
        result
    } else {
        (
            previous_extent,
            kind.size().ok_or_else(|| {
                FieldError::new(format!("length of {} should be specified", kind.name()))
            })?,
        )
    };
    if len == 0 {
        return Err(FieldError::new("TYPE length must be positive"));
    }
    kind = match (kind, len) {
        (FieldKind::Int4, 2) => FieldKind::Int2,
        (FieldKind::Int4, 8) => FieldKind::Int8,
        (FieldKind::Uint4, 2) => FieldKind::Uint2,
        (FieldKind::Float4, 8) => FieldKind::Float8,
        (kind, len) if kind.size().is_none_or(|size| size == len) => kind,
        (FieldKind::Int4, _) => {
            return Err(FieldError::new("length of INTEGER should be 2, 4 or 8"))
        }
        (FieldKind::Uint4, _) => {
            return Err(FieldError::new(
                "length of UNSIGNED INTEGER should be 2 or 4",
            ))
        }
        (FieldKind::Float4, _) => return Err(FieldError::new("length of FLOAT should be 4 or 8")),
        (kind, _) => {
            return Err(FieldError::new(format!(
                "length of {} should be {} or default",
                kind.name(),
                kind.size().expect("fixed-size field")
            )))
        }
    };
    let tail = tail.trim();
    let nullif = if tail.is_empty() {
        Vec::new()
    } else if tail.len() >= 7
        && tail[..6].eq_ignore_ascii_case("NULLIF")
        && tail.as_bytes()[6].is_ascii_whitespace()
    {
        nullif(&tail[7..], value)?
    } else {
        return Err(FieldError::syntax(format!(
            "syntax error at or near \"{tail}\" : {value}"
        )));
    };
    if !nullif.is_empty() && (nullif.len() > len || (kind.size().is_some() && nullif.len() != len))
    {
        let or_less = if kind.character() { "or less " } else { "" };
        return Err(FieldError::new(format!(
            "length of NULLIF argument should be {len} bytes {or_less}({} bytes given) : {value}",
            nullif.len()
        )));
    }
    Ok(BinaryField {
        offset,
        len,
        nullif,
        kind,
    })
}

#[derive(Default)]
pub(crate) struct BinaryConfig {
    fields: Vec<BinaryField>,
    preserve_blanks: bool,
    stride: Option<usize>,
    offset: Option<i64>,
    filter_name: Option<String>,
}

impl BinaryConfig {
    pub(crate) fn param(&mut self, keyword: &str, value: &str) -> bool {
        if keyword_is(keyword, "COL") {
            let extent = self
                .fields
                .last()
                .map_or(0, |field| field.offset + field.len);
            let field = parse_binary_col(value, extent, self.preserve_blanks, false)
                .unwrap_or_else(|err| error::raise(err.code, err.message));
            self.fields.push(field);
        } else if keyword_is(keyword, "PRESERVE_BLANKS") {
            self.preserve_blanks = fmgr::boolin(value);
        } else if keyword_is(keyword, "STRIDE") {
            if self.stride.is_some() {
                duplicate(keyword);
            }
            let text = std::ffi::CString::new(value).expect("STRIDE has no NUL");
            // SAFETY: PostgreSQL's parser reports the same range and syntax errors as ParseInt32.
            let stride = unsafe { pg_sys::pg_strtoint32(text.as_ptr()) };
            if stride < 1 {
                error::raise(
                    PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    format!("value \"{value}\" is out of range"),
                );
            }
            self.stride = Some(stride as usize);
        } else if keyword_is(keyword, "SKIP") || keyword_is(keyword, "OFFSET") {
            if self.offset.is_some() {
                duplicate(keyword);
            }
            self.offset = Some(parse_int64(value, 0));
        } else if keyword_is(keyword, "FILTER") {
            if self.filter_name.is_some() {
                duplicate(keyword);
            }
            self.filter_name = Some(value.to_owned());
        } else {
            return false;
        }
        true
    }

    fn extent(&self) -> usize {
        self.fields
            .iter()
            .map(|field| field.offset + field.len)
            .max()
            .unwrap_or(0)
    }

    pub(crate) fn record_len(&self) -> usize {
        self.stride.unwrap_or_else(|| self.extent())
    }

    #[cfg(feature = "unit_probe")]
    pub(crate) fn fields(&self) -> &[BinaryField] {
        &self.fields
    }

    fn init(
        self,
        checker: &mut Checker,
        infile: &str,
        desc: TupDesc,
        collation: pg_sys::Oid,
    ) -> BinaryRuntime {
        if self.fields.is_empty() {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "no COL specified",
            );
        }
        let source = Source::create(infile, desc);
        let mut filter = self
            .filter_name
            .as_deref()
            .map_or_else(Filter::none, Filter::named);
        checker.set_tuple_status(filter.init(desc, collation));
        let mut former = Former::init(&mut filter, desc);
        if former.minfields() > self.fields.len() || former.maxfields() < self.fields.len() {
            error::raise(
                PgSqlErrorCode::ERRCODE_DATA_EXCEPTION,
                format!("invalid field count ({})", self.fields.len()),
            );
        }
        former.apply_filter_defaults(&filter, self.fields.len());
        let extent = self.extent();
        let record_len = self.record_len();
        if record_len < extent {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                format!("STRIDE should be {extent} or greater ({record_len} given)"),
            );
        }
        let offset = self.offset.unwrap_or(0).max(0);
        let buffer_len = record_len
            .checked_mul(100)
            .and_then(|bytes| bytes.checked_add(1))
            .expect("record buffer size");
        let scratch = self
            .fields
            .iter()
            .map(|field| {
                if field.kind.character() {
                    Vec::with_capacity(field.len + 1)
                } else {
                    Vec::new()
                }
            })
            .collect();
        let trim_capacity = self
            .fields
            .iter()
            .filter(|field| field.kind.character())
            .map(|field| field.len.saturating_mul(4).saturating_add(1))
            .max()
            .unwrap_or(0);
        let field_count = self.fields.len();
        let mut first_character_field = 0;
        let mut leading_numeric_extent = 0;
        for field in &self.fields {
            if field.kind.character() {
                break;
            }
            first_character_field += 1;
            leading_numeric_extent = leading_numeric_extent.max(field.extent());
        }
        BinaryRuntime {
            source: Some(source),
            filter,
            filter_name: self.filter_name,
            former,
            fields: self.fields,
            first_character_field,
            leading_numeric_extent,
            record_len,
            buffer: vec![0; buffer_len],
            scratch,
            field_inputs: vec![std::ptr::null(); field_count],
            field_lengths: vec![0; field_count],
            trim_buf: Vec::with_capacity(trim_capacity),
            used_records: 0,
            total_records: 0,
            offset,
            need_offset: offset,
            count: 0,
            parsing_field: -1,
            badfile_started: false,
        }
    }
}

struct BinaryRuntime {
    source: Option<Source>,
    filter: Filter,
    filter_name: Option<String>,
    former: Former,
    fields: Vec<BinaryField>,
    first_character_field: usize,
    leading_numeric_extent: usize,
    record_len: usize,
    buffer: Vec<u8>,
    scratch: Vec<Vec<u8>>,
    field_inputs: Vec<*const c_char>,
    field_lengths: Vec<usize>,
    trim_buf: Vec<u8>,
    used_records: usize,
    total_records: usize,
    offset: i64,
    need_offset: i64,
    count: i64,
    parsing_field: i32,
    badfile_started: bool,
}

#[derive(Clone, Copy)]
enum NumericValue {
    Int16(i16),
    Int32(i32),
    Int64(i64),
    UInt16(u16),
    UInt32(u32),
    Float4(f32),
    Float8(f64),
}

impl NumericValue {
    fn read(kind: FieldKind, bytes: &[u8]) -> Self {
        match kind {
            FieldKind::Int2 => Self::Int16(i16::from_ne_bytes(bytes.try_into().unwrap())),
            FieldKind::Int4 => Self::Int32(i32::from_ne_bytes(bytes.try_into().unwrap())),
            FieldKind::Int8 => Self::Int64(i64::from_ne_bytes(bytes.try_into().unwrap())),
            FieldKind::Uint2 => Self::UInt16(u16::from_ne_bytes(bytes.try_into().unwrap())),
            FieldKind::Uint4 => Self::UInt32(u32::from_ne_bytes(bytes.try_into().unwrap())),
            FieldKind::Float4 => Self::Float4(f32::from_ne_bytes(bytes.try_into().unwrap())),
            FieldKind::Float8 => Self::Float8(f64::from_ne_bytes(bytes.try_into().unwrap())),
            FieldKind::Char | FieldKind::Varchar => unreachable!("character field"),
        }
    }

    fn as_i64(self) -> i64 {
        match self {
            Self::Int16(v) => v as i64,
            Self::Int32(v) => v as i64,
            Self::Int64(v) => v,
            Self::UInt16(v) => v as i64,
            Self::UInt32(v) => v as i64,
            Self::Float4(v) => v as i64,
            Self::Float8(v) => v as i64,
        }
    }

    fn as_f64(self) -> f64 {
        match self {
            Self::Int16(v) => v as f64,
            Self::Int32(v) => v as f64,
            Self::Int64(v) => v as f64,
            Self::UInt16(v) => v as f64,
            Self::UInt32(v) => v as f64,
            Self::Float4(v) => v as f64,
            Self::Float8(v) => v,
        }
    }

    fn source_datum(self) -> Datum {
        match self {
            Self::Int16(v) => Datum::from(v as usize),
            Self::Int32(v) => Datum::from(v as usize),
            Self::Int64(v) => Datum::from(v as usize),
            Self::UInt16(v) => Datum::from(v as usize),
            Self::UInt32(v) => Datum::from(v as usize),
            Self::Float4(v) => Datum::from(v.to_bits() as usize),
            Self::Float8(v) => Datum::from(v.to_bits() as usize),
        }
    }

    fn kind(self) -> BinaryNumericKind {
        match self {
            Self::Int16(_) => BinaryNumericKind::Int16,
            Self::Int32(_) => BinaryNumericKind::Int32,
            Self::Int64(_) => BinaryNumericKind::Int64,
            Self::UInt16(_) => BinaryNumericKind::UInt16,
            Self::UInt32(_) => BinaryNumericKind::UInt32,
            Self::Float4(_) => BinaryNumericKind::Float4,
            Self::Float8(_) => BinaryNumericKind::Float8,
        }
    }

    #[inline(always)]
    fn for_target(self, oid: pg_sys::Oid, former: &mut Former, physical_column: usize) -> Datum {
        let number = self;
        match oid {
            pg_sys::INT2OID => Datum::from(number.as_i64() as i16 as usize),
            pg_sys::INT4OID => Datum::from(number.as_i64() as i32 as usize),
            pg_sys::INT8OID => Datum::from(number.as_i64() as usize),
            pg_sys::FLOAT4OID => {
                let value = match number {
                    NumericValue::Float4(value) => value,
                    _ => number.as_f64() as f32,
                };
                Datum::from(value.to_bits() as usize)
            }
            pg_sys::FLOAT8OID => Datum::from(number.as_f64().to_bits() as usize),
            pg_sys::NUMERICOID => Former::numeric_from_binary(number.kind(), number.source_datum()),
            _ => {
                let text = number.input_text();
                former.value_of_converted_cstr(&text, physical_column)
            }
        }
    }

    fn input_text(self) -> CString {
        let text = match self {
            Self::Float4(v) => Self::format_float(v as f64),
            Self::Float8(v) => Self::format_float(v),
            _ => self.as_i64().to_string(),
        };
        CString::new(text).expect("numeric text has no NUL")
    }

    fn format_float(value: f64) -> String {
        let mut buf = [0i8; 32];
        // SAFETY: snprintf receives a writable buffer and C's promoted double.
        unsafe {
            libc::snprintf(buf.as_mut_ptr(), buf.len(), c"%f".as_ptr(), value);
            CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
        }
    }
}

impl BinaryRuntime {
    fn next(&mut self, checker: &mut Checker) -> Option<Tuple> {
        if self.need_offset > 0 {
            let requested = self.need_offset;
            for _ in 0..requested {
                let len = self
                    .source
                    .as_mut()
                    .expect("source open")
                    .read(&mut self.buffer[..self.record_len]);
                if len != self.record_len {
                    error::raise_file(
                        libc::EINVAL,
                        format!(
                            "could not skip {requested} lines ({} bytes) in the input file",
                            self.record_len as i64 * requested
                        ),
                    );
                }
            }
            self.need_offset = 0;
        }

        if self.used_records >= self.total_records {
            let bytes = self
                .source
                .as_mut()
                .expect("source open")
                .read(&mut self.buffer[..self.record_len * 100]);
            let remainder = bytes % self.record_len;
            if remainder != 0 {
                pgrx::warning!("Ignore {} bytes at the end of file", remainder);
            }
            self.total_records = bytes / self.record_len;
            self.used_records = 0;
            if self.total_records == 0 {
                return None;
            }
            self.buffer[bytes] = 0;
        }

        let start = self.record_len * self.used_records;
        self.used_records += 1;
        self.count += 1;
        let record = &mut self.buffer[start..start + self.record_len + 1];
        Some(Self::convert_parts(
            &self.fields,
            self.first_character_field,
            self.leading_numeric_extent,
            &mut self.filter,
            &mut self.former,
            &mut self.scratch,
            &mut self.field_inputs,
            &mut self.field_lengths,
            &mut self.trim_buf,
            &mut self.parsing_field,
            checker,
            record,
            false,
        ))
    }

    fn convert_binary_record(
        &mut self,
        checker: &mut Checker,
        record: &mut [u8],
        filter_in_leader: bool,
    ) -> Tuple {
        Self::convert_parts(
            &self.fields,
            self.first_character_field,
            self.leading_numeric_extent,
            &mut self.filter,
            &mut self.former,
            &mut self.scratch,
            &mut self.field_inputs,
            &mut self.field_lengths,
            &mut self.trim_buf,
            &mut self.parsing_field,
            checker,
            record,
            filter_in_leader,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn convert_parts(
        fields: &[BinaryField],
        first_character_field: usize,
        leading_numeric_extent: usize,
        filter: &mut Filter,
        former: &mut Former,
        scratch: &mut [Vec<u8>],
        field_inputs: &mut [*const c_char],
        field_lengths: &mut [usize],
        trim_buf: &mut Vec<u8>,
        parsing_field: &mut i32,
        checker: &mut Checker,
        record: &mut [u8],
        filter_in_leader: bool,
    ) -> Tuple {
        // Validate the leading numeric fields before any character conversion.
        assert!(
            first_character_field == 0 || leading_numeric_extent < record.len(),
            "record needs a byte after each field"
        );
        // C converts every character field before it begins type input calls.
        for (i, field) in fields.iter().enumerate().skip(first_character_field) {
            let end = field.extent();
            assert!(end < record.len(), "record needs a byte after each field");
            if field.kind.character() {
                let bytes = &record[field.offset..end];
                let first_nul = bytes.iter().position(|&byte| byte == 0);
                let text = if let Some(index) = first_nul {
                    // SAFETY: index names the first NUL within this field.
                    unsafe { CStr::from_bytes_with_nul_unchecked(&bytes[..=index]) }
                } else if record[end] == 0 {
                    // SAFETY: the field has no interior NUL and its next byte terminates it.
                    unsafe { CStr::from_bytes_with_nul_unchecked(&record[field.offset..=end]) }
                } else {
                    let slot = &mut scratch[i];
                    slot.clear();
                    slot.extend_from_slice(bytes);
                    slot.push(0);
                    // SAFETY: this slot is the field bytes followed by one NUL.
                    unsafe { CStr::from_bytes_with_nul_unchecked(slot) }
                };
                *parsing_field = i as i32 + 1;
                let converted = checker.convert_cstr(text);
                let converted_text = converted.as_ref();
                field_inputs[i] = converted_text.as_ptr();
                field_lengths[i] = converted_text.to_bytes().len();
            } else {
                // SAFETY: the field extent was checked against record above.
                field_inputs[i] = unsafe { record.as_ptr().add(field.offset).cast::<c_char>() };
            }
        }

        for (i, field) in fields.iter().enumerate() {
            *parsing_field = i as i32 + 1;
            let physical_column = former.attnum(i);
            match field.kind {
                FieldKind::Uint4 if former.type_oid(physical_column) == pg_sys::INT8OID => {
                    Self::store_integer4(former, physical_column, record, field, |bytes, _| {
                        Datum::from(i64::from(u32::from_ne_bytes(bytes)))
                    });
                    continue;
                }
                FieldKind::Int4 => {
                    Self::store_integer4(
                        former,
                        physical_column,
                        record,
                        field,
                        |bytes, former| {
                            let number = i32::from_ne_bytes(bytes);
                            let oid = former.type_oid(physical_column);
                            if oid == pg_sys::INT4OID {
                                Datum::from(number)
                            } else {
                                NumericValue::Int32(number).for_target(oid, former, physical_column)
                            }
                        },
                    );
                    continue;
                }
                _ => {}
            }
            let (value, isnull) = if field.kind.character() {
                // SAFETY: first pass stored a live pointer and its exact NUL-terminated length.
                let text = unsafe {
                    let bytes = std::slice::from_raw_parts(
                        field_inputs[i].cast::<u8>(),
                        field_lengths[i] + 1,
                    );
                    CStr::from_bytes_with_nul_unchecked(bytes)
                };
                let bytes = text.to_bytes();
                let matches_embedded_nul = || {
                    // The C reader inserts a NUL at the field boundary, then
                    // checks the declared NULLIF length before using strncmp.
                    // Only the borrowed record has readable bytes after its
                    // first NUL. An encoding conversion may allocate less.
                    field.nullif.get(bytes.len()) == Some(&0)
                        && text.as_ptr() == record[field.offset..].as_ptr().cast()
                        && (field.nullif.len() == field.len
                            || record[field.offset + field.nullif.len()] == 0)
                        && bytes == &field.nullif[..bytes.len()]
                };
                if bytes == field.nullif || matches_embedded_nul() {
                    (Datum::from(0usize), true)
                } else if field.kind == FieldKind::Char {
                    let trimmed_len = bytes
                        .iter()
                        .rposition(|&byte| byte != b' ')
                        .map_or(0, |index| index + 1);
                    if trimmed_len == bytes.len() {
                        (former.value_of_converted_cstr(text, physical_column), false)
                    } else {
                        trim_buf.clear();
                        trim_buf.extend_from_slice(&bytes[..trimmed_len]);
                        trim_buf.push(0);
                        // SAFETY: trim_buf ends with one NUL and remains live through type input.
                        let trimmed = unsafe { CStr::from_bytes_with_nul_unchecked(trim_buf) };
                        (
                            former.value_of_converted_cstr(trimmed, physical_column),
                            false,
                        )
                    }
                } else {
                    (former.value_of_converted_cstr(text, physical_column), false)
                }
            } else {
                let bytes = &record[field.offset..field.extent()];
                if bytes == field.nullif {
                    (Datum::from(0usize), true)
                } else {
                    let number = NumericValue::read(field.kind, bytes);
                    let oid = former.type_oid(physical_column);
                    (number.for_target(oid, former, physical_column), false)
                }
            };
            former.set_value(physical_column, value, isnull);
        }
        *parsing_field = -1;
        if filter.is_set() {
            filter.tuple(former, parsing_field)
        } else if filter_in_leader {
            former.tuple()
        } else {
            // SAFETY: this BINARY path is called under Reader::read_next,
            // the binary slot's try_pg, or the probe's outer try_pg. The
            // current frame holds only borrows and Copy numeric values.
            unsafe { former.tuple_in_row_boundary() }
        }
    }

    fn store_integer4(
        former: &mut Former,
        physical_column: usize,
        record: &[u8],
        field: &BinaryField,
        datum: impl FnOnce([u8; 4], &mut Former) -> Datum,
    ) {
        let bytes: [u8; 4] = record[field.offset..field.offset + 4].try_into().unwrap();
        let (value, isnull) = if bytes.as_slice() == field.nullif {
            (Datum::from(0usize), true)
        } else {
            (datum(bytes, former), false)
        };
        former.set_value(physical_column, value, isnull);
    }

    fn term(&mut self) -> i64 {
        if let Some(source) = self.source.take() {
            source.close();
        }
        self.filter.term();
        self.former.term();
        self.offset
    }

    fn dump_params(&self) {
        let mut text = format!(
            "TYPE = BINARY\nSKIP = {}\nSTRIDE = {}\n",
            self.offset, self.record_len
        );
        if let Some(name) = &self.filter_name {
            text.push_str(&format!("FILTER = {name}\n"));
        }
        let mut extent = 0;
        for field in &self.fields {
            text.push_str("COL = ");
            text.push_str(&field.dump_param(extent));
            text.push('\n');
            extent = field.extent();
        }
        super::logger::log(pg_sys::INFO as i32, &text);
    }

    fn dump_record(&mut self, badfile: &str) {
        use std::io::Write;
        let start = (self.used_records - 1) * self.record_len;
        let record = &self.buffer[start..start + self.record_len];
        let result = (|| -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .append(self.badfile_started)
                .truncate(!self.badfile_started)
                .open(badfile)?;
            file.write_all(record)?;
            file.flush()
        })();
        if let Err(err) = result {
            error::raise_file(
                err.raw_os_error().unwrap_or(libc::EIO),
                format!("could not write parse badfile \"{badfile}\""),
            );
        }
        self.badfile_started = true;
    }
}

enum ParserConfig {
    Csv(Box<CsvParser>),
    Binary(BinaryConfig),
}

enum ParserRuntime {
    Csv(CsvParser),
    Binary(BinaryRuntime),
}

/// Parser setup is interior-mutable only until init; record conversion uses &mut self.
pub struct Parser {
    config: RefCell<Option<ParserConfig>>,
    runtime: OnceCell<ParserRuntime>,
}

impl Parser {
    pub fn create_csv() -> Self {
        Self {
            config: RefCell::new(Some(ParserConfig::Csv(Box::new(CsvParser::new())))),
            runtime: OnceCell::new(),
        }
    }

    pub fn create_binary() -> Self {
        Self {
            config: RefCell::new(Some(ParserConfig::Binary(BinaryConfig::default()))),
            runtime: OnceCell::new(),
        }
    }

    pub fn param(&self, keyword: &str, value: &str) -> bool {
        match self
            .config
            .borrow_mut()
            .as_mut()
            .expect("parser not initialized")
        {
            ParserConfig::Csv(parser) => parser.param(keyword, value),
            ParserConfig::Binary(config) => config.param(keyword, value),
        }
    }

    pub fn init(&self, checker: &mut Checker, infile: &str, desc: TupDesc, collation: pg_sys::Oid) {
        let config = self
            .config
            .borrow_mut()
            .take()
            .expect("parser initialized once");
        let runtime = match config {
            ParserConfig::Csv(mut parser) => {
                parser.init(checker, infile, desc, collation);
                ParserRuntime::Csv(*parser)
            }
            ParserConfig::Binary(config) => {
                ParserRuntime::Binary(config.init(checker, infile, desc, collation))
            }
        };
        assert!(self.runtime.set(runtime).is_ok(), "parser initialized once");
    }

    pub fn term(&mut self) -> i64 {
        match self.runtime.take() {
            Some(ParserRuntime::Csv(mut parser)) => parser.term(),
            Some(ParserRuntime::Binary(mut runtime)) => runtime.term(),
            None => match self.config.get_mut().take() {
                Some(ParserConfig::Csv(mut parser)) => parser.term(),
                Some(ParserConfig::Binary(config)) => config.offset.unwrap_or(0).max(0),
                None => 0,
            },
        }
    }

    pub fn binary_fields(&self) -> Vec<BinaryField> {
        match self.runtime.get() {
            Some(ParserRuntime::Binary(runtime)) => runtime.fields.clone(),
            Some(ParserRuntime::Csv(_)) => Vec::new(),
            None => match self.config.borrow().as_ref().expect("parser setup") {
                ParserConfig::Binary(config) => config.fields.clone(),
                ParserConfig::Csv(_) => Vec::new(),
            },
        }
    }

    pub fn dump_params(&self) {
        match self.runtime.get() {
            Some(ParserRuntime::Csv(parser)) => parser.dump_params(),
            Some(ParserRuntime::Binary(runtime)) => runtime.dump_params(),
            None => {}
        }
    }

    pub fn parsing_field(&self) -> i32 {
        match self.runtime.get() {
            Some(ParserRuntime::Csv(parser)) => parser.parsing_field(),
            Some(ParserRuntime::Binary(runtime)) => runtime.parsing_field,
            None => -1,
        }
    }

    pub fn set_parsing_field(&mut self, field: i32) {
        if let Some(ParserRuntime::Binary(runtime)) = self.runtime.get_mut() {
            runtime.parsing_field = field;
        }
    }

    fn parsing_field_mut(&mut self) -> &mut i32 {
        match self.runtime.get_mut().expect("parser initialized") {
            ParserRuntime::Csv(parser) => parser.parsing_field_mut(),
            ParserRuntime::Binary(runtime) => &mut runtime.parsing_field,
        }
    }

    pub fn next(&mut self, checker: &mut Checker) -> Option<Tuple> {
        match self.runtime.get_mut().expect("parser initialized") {
            ParserRuntime::Csv(parser) => parser.next(checker),
            ParserRuntime::Binary(runtime) => runtime.next(checker),
        }
    }

    pub fn convert_binary_record(
        &mut self,
        checker: &mut Checker,
        record: &mut [u8],
        filter_in_leader: bool,
    ) -> Tuple {
        match self.runtime.get_mut().expect("parser initialized") {
            ParserRuntime::Binary(runtime) => {
                runtime.convert_binary_record(checker, record, filter_in_leader)
            }
            ParserRuntime::Csv(_) => unreachable!("binary conversion requires a binary parser"),
        }
    }

    pub fn count(&self) -> i64 {
        match self.runtime.get() {
            Some(ParserRuntime::Csv(parser)) => parser.count(),
            Some(ParserRuntime::Binary(runtime)) => runtime.count,
            None => 0,
        }
    }

    pub fn dump_record(&mut self, badfile: &str) {
        match self.runtime.get_mut().expect("parser initialized") {
            ParserRuntime::Csv(parser) => parser.dump_record(badfile),
            ParserRuntime::Binary(runtime) => runtime.dump_record(badfile),
        }
    }
}

/// Owns the selected parser, common options, and the relation checker.
pub struct Reader {
    settings: RefCell<ReaderSettings>,
    parser: Parser,
    checker: RefCell<Option<Checker>>,
    errors: RefCell<Option<ReaderErrorState>>,
}

impl Reader {
    pub fn create(type_: Option<&str>) -> Self {
        let type_name = type_.unwrap_or("CSV");
        let parser = if keyword_is(type_name, "BINARY") || keyword_is(type_name, "FIXED") {
            Parser::create_binary()
        } else if keyword_is(type_name, "CSV")
            || keyword_is(type_name, "FUNCTION")
            || keyword_is(type_name, "TUPLE")
        {
            // FUNCTION and TUPLE use their own parser in the special path.
            Parser::create_csv()
        } else {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                format!("invalid TYPE \"{type_name}\""),
            );
        };
        Self {
            settings: RefCell::new(ReaderSettings::default()),
            parser,
            checker: RefCell::new(None),
            errors: RefCell::new(None),
        }
    }

    pub(crate) fn settings_mut(&self) -> RefMut<'_, ReaderSettings> {
        self.settings.borrow_mut()
    }

    pub fn param(&self, keyword: &str, value: &str) -> bool {
        self.settings.borrow_mut().param(keyword, value) || self.parser.param(keyword, value)
    }

    pub fn init(&self) {
        self.settings.borrow_mut().init();
        *self.errors.borrow_mut() = Some(ReaderErrorState::new(&self.settings.borrow()));
    }

    pub fn infile(&self) -> Option<String> {
        self.settings.borrow().infile().map(str::to_owned)
    }

    pub fn logfile(&self) -> Option<String> {
        self.settings.borrow().logfile().map(str::to_owned)
    }

    pub fn parse_badfile(&self) -> Option<String> {
        self.settings.borrow().parse_badfile().map(str::to_owned)
    }

    pub fn set_logfile(&self, path: &str) {
        self.settings.borrow_mut().set_logfile(path);
    }

    pub fn set_parse_badfile(&self, path: &str) {
        self.settings.borrow_mut().set_parse_badfile(path);
        if let Some(errors) = self.errors.borrow_mut().as_mut() {
            errors.parse_badfile = Some(path.to_owned());
        }
    }

    pub fn limit(&self) -> i64 {
        self.settings.borrow().limit()
    }

    pub fn max_parse_errors(&self) -> i64 {
        self.settings.borrow().max_parse_errors()
    }

    pub fn parse_errors(&self) -> i64 {
        self.errors
            .borrow()
            .as_ref()
            .map_or(0, ReaderErrorState::parse_errors)
    }

    pub fn checker_settings(&self) -> (i32, bool) {
        self.settings.borrow().checker_settings()
    }

    pub fn checker_init(&self, rel: &crate::pg::relation::Rel) {
        let (encoding, check_constraints) = self.checker_settings();
        *self.checker.borrow_mut() = Some(Checker::init(encoding, check_constraints, rel, None));
    }

    pub fn checker_init_for_desc(&self, desc: TupDesc) {
        let (encoding, check_constraints) = self.checker_settings();
        *self.checker.borrow_mut() = Some(Checker::for_desc_with_settings(
            desc,
            encoding,
            check_constraints,
        ));
    }

    pub fn parser_init(&self, infile: &str, desc: TupDesc, collation: pg_sys::Oid) {
        let mut checker = self.checker.borrow_mut();
        self.parser.init(
            checker.as_mut().expect("checker initialized"),
            infile,
            desc,
            collation,
        );
    }

    pub fn parser(&self) -> &Parser {
        &self.parser
    }

    fn read_next(&mut self) -> Option<Tuple> {
        let checker = self
            .checker
            .get_mut()
            .as_mut()
            .expect("checker initialized");
        let errors = self.errors.get_mut().as_mut().expect("reader initialized");
        loop {
            let result = pgtry::try_pg(|| {
                *self.parser.parsing_field_mut() = -1;
                let tuple = self.parser.next(checker)?;
                let tuple = checker.tuple(tuple, self.parser.parsing_field_mut());
                Some(checker.constraints(tuple, self.parser.parsing_field_mut()))
            });
            match result {
                Ok(tuple) => return tuple,
                Err(caught) => {
                    let field = self.parser.parsing_field();
                    let record = self.parser.count();
                    let stop =
                        errors.reject(caught, field, record, |path| self.parser.dump_record(path));
                    if stop {
                        return None;
                    }
                }
            }
        }
    }

    pub fn dump_params(&self) {
        super::logger::log(
            pg_sys::INFO as i32,
            &self.settings.borrow().dump_common_params(),
        );
        self.parser.dump_params();
    }

    pub fn close(mut self, _on_error: bool) -> i64 {
        let skip = self.parser.term();
        if let Some(checker) = self.checker.get_mut().as_mut() {
            checker.term();
        }
        skip
    }
}

impl Iterator for Reader {
    type Item = Tuple;

    fn next(&mut self) -> Option<Self::Item> {
        self.read_next()
    }
}
