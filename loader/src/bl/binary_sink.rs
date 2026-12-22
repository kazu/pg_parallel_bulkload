//! The BINARY writer's fixed-width records and sample control file.

use std::ffi::{CStr, CString};
use std::path::Path;

use pgrx::{pg_sys, PgSqlErrorCode};

use super::reader::{parse_binary_col, BinaryField, FieldKind};
use super::WriterResult;
use crate::options::keyword_is;
use crate::pg::error;
use crate::pg::fd::{self, Fd};
use crate::pg::fmgr;
use crate::pg::memory::Context;
use crate::pg::tuple::{Datum, TupDesc, Tuple};

const WRITE_LINE_NUM: usize = 100;
const MAXPGPATH: usize = 1024;

pub(crate) struct BinarySink {
    output: Option<String>,
    fields: Vec<BinaryField>,
    desc: Option<TupDesc>,
    context: Option<Context>,
    rec_len: usize,
    buffer: Vec<u8>,
    used_rec_cnt: usize,
    values: Vec<Datum>,
    nulls: Vec<bool>,
    bin_fd: Option<Fd>,
    ctl_fd: Option<Fd>,
    count: i64,
}

impl BinarySink {
    pub(crate) fn new() -> Self {
        Self {
            output: None,
            fields: Vec::new(),
            desc: None,
            context: None,
            rec_len: 0,
            buffer: Vec::new(),
            used_rec_cnt: 0,
            values: Vec::new(),
            nulls: Vec::new(),
            bin_fd: None,
            ctl_fd: None,
            count: 0,
        }
    }

    pub(crate) fn output(&self) -> Option<&str> {
        self.output.as_deref()
    }

    pub(crate) fn fields(&self) -> &[BinaryField] {
        &self.fields
    }

    pub(crate) fn dump_params(&self) -> String {
        let mut params = String::from("WRITER = BINARY\n");
        let mut previous_extent = 0;
        for field in &self.fields {
            params.push_str("OUT_COL = ");
            params.push_str(&field.dump_param(previous_extent));
            params.push('\n');
            previous_extent = field.extent();
        }
        params
    }

