//! Input sources and the CSV parser for the single-process loader.

use std::ffi::{c_char, c_int, CStr, CString};
use std::ptr::NonNull;

use pgrx::pg_sys;
use pgrx::PgSqlErrorCode;

use super::convert::{Checker, Filter, Former};
use crate::pg::error;
use crate::pg::tuple::{TupDesc, Tuple};

// PostgreSQL 18 exposes pq_flush as a macro over this dispatch table.
#[repr(C)]
struct PqCommMethodsPrefix {
    _comm_reset: unsafe extern "C" fn(),
    flush: unsafe extern "C" fn() -> c_int,
}

unsafe extern "C" {
    fn pq_startmsgread();
    fn pq_getbyte() -> c_int;
    fn pq_getmessage(buf: pg_sys::StringInfo, maxlen: c_int) -> c_int;
    #[link_name = "PqCommMethods"]
    static PQ_COMM_METHODS: *const PqCommMethodsPrefix;
}

enum SourceKind {
    File(NonNull<libc::FILE>),
    Remote {
        message: NonNull<pg_sys::StringInfoData>,
        eof: bool,
    },
}

/// PostgreSQL-managed file or the frontend COPY data stream.
pub struct Source(SourceKind);

impl Source {
    pub fn create(path: &str, desc: TupDesc) -> Self {
        if path.eq_ignore_ascii_case("stdin") {
            // SAFETY: backend output destination is process-local state.
            if unsafe { pg_sys::whereToSendOutput } != pg_sys::CommandDest::DestRemote {
                error::raise(
                    PgSqlErrorCode::ERRCODE_FEATURE_NOT_SUPPORTED,
                    "local stdin read is not supported",
                );
            }
            let nattrs = (0..desc.natts())
                .filter(|&i| !desc.attr(i).attisdropped)
                .count();
            let mut response = pg_sys::StringInfoData::default();
            // SAFETY: protocol calls use a live backend and initialize response.
            unsafe {
                pg_sys::pq_beginmessage(&mut response, b'G' as c_char);
                pg_sys::pq_sendbyte(&mut response, 0);
                pg_sys::pq_sendint16(&mut response, nattrs as u16);
                for _ in 0..nattrs {
                    pg_sys::pq_sendint16(&mut response, 0);
                }
                pg_sys::pq_endmessage(&mut response);
                let methods = PQ_COMM_METHODS;
                assert!(!methods.is_null(), "PqCommMethods is not initialized");
                pg_sys::ffi::pg_guard_ffi_boundary(|| ((*methods).flush)());
            }
            // SAFETY: makeStringInfo allocates backend-managed memory.
            let message = unsafe { pg_sys::makeStringInfo() };
            return Self(SourceKind::Remote {
                message: NonNull::new(message).expect("makeStringInfo returned NULL"),
                eof: false,
            });
        }
        if !path.starts_with('/') {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                format!("relative path not allowed for INPUT: {path}"),
            );
        }
        let path = CString::new(path).expect("INPUT path contains no NUL");
        // SAFETY: NUL-terminated absolute path and static mode.
        let file = unsafe { pg_sys::AllocateFile(path.as_ptr(), c"r".as_ptr()) };
        let Some(file) = NonNull::new(file.cast::<libc::FILE>()) else {
            let errno = std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO);
            error::raise_file(
                errno,
                format!("could not open \"{}\"", path.to_string_lossy()),
            );
        };
        #[cfg(target_os = "linux")]
        unsafe {
            // Match FileSource's nonblocking hints; failures are advisory.
            libc::posix_fadvise(
                libc::fileno(file.as_ptr()),
                0,
                0,
                libc::POSIX_FADV_SEQUENTIAL | libc::POSIX_FADV_NOREUSE | libc::POSIX_FADV_WILLNEED,
            );
        }
        Self(SourceKind::File(file))
    }

    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        match &mut self.0 {
            SourceKind::File(file) => {
                // SAFETY: buf is writable and the stream is open.
                let n =
                    unsafe { libc::fread(buf.as_mut_ptr().cast(), 1, buf.len(), file.as_ptr()) };
                if unsafe { libc::ferror(file.as_ptr()) } != 0 {
                    let errno = std::io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EIO);
                    error::raise_file(errno, "could not read from source file");
                }
                n
            }
            SourceKind::Remote { message, eof } => read_remote(message, eof, buf),
        }
    }

    pub fn close(self) {
        match self.0 {
            SourceKind::File(file) => {
                // SAFETY: FreeFile closes a stream AllocateFile returned.
                if unsafe { pg_sys::FreeFile(file.as_ptr().cast()) } < 0 {
                    let errno = std::io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EIO);
                    error::warn_file(errno, "could not close source file");
                }
            }
            SourceKind::Remote { .. } => send_result_description(),
        }
    }
}

/// pg_bulkload sends a result description after leaving COPY mode.  libpq
/// expects this before the eight-column result row of pg_bulkload().
fn send_result_description() {
    let columns: [(&CStr, pg_sys::Oid, u16); 8] = [
        (c"skip", pg_sys::INT8OID, 8),
        (c"count", pg_sys::INT8OID, 8),
        (c"parse_errors", pg_sys::INT8OID, 8),
        (c"duplicate_new", pg_sys::INT8OID, 8),
        (c"duplicate_old", pg_sys::INT8OID, 8),
        (c"system_time", pg_sys::FLOAT8OID, 8),
        (c"user_time", pg_sys::FLOAT8OID, 8),
        (c"duration", pg_sys::FLOAT8OID, 8),
    ];
    let mut message = pg_sys::StringInfoData::default();
    // SAFETY: initialized by pq_beginmessage and owned by PostgreSQL until
    // pq_endmessage sends it.
    unsafe {
        pg_sys::pq_beginmessage(&mut message, b'T' as c_char);
        pg_sys::pq_sendint16(&mut message, columns.len() as u16);
        for &(name, oid, len) in &columns {
            pg_sys::pq_sendstring(&mut message, name.as_ptr());
            pg_sys::pq_sendint32(&mut message, 0);
            pg_sys::pq_sendint16(&mut message, 0);
            pg_sys::pq_sendint32(&mut message, oid.to_u32());
            pg_sys::pq_sendint16(&mut message, len);
            pg_sys::pq_sendint32(&mut message, u32::MAX);
            pg_sys::pq_sendint16(&mut message, 0);
        }
        pg_sys::pq_endmessage(&mut message);
    }
}

fn read_remote(
    message: &mut NonNull<pg_sys::StringInfoData>,
    eof: &mut bool,
    out: &mut [u8],
) -> usize {
    let mut copied = 0;
    while copied < out.len() && !*eof {
        // SAFETY: message remains allocated throughout the source lifetime.
        let msg = unsafe { message.as_mut() };
        while msg.cursor >= msg.len {
            // SAFETY: backend protocol read.
            let kind = unsafe {
                pg_sys::ffi::pg_guard_ffi_boundary(|| {
                    pq_startmsgread();
                    pq_getbyte()
                })
            };
            if kind == libc::EOF {
                error::raise(
                    PgSqlErrorCode::ERRCODE_CONNECTION_FAILURE,
                    "unexpected EOF on client connection",
                );
            }
            let maxlen = if kind == b'd' as c_int {
                0x3fff_ffff
            } else if matches!(kind as u8, b'c' | b'f' | b'H' | b'S') {
                10000
            } else {
                error::raise(
                    PgSqlErrorCode::ERRCODE_PROTOCOL_VIOLATION,
                    format!("unexpected message type 0x{kind:02X} during COPY from stdin"),
                );
            };
            // SAFETY: pq_getmessage fills the initialized StringInfo.
            if unsafe { pg_sys::ffi::pg_guard_ffi_boundary(|| pq_getmessage(msg, maxlen)) } != 0 {
                error::raise(
                    PgSqlErrorCode::ERRCODE_CONNECTION_FAILURE,
                    "unexpected EOF on client connection",
                );
            }
            match kind as u8 {
                b'd' => {}
                b'c' => {
                    *eof = true;
                    return copied;
                }
                b'f' => {
                    // SAFETY: pq_getmsgstring returns a pointer into the live message.
                    let reason = unsafe { CStr::from_ptr(pg_sys::pq_getmsgstring(msg)) };
                    error::raise(
                        PgSqlErrorCode::ERRCODE_QUERY_CANCELED,
                        format!("COPY from stdin failed: {}", reason.to_string_lossy()),
                    );
                }
                b'H' | b'S' => continue,
                _ => unreachable!(),
            }
        }
        let n = (msg.len - msg.cursor).min((out.len() - copied) as c_int) as usize;
        // SAFETY: n bytes fit both buffers.
        unsafe {
            pg_sys::pq_copymsgbytes(msg, out[copied..].as_mut_ptr().cast(), n as c_int);
        }
        copied += n;
    }
    copied
}