    pub(crate) fn param(&mut self, keyword: &str, value: &str) -> bool {
        if keyword_is(keyword, "CHECK_CONSTRAINTS") || keyword_is(keyword, "FORCE_NOT_NULL") {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                format!("does not support parameter \"{keyword}\" in \"WRITER = BINARY\""),
            );
        }
        if keyword_is(keyword, "TABLE") || keyword_is(keyword, "OUTPUT") {
            if value.len() + ".ctl".len() >= MAXPGPATH {
                error::internal("binary output file name is too long");
            }
            if !Path::new(value).is_absolute() {
                error::raise(
                    PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    format!("relative path not allowed for OUTPUT: {value}"),
                );
            }
            if !fmgr::superuser() {
                error::raise(
                    PgSqlErrorCode::ERRCODE_INSUFFICIENT_PRIVILEGE,
                    "must be superuser to use pg_bulkload to a file",
                );
            }
            if self.output.is_some() {
                error::raise(
                    PgSqlErrorCode::ERRCODE_SYNTAX_ERROR,
                    format!("duplicate parameter: {keyword}"),
                );
            }
            self.output = Some(value.to_owned());
            return true;
        }
        if keyword_is(keyword, "OUT_COL") {
            let previous_extent = self.fields.last().map_or(0, BinaryField::extent);
            let field = parse_binary_col(value, previous_extent, false, true)
                .unwrap_or_else(|err| error::raise(err.code, err.message));
            self.fields.push(field);
            return true;
        }
        false
    }

    pub(crate) fn init(&mut self) {
        let output = self.output.as_deref().unwrap_or_else(|| {
            error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                "OUTPUT is not specified",
            )
        });
        check_output_file(output, "binary output file");
        check_output_file(&format!("{output}.ctl"), "sample control file");

        let types: Vec<_> = self
            .fields
            .iter()
            .map(|field| field.kind.type_oid())
            .collect();
        self.desc = Some(TupDesc::of_types(&types));
        self.rec_len = self.fields.iter().map(|field| field.len).sum();
        self.buffer = vec![0; self.rec_len * WRITE_LINE_NUM];
        self.values = vec![Datum::from(0usize); self.fields.len()];
        self.nulls = vec![false; self.fields.len()];
        self.context = Some(Context::create(Context::current(), c"BinaryWriter"));
    }

    pub(crate) fn tuple_desc(&self) -> TupDesc {
        self.desc.expect("BINARY writer initialized")
    }

    pub(crate) fn context(&self) -> pg_sys::MemoryContext {
        self.context.expect("BINARY writer initialized").raw()
    }

    pub(crate) fn set_count(&mut self, count: i64) {
        self.count = count;
    }

    /// Apply the old BinaryWriterCheckerTuple checks before a parallel queue send.
    pub(crate) fn check_tuple(&mut self, tuple: Tuple) -> Tuple {
        tuple.deform(self.tuple_desc(), &mut self.values, &mut self.nulls);
        for (index, field) in self.fields.iter().enumerate() {
            if self.nulls[index] {
                if field.nullif.is_empty() {
                    error::raise(
                        PgSqlErrorCode::ERRCODE_NOT_NULL_VIOLATION,
                        "null value violates not-null constraint",
                    );
                }
                continue;
            }
            let value = self.values[index].value();
            match field.kind {
                FieldKind::Char | FieldKind::Varchar => {
                    // SAFETY: the CSTRING datum is live until the queue sends the tuple.
                    let bytes = unsafe { CStr::from_ptr(value as *const i8) }.to_bytes();
                    if bytes.len() > field.len {
                        error::raise(
                            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                            format!("value too long for type character({})", field.len),
                        );
                    }
                }
                FieldKind::Uint2 => {
                    let number = value as i32;
                    if !(0..=u16::MAX as i32).contains(&number) {
                        error::raise(
                            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                            format!(
                                "value \"{number}\" is out of range for type unsigned smallint"
                            ),
                        );
                    }
                }
                FieldKind::Uint4 => {
                    let number = value as i64;
                    if !(0..=u32::MAX as i64).contains(&number) {
                        error::raise(
                            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                            format!("value \"{number}\" is out of range for type unsigned integer"),
                        );
                    }
                }
                _ => {}
            }
        }
        tuple
    }

    pub(crate) fn insert(&mut self, tuple: Tuple) {
        self.check_tuple(tuple);
        let mut pos = self.rec_len * self.used_rec_cnt;
        for (index, field) in self.fields.iter().enumerate() {
            let out = &mut self.buffer[pos..pos + field.len];
            if self.nulls[index] {
                write_null(out, field);
            } else {
                write_value(out, field, self.values[index]);
            }
            pos += field.len;
        }

        if self.bin_fd.is_none() {
            let output = self.output.as_deref().expect("OUTPUT specified");
            self.bin_fd = Some(open_output_file(output, "binary output file"));
            self.ctl_fd = Some(open_output_file(
                &format!("{output}.ctl"),
                "sample control file",
            ));
        }
        self.used_rec_cnt += 1;
        if self.used_rec_cnt >= WRITE_LINE_NUM {
            let len = self.rec_len * self.used_rec_cnt;
            self.bin_fd
                .expect("binary output file open")
                .write_once_eio(&self.buffer[..len])
                .unwrap_or_else(|errno| {
                    error::raise_file(errno, "could not write to binary output file")
                });
            self.used_rec_cnt = 0;
        }
    }

    pub(crate) fn close(&mut self, on_error: bool) -> WriterResult {
        if self.used_rec_cnt > 0 {
            let len = self.rec_len * self.used_rec_cnt;
            if let Some(fd) = self.bin_fd {
                if let Err(errno) = fd.write_once_eio(&self.buffer[..len]) {
                    error::warn_file(errno, "could not write to binary output file");
                }
            }
            self.used_rec_cnt = 0;
        }
        if self.count > 0 {
            let ctl = self.control_text();
            if let Some(fd) = self.ctl_fd {
                if let Err(errno) = fd.write_once_eio(ctl.as_bytes()) {
                    error::warn_file(errno, "could not write to sample control file");
                }
            }
        }
        close_output_file(&mut self.bin_fd, "binary output file");
        close_output_file(&mut self.ctl_fd, "sample control file");
        if !on_error {
            if let Some(context) = self.context.take() {
                context.delete();
            }
        }
        WriterResult {
            num_dup_new: 0,
            num_dup_old: 0,
        }
    }

    fn control_text(&self) -> String {
        let output = self.output.as_deref().expect("OUTPUT specified");
        let basename = output.rsplit('/').next().expect("absolute path");
        let filename = basename
            .rfind('.')
            .filter(|&dot| dot > 0)
            .map_or(basename, |dot| &basename[..dot]);
        let mut ctl = format!(
            "INPUT = {output}\nOUTPUT = {filename}\nLOGFILE = {output}.log\nPARSE_BADFILE = {output}.prs\nDUPLICATE_BADFILE = {output}.dup\n\
             PARSE_ERRORS = INFINITE\nDUPLICATE_ERRORS = 0\nON_DUPLICATE_KEEP = NEW\nSKIP = 0\nLIMIT = INFINITE\n\
             CHECK_CONSTRAINTS = NO\nMULTI_PROCESS = YES\nVERBOSE = NO\nTRUNCATE = NO\nWRITER = DIRECT\nTYPE = BINARY\n"
        );
        let mut previous_extent = 0;
        for field in &self.fields {
            ctl.push_str("COL = ");
            ctl.push_str(&field.dump_param(previous_extent));
            ctl.push('\n');
            previous_extent = field.extent();
        }
        // SAFETY: PostgreSQL returns a static, NUL-terminated encoding name.
        let encoding =
            unsafe { CStr::from_ptr(pg_sys::GetDatabaseEncodingName()) }.to_string_lossy();
        ctl.push_str(&format!("# ENCODING = {encoding}\n"));
        ctl
    }
}