const INITIAL_BUF_LEN: usize = 1024 * 1024;
const MAX_BUF_LEN: usize = 16 * INITIAL_BUF_LEN;

pub(crate) struct CsvParser {
    source: Option<Source>,
    filter: Filter,
    former: Option<Former>,
    desc: Option<TupDesc>,
    buffer: Vec<u8>,
    pos: usize,
    end: usize,
    eof: bool,
    record: Vec<u8>,
    field_buf: Vec<u8>,
    delim: Option<u8>,
    quote: Option<u8>,
    escape: Option<u8>,
    null: Option<Vec<u8>>,
    force_not_null_names: Vec<String>,
    force_not_null: Vec<bool>,
    filter_name: Option<String>,
    offset: Option<i64>,
    need_offset: i64,
    count: i64,
    parsing_field: i32,
    badfile: Option<(String, std::io::BufWriter<std::fs::File>)>,
}

impl CsvParser {
    pub(crate) fn new() -> Self {
        Self {
            source: None,
            filter: Filter::none(),
            former: None,
            desc: None,
            buffer: Vec::new(),
            pos: 0,
            end: 0,
            eof: false,
            record: Vec::new(),
            field_buf: Vec::new(),
            delim: None,
            quote: None,
            escape: None,
            null: None,
            force_not_null_names: Vec::new(),
            force_not_null: Vec::new(),
            filter_name: None,
            offset: None,
            need_offset: 0,
            count: 0,
            parsing_field: 0,
            badfile: None,
        }
    }

    pub(crate) fn param(&mut self, keyword: &str, value: &str) -> bool {
        use crate::options::{keyword_is, parse_int64};
        let single = || {
            if value.len() != 1 {
                error::raise(
                    PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    format!("must be a single one-byte character: \"{value}\""),
                );
            }
            value.as_bytes()[0]
        };
        let duplicate = || {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                format!("duplicate {keyword} specified"),
            )
        };
        if keyword_is(keyword, "DELIMITER") {
            if self.delim.is_some() {
                duplicate();
            }
            self.delim = Some(single());
        } else if keyword_is(keyword, "QUOTE") {
            if self.quote.is_some() {
                duplicate();
            }
            self.quote = Some(single());
        } else if keyword_is(keyword, "ESCAPE") {
            if self.escape.is_some() {
                duplicate();
            }
            self.escape = Some(single());
        } else if keyword_is(keyword, "NULL") {
            if self.null.is_some() {
                duplicate();
            }
            self.null = Some(value.as_bytes().to_vec());
        } else if keyword_is(keyword, "FORCE_NOT_NULL") {
            self.force_not_null_names.push(value.to_owned());
        } else if keyword_is(keyword, "SKIP") || keyword_is(keyword, "OFFSET") {
            if self.offset.is_some() {
                duplicate();
            }
            self.offset = Some(parse_int64(value, 0));
        } else if keyword_is(keyword, "FILTER") {
            if self.filter_name.is_some() {
                duplicate();
            }
            self.filter_name = Some(value.to_owned());
        } else {
            return false;
        }
        true
    }

    pub(crate) fn init(
        &mut self,
        checker: &mut Checker,
        infile: &str,
        desc: TupDesc,
        collation: pg_sys::Oid,
    ) {
        let delim = *self.delim.get_or_insert(b',');
        let quote = *self.quote.get_or_insert(b'"');
        self.escape.get_or_insert(b'"');
        let null = self.null.get_or_insert_with(Vec::new);
        if null.contains(&delim) {
            error::internal("DELIMITER cannot be appear in the NULL parameter");
        }
        if null.contains(&quote) {
            error::internal("QUOTE cannot be appear in the NULL parameter");
        }
        if !self.force_not_null_names.is_empty() && self.filter_name.is_some() {
            error::internal("cannot use FILTER with FORCE_NOT_NULL");
        }
        self.need_offset = self.offset.unwrap_or(0);
        self.source = Some(Source::create(infile, desc));
        self.filter = self
            .filter_name
            .as_deref()
            .map(Filter::named)
            .unwrap_or_else(Filter::none);
        // pg_sys calls inside Filter::init already have generated guards.
        let status = self.filter.init(desc, collation);
        checker.set_tuple_status(status);
        let former = Former::init(&mut self.filter, desc);
        self.force_not_null = vec![false; desc.natts().max(former.maxfields())];
        for name in &self.force_not_null_names {
            let Some(index) = (0..desc.natts()).find(|&i| desc.attr_name(i) == name.as_str())
            else {
                error::raise(
                    PgSqlErrorCode::ERRCODE_UNDEFINED_COLUMN,
                    format!("invalid column name [{name}]"),
                );
            };
            self.force_not_null[index] = true;
        }
        self.former = Some(former);
        self.desc = Some(desc);
    }

    pub(crate) fn count(&self) -> i64 {
        self.count
    }

    pub(crate) fn parsing_field(&self) -> i32 {
        self.parsing_field
    }

    pub(crate) fn parsing_field_mut(&mut self) -> &mut i32 {
        &mut self.parsing_field
    }

    pub(crate) fn term(&mut self) -> i64 {
        use std::io::Write;
        if let Some((path, mut file)) = self.badfile.take() {
            if let Err(err) = file.flush() {
                error::raise_file(
                    err.raw_os_error().unwrap_or(libc::EIO),
                    format!("could not write parse badfile \"{path}\""),
                );
            }
        }
        if let Some(source) = self.source.take() {
            source.close();
        }
        self.filter.term();
        if let Some(former) = self.former.as_mut() {
            former.term();
        }
        self.offset.unwrap_or(0)
    }

    pub(crate) fn dump_params(&self) {
        fn quote_string(value: &str) -> String {
            if !value
                .bytes()
                .any(|b| matches!(b, b'"' | b'#' | b' ' | b'\t'))
            {
                return value.to_owned();
            }
            format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
        }
        fn quote_char(value: u8) -> String {
            quote_string(&(value as char).to_string())
        }
        let mut text = format!(
            "TYPE = CSV\nSKIP = {}\nDELIMITER = {}\nQUOTE = {}\nESCAPE = {}\nNULL = {}\n",
            self.offset.unwrap_or(0),
            quote_char(self.delim.unwrap_or(b',')),
            quote_char(self.quote.unwrap_or(b'"')),
            quote_char(self.escape.unwrap_or(b'"')),
            quote_string(&String::from_utf8_lossy(
                self.null.as_deref().unwrap_or_default()
            )),
        );
        if let Some(name) = &self.filter_name {
            text.push_str(&format!("FILTER = {name}\n"));
        }
        for name in &self.force_not_null_names {
            text.push_str(&format!("FORCE_NOT_NULL = {}\n", quote_string(name)));
        }
        super::logger::log(pg_sys::INFO as i32, &text);
    }

    fn read_byte(&mut self) -> Option<u8> {
        if self.pos == self.end {
            if self.eof {
                return None;
            }
            if self.buffer.is_empty() {
                self.buffer.resize(INITIAL_BUF_LEN, 0);
            }
            let n = self
                .source
                .as_mut()
                .expect("CSV source initialized")
                .read(&mut self.buffer);
            self.pos = 0;
            self.end = n;
            if n == 0 {
                self.eof = true;
                return None;
            }
        }
        let byte = self.buffer[self.pos];
        self.pos += 1;
        Some(byte)
    }

    fn peek_byte(&mut self) -> Option<u8> {
        let byte = self.read_byte()?;
        self.pos -= 1;
        Some(byte)
    }

    fn skip_lines(&mut self) {
        while self.need_offset > 0 {
            let Some(byte) = self.read_byte() else {
                let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                error::raise_file(
                    errno,
                    format!(
                        "could not skip {} lines in the input file",
                        self.need_offset
                    ),
                );
            };
            if byte == b'\r' {
                if self.peek_byte() == Some(b'\n') {
                    self.read_byte();
                }
                self.need_offset -= 1;
            } else if byte == b'\n' {
                self.need_offset -= 1;
            }
        }
    }

    /// Read one logical record, preserving quoted line endings.
    fn read_record(&mut self) -> bool {
        self.record.clear();
        let (quote, escape, delim) = (
            self.quote.unwrap_or(b'"'),
            self.escape.unwrap_or(b'"'),
            self.delim.unwrap_or(b','),
        );
        let mut in_quote = false;
        let mut field_count = 1;
        loop {
            let Some(byte) = self.read_byte() else {
                if self.record.is_empty() {
                    return false;
                }
                if in_quote {
                    self.parsing_field = field_count;
                    error::internal("unterminated CSV quoted field");
                }
                return true;
            };
            if self.record.is_empty() {
                self.count += 1;
            }
            if !in_quote && byte != quote && (byte == b'\n' || byte == b'\r') {
                if byte == b'\r' && self.peek_byte() == Some(b'\n') {
                    self.read_byte();
                }
                return true;
            }
            self.record.push(byte);
            if self.record.len() > MAX_BUF_LEN {
                error::internal("CSV record exceeds the maximum buffer length");
            }
            if in_quote {
                if byte == escape {
                    if matches!(self.peek_byte(), Some(next) if next == quote || next == escape) {
                        let next = self.read_byte().expect("peeked byte");
                        self.record.push(next);
                        continue;
                    }
                    if byte == quote {
                        in_quote = false;
                    }
                } else if byte == quote {
                    in_quote = false;
                }
            } else if byte == quote {
                in_quote = true;
            } else if byte == delim {
                field_count += 1;
            }
        }
    }

    /// Decode one record while retaining the source length for NULL matching.
    fn split_fields(&mut self, maxfields: usize) -> Vec<Option<usize>> {
        let (delim, quote, escape) = (
            self.delim.unwrap_or(b','),
            self.quote.unwrap_or(b'"'),
            self.escape.unwrap_or(b'"'),
        );
        self.field_buf.clear();
        let mut fields = Vec::with_capacity(maxfields.min(16));
        let mut field_start = 0;
        let mut raw_start = 0;
        let mut in_quote = false;
        let mut i = 0;
        while i < self.record.len() {
            let byte = self.record[i];
            if in_quote {
                if byte == escape
                    && i + 1 < self.record.len()
                    && (self.record[i + 1] == quote || self.record[i + 1] == escape)
                {
                    self.field_buf.push(self.record[i + 1]);
                    i += 2;
                    continue;
                }
                if byte == quote {
                    in_quote = false;
                } else {
                    self.field_buf.push(byte);
                }
            } else if byte == quote {
                in_quote = true;
            } else if byte == delim {
                let field = self.finish_field(fields.len(), field_start, i - raw_start, maxfields);
                fields.push(field);
                field_start = self.field_buf.len();
                raw_start = i + 1;
            } else {
                self.field_buf.push(byte);
            }
            i += 1;
        }
        if in_quote {
            self.parsing_field = fields.len() as i32 + 1;
            error::internal("unterminated CSV quoted field");
        }
        let field = self.finish_field(
            fields.len(),
            field_start,
            self.record.len() - raw_start,
            maxfields,
        );
        fields.push(field);
        fields
    }

    fn finish_field(
        &mut self,
        index: usize,
        field_start: usize,
        raw_len: usize,
        maxfields: usize,
    ) -> Option<usize> {
        let is_null = index < maxfields
            && !self.force_not_null[self
                .former
                .as_ref()
                .expect("former initialized")
                .attnum(index)]
            && self.null.as_deref().unwrap_or_default().len() == raw_len
            && self.null.as_deref().unwrap_or_default() == &self.field_buf[field_start..];
        if is_null {
            self.field_buf.truncate(field_start);
            None
        } else {
            if self.field_buf[field_start..].contains(&0) {
                error::internal("CSV field contains a zero byte");
            }
            self.field_buf.push(0);
            Some(field_start)
        }
    }

    pub(crate) fn next(&mut self, checker: &mut Checker) -> Option<Tuple> {
        self.skip_lines();
        if !self.read_record() {
            return None;
        }
        let (maxfields, minfields) = {
            let former = self.former.as_ref().expect("CSV former initialized");
            (former.maxfields(), former.minfields())
        };
        let mut fields = self.split_fields(maxfields);
        if maxfields == 0 && self.record.is_empty() {
            fields.clear();
        }
        self.parsing_field = fields.len() as i32;
        if fields.len() > maxfields {
            error::internal("extra data after last expected column");
        }
        if fields.len() < minfields {
            if self.filter.is_set() {
                error::raise_with_detail(
                    PgSqlErrorCode::ERRCODE_INTERNAL_ERROR,
                    format!("missing data for argument {}", fields.len() + 1),
                    format!("only {} arguments, required {maxfields}", fields.len()),
                );
            }
            let attnum = self
                .former
                .as_ref()
                .expect("CSV former initialized")
                .attnum(fields.len());
            let column = self.desc.expect("CSV desc initialized").attr_name(attnum);
            error::raise_with_detail(
                PgSqlErrorCode::ERRCODE_INTERNAL_ERROR,
                format!("missing data for column \"{column}\""),
                format!("only {} columns, required {maxfields}", fields.len()),
            );
        }
        // The C parser converts all field encodings before running any type input
        // function. Preserve that order so the first error is the same.
        let converted = fields
            .iter()
            .map(|field| {
                field.map(|offset| {
                    // SAFETY: split_fields NUL-terminates every non-NULL field
                    // and no field_buf mutation occurs until conversion ends.
                    let text =
                        unsafe { CStr::from_ptr(self.field_buf.as_ptr().add(offset).cast()) };
                    checker.convert_cstr(text)
                })
            })
            .collect::<Vec<_>>();
        let former = self.former.as_mut().expect("CSV former initialized");
        for (i, value) in converted.iter().enumerate() {
            self.parsing_field = i as i32 + 1;
            let index = former.attnum(i);
            if let Some(value) = value {
                let datum = former.value_of_converted_cstr(value.as_ref(), index);
                former.set_value(index, datum, false);
            } else {
                former.set_value(index, crate::pg::tuple::Datum::from(0usize), true);
            }
        }
        for i in fields.len()..maxfields {
            let (datum, isnull) = self.filter.default_arg(i - minfields);
            former.set_value(i, datum, isnull);
        }
        self.parsing_field = -1;
        Some(if self.filter.is_set() {
            self.filter.tuple(former, &mut self.parsing_field)
        } else {
            former.tuple()
        })
    }

    pub(crate) fn dump_record(&mut self, badfile: &str) {
        use std::io::Write;
        let result = (|| -> std::io::Result<()> {
            if self.badfile.is_none() {
                let file = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(badfile)?;
                self.badfile = Some((badfile.to_owned(), std::io::BufWriter::new(file)));
            }
            let file = &mut self.badfile.as_mut().expect("opened parse badfile").1;
            file.write_all(&self.record)?;
            file.write_all(b"\n")
        })();
        if let Err(err) = result {
            error::raise_file(
                err.raw_os_error().unwrap_or(libc::EIO),
                format!("could not write parse badfile \"{badfile}\""),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_buffer_is_allocated_on_first_read() {
        let mut parser = CsvParser::new();
        assert!(parser.buffer.is_empty());

        // A libc stream exercises the first CSV read without a PostgreSQL backend.
        let file = unsafe { libc::tmpfile() };
        let file = NonNull::new(file).expect("temporary stream");
        let input = b"a,b\n";
        assert_eq!(
            unsafe { libc::fwrite(input.as_ptr().cast(), 1, input.len(), file.as_ptr()) },
            input.len()
        );
        unsafe { libc::rewind(file.as_ptr()) };
        parser.source = Some(Source(SourceKind::File(file)));

        for &byte in input {
            assert_eq!(parser.read_byte(), Some(byte));
        }
        assert_eq!(parser.read_byte(), None);
        assert_eq!(parser.buffer.len(), INITIAL_BUF_LEN);

        let _ = parser.source.take();
        assert_eq!(unsafe { libc::fclose(file.as_ptr()) }, 0);
    }
}