fn write_null(out: &mut [u8], field: &BinaryField) {
    if field.kind.character() {
        out.fill(b' ');
        let nul = field
            .nullif
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(field.nullif.len());
        out[..nul].copy_from_slice(&field.nullif[..nul]);
    } else {
        out.copy_from_slice(&field.nullif);
    }
}

fn write_value(out: &mut [u8], field: &BinaryField, value: Datum) {
    let raw = value.value();
    match field.kind {
        FieldKind::Char | FieldKind::Varchar => {
            // SAFETY: the tuple's CSTRING datum lives until the next context reset.
            let bytes = unsafe { CStr::from_ptr(raw as *const i8) }.to_bytes();
            out.fill(b' ');
            out[..bytes.len()].copy_from_slice(bytes);
        }
        FieldKind::Int2 => out.copy_from_slice(&(raw as i16).to_ne_bytes()),
        FieldKind::Int4 => out.copy_from_slice(&(raw as i32).to_ne_bytes()),
        FieldKind::Int8 => out.copy_from_slice(&(raw as i64).to_ne_bytes()),
        FieldKind::Uint2 => {
            let number = raw as i32;
            out.copy_from_slice(&(number as u16).to_ne_bytes());
        }
        FieldKind::Uint4 => {
            let number = raw as i64;
            out.copy_from_slice(&(number as u32).to_ne_bytes());
        }
        FieldKind::Float4 => out.copy_from_slice(&(raw as u32).to_ne_bytes()),
        FieldKind::Float8 => out.copy_from_slice(&(raw as u64).to_ne_bytes()),
    }
}

fn output_name(path: &str) -> CString {
    CString::new(path).unwrap_or_else(|_| {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "file name contains NUL",
        )
    })
}

fn open_output_file(path: &str, filetype: &str) -> Fd {
    let name = output_name(path);
    fd::basic_open_perm(&name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600)
        .unwrap_or_else(|errno| error::raise_file(errno, format!("could not open {filetype}")))
}

fn check_output_file(path: &str, filetype: &str) {
    let name = output_name(path);
    let mut file = Some(open_output_file(path, filetype));
    close_output_file(&mut file, filetype);
    let _ = fd::unlink(&name);
}

fn close_output_file(file: &mut Option<Fd>, filetype: &str) {
    if let Some(fd) = file.take() {
        if let Err(errno) = fd.fsync() {
            error::warn_file(errno, format!("could not fsync {filetype}"));
        }
        if let Err(errno) = fd.close() {
            error::warn_file(errno, format!("could not close {filetype}"));
        }
    }
}
