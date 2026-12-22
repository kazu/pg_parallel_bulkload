//! The type and tuple functions a load of int4 and text columns goes
//! through: lsyscache.c and fmgr.c for their input functions, tupdesc.c's
//! copy, and heaptuple.c's forming and deforming of tuples of by-value and
//! varlena columns.

use std::ffi::{c_char, c_int, CStr};

use pgrx::pg_sys::{self, Datum, Oid};
use pgrx::PgSqlErrorCode;

use super::rel::{attr, populate_compact_attribute, CreateTemplateTupleDesc, INT4, TEXT};

/// `F_INT4IN`.
const INT4IN: u32 = 42;
/// `F_TEXTIN`.
const TEXTIN: u32 = 46;

#[no_mangle]
pub unsafe extern "C-unwind" fn CreateTupleDescCopy(desc: pg_sys::TupleDesc) -> pg_sys::TupleDesc {
    // SAFETY: a TupleDesc of rel.rs's layout.
    unsafe {
        let n = (*desc).natts;
        let copy = CreateTemplateTupleDesc(n);
        for i in 0..n as usize {
            let a = attr(copy, i);
            *a = *attr(desc, i);
            (*a).attnotnull = false;
            (*a).atthasdef = false;
            (*a).atthasmissing = false;
            (*a).attidentity = 0;
            (*a).attgenerated = 0;
            populate_compact_attribute(copy, i as c_int);
        }
        (*copy).tdtypeid = (*desc).tdtypeid;
        (*copy).tdtypmod = (*desc).tdtypmod;
        copy
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn FreeTupleDesc(desc: pg_sys::TupleDesc) {
    // SAFETY: a TupleDesc of CreateTemplateTupleDesc.
    unsafe { libc::free(desc.cast()) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn getTypeInputInfo(
    type_: Oid,
    typ_input: *mut Oid,
    typ_io_param: *mut Oid,
) {
    let input = match type_.to_u32() {
        INT4 => INT4IN,
        TEXT => TEXTIN,
        _ => panic!("pg_mock: int4 and text columns only"),
    };
    // SAFETY: out-pointers.
    unsafe {
        *typ_input = Oid::from(input);
        *typ_io_param = type_;
    }
}

/// The output functions a removed duplicate's row is printed with
/// (pg_bulkload's tuple_to_cstring).
#[no_mangle]
pub unsafe extern "C-unwind" fn getTypeOutputInfo(
    type_: Oid,
    typ_output: *mut Oid,
    typ_is_varlena: *mut bool,
) {
    let output = match type_.to_u32() {
        INT4 => pg_sys::F_INT4OUT,
        TEXT => pg_sys::F_TEXTOUT,
        _ => panic!("pg_mock: int4 and text columns only"),
    };
    // SAFETY: out-pointers.
    unsafe {
        *typ_output = Oid::from(output);
        *typ_is_varlena = type_.to_u32() == TEXT;
    }
}

/// int4out, or textout of an inline uncompressed value.
#[no_mangle]
pub unsafe extern "C-unwind" fn OidOutputFunctionCall(
    function_id: Oid,
    value: Datum,
) -> *mut c_char {
    let s = match function_id.to_u32() {
        pg_sys::F_INT4OUT => (value.value() as i32).to_string(),
        pg_sys::F_TEXTOUT => {
            // SAFETY: a text value, its header of 1 or 4 bytes.
            unsafe {
                let p = value.cast_mut_ptr::<u8>();
                let header = if *p & 0x01 != 0 { 1 } else { 4 };
                let bytes = std::slice::from_raw_parts(p.add(header), varsize_any(p) - header);
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
        _ => panic!("pg_mock: int4out and textout only"),
    };
    let s = std::ffi::CString::new(s).expect("no NUL");
    // SAFETY: a NUL-terminated string; pfree frees it.
    unsafe { libc::strdup(s.as_ptr()) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn fmgr_info(function_id: Oid, finfo: *mut pg_sys::FmgrInfo) {
    let f: unsafe extern "C-unwind" fn(pg_sys::FunctionCallInfo) -> Datum =
        match function_id.to_u32() {
            INT4IN => int4in,
            TEXTIN => textin,
            super::filter::KEEP => super::filter::keep,
            _ => panic!("pg_mock: int4in, textin and keep only"),
        };
    // SAFETY: an FmgrInfo to fill.
    unsafe {
        *finfo = std::mem::zeroed();
        (*finfo).fn_addr = Some(f);
        (*finfo).fn_oid = function_id;
        (*finfo).fn_nargs = 3;
        (*finfo).fn_strict = true;
        (*finfo).fn_mcxt = pg_sys::CurrentMemoryContext;
    }
}

/// int.c's int4in.
#[no_mangle]
unsafe extern "C-unwind" fn int4in(fcinfo: pg_sys::FunctionCallInfo) -> Datum {
    // SAFETY: a cstring argument.
    let s = unsafe { CStr::from_ptr((*fcinfo).args.as_slice(1)[0].value.cast_mut_ptr::<c_char>()) };
    let text = s.to_string_lossy();
    match text.trim().parse::<i32>() {
        Ok(v) => Datum::from(v),
        Err(_) => super::elog::throw(
            PgSqlErrorCode::ERRCODE_INVALID_TEXT_REPRESENTATION,
            format!("invalid input syntax for type integer: \"{text}\""),
        ),
    }
}

/// varlena.c's textin: the string in a varlena of a 4-byte header.
unsafe extern "C-unwind" fn textin(fcinfo: pg_sys::FunctionCallInfo) -> Datum {
    // SAFETY: a cstring argument; room for the header and its bytes.
    unsafe {
        let s = CStr::from_ptr((*fcinfo).args.as_slice(1)[0].value.cast_mut_ptr::<c_char>());
        let bytes = s.to_bytes();
        let size = 4 + bytes.len();
        let v = libc::malloc(size).cast::<u8>();
        v.cast::<u32>().write_unaligned((size as u32) << 2);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), v.add(4), bytes.len());
        Datum::from(v)
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn InputFunctionCall(
    flinfo: *mut pg_sys::FmgrInfo,
    s: *mut c_char,
    typ_io_param: Oid,
    typ_mod: i32,
) -> Datum {
    // SAFETY: an FmgrInfo of fmgr_info.
    unsafe {
        if s.is_null() && (*flinfo).fn_strict {
            return Datum::from(0);
        }
        let fc = super::call::fcinfo(&[
            Datum::from(s),
            Datum::from(typ_io_param),
            Datum::from(typ_mod),
        ]);
        (*fc).flinfo = flinfo;
        let datum = (*flinfo).fn_addr.expect("an input function")(fc);
        libc::free(fc.cast());
        datum
    }
}

unsafe fn call_function(flinfo: *mut pg_sys::FmgrInfo, collation: Oid, args: &[Datum]) -> Datum {
    let fc = super::call::fcinfo(args);
    // SAFETY: an FmgrInfo of fmgr_info and its argument block.
    unsafe {
        (*fc).flinfo = flinfo;
        (*fc).fncollation = collation;
        let datum = (*flinfo).fn_addr.expect("a function")(fc);
        assert!(
            !(*fc).isnull,
            "pg_mock: function {} returned NULL",
            (*flinfo).fn_oid.to_u32()
        );
        libc::free(fc.cast());
        datum
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn FunctionCall2Coll(
    flinfo: *mut pg_sys::FmgrInfo,
    collation: Oid,
    arg1: Datum,
    arg2: Datum,
) -> Datum {
    // SAFETY: the caller's FmgrInfo.
    unsafe { call_function(flinfo, collation, &[arg1, arg2]) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn FunctionCall3Coll(
    flinfo: *mut pg_sys::FmgrInfo,
    collation: Oid,
    arg1: Datum,
    arg2: Datum,
    arg3: Datum,
) -> Datum {
    // SAFETY: the caller's FmgrInfo.
    unsafe { call_function(flinfo, collation, &[arg1, arg2, arg3]) }
}

fn align_of(a: &pg_sys::FormData_pg_attribute) -> usize {
    match a.attalign as u8 {
        b'c' => 1,
        b's' => 2,
        b'i' => 4,
        _ => 8,
    }
}

/// postgres.h's VARSIZE_ANY: a 1-byte header's size, an external TOAST
/// pointer's (VARTAG_ONDISK), or a 4-byte header's.
pub unsafe fn varsize_any(p: *const u8) -> usize {
    // SAFETY: a varlena.
    unsafe {
        match *p {
            0x01 => {
                assert_eq!(*p.add(1), 18, "pg_mock: on-disk TOAST pointers only");
                2 + size_of::<pg_sys::varatt_external>()
            }
            b if b & 0x01 != 0 => (b >> 1) as usize,
            _ => (p.cast::<u32>().read_unaligned() >> 2) as usize,
        }
    }
}

/// VARATT_CAN_MAKE_SHORT: an uncompressed 4-byte header whose data fits a
/// 1-byte header.
unsafe fn can_make_short(p: *const u8) -> bool {
    // SAFETY: a varlena.
    unsafe { *p & 0x03 == 0 && varsize_any(p) - 3 <= 0x7F }
}

/// heaptuple.c's heap_compute_data_size.
#[no_mangle]
pub unsafe extern "C-unwind" fn heap_compute_data_size(
    desc: pg_sys::TupleDesc,
    values: *const Datum,
    isnull: *const bool,
) -> usize {
    let mut len = 0usize;
    // SAFETY: an entry of `values` and `isnull` per attribute of `desc`.
    unsafe {
        for i in 0..(*desc).natts as usize {
            if *isnull.add(i) {
                continue;
            }
            let a = &*attr(desc, i);
            let v = *values.add(i);
            if a.attlen > 0 {
                len = len.next_multiple_of(align_of(a)) + a.attlen as usize;
                continue;
            }
            let p = v.cast_mut_ptr::<u8>().cast_const();
            if a.attstorage as u8 != b'p' && can_make_short(p) {
                len += varsize_any(p) - 3;
            } else if *p & 0x01 != 0 {
                len += varsize_any(p);
            } else {
                len = len.next_multiple_of(align_of(a)) + varsize_any(p);
            }
        }
    }
    len
}

/// heaptuple.c's heap_fill_tuple: by-value columns at their alignment,
/// varlenas as heap_fill_tuple stores them (a TOAST pointer or a 1-byte
/// header unaligned, a short enough 4-byte header made a 1-byte one unless
/// the column is PLAIN, else aligned), and the null bitmap.
#[no_mangle]
pub unsafe extern "C-unwind" fn heap_fill_tuple(
    desc: pg_sys::TupleDesc,
    values: *const Datum,
    isnull: *const bool,
    data: *mut c_char,
    _data_size: usize,
    infomask: *mut u16,
    bit: *mut u8,
) {
    // SAFETY: as heap_compute_data_size; `data` has its room, `bit` a byte
    // per eight attributes.
    unsafe {
        *infomask &=
            !(pg_sys::HEAP_HASNULL | pg_sys::HEAP_HASVARWIDTH | pg_sys::HEAP_HASEXTERNAL) as u16;
        let data = data.cast::<u8>();
        let mut off = 0usize;
        for i in 0..(*desc).natts as usize {
            if *isnull.add(i) {
                *infomask |= pg_sys::HEAP_HASNULL as u16;
                continue;
            }
            if !bit.is_null() {
                *bit.add(i / 8) |= 1 << (i % 8);
            }
            let a = &*attr(desc, i);
            let v = *values.add(i);
            if a.attlen > 0 {
                off = off.next_multiple_of(align_of(a));
                let p = data.add(off);
                match a.attlen {
                    1 => *p = v.value() as u8,
                    2 => p.cast::<i16>().write_unaligned(v.value() as i16),
                    4 => p.cast::<i32>().write_unaligned(v.value() as i32),
                    _ => p.cast::<i64>().write_unaligned(v.value() as i64),
                }
                off += a.attlen as usize;
                continue;
            }
            *infomask |= pg_sys::HEAP_HASVARWIDTH as u16;
            let p = v.cast_mut_ptr::<u8>().cast_const();
            let size = varsize_any(p);
            if *p == 0x01 {
                *infomask |= pg_sys::HEAP_HASEXTERNAL as u16;
                std::ptr::copy_nonoverlapping(p, data.add(off), size);
                off += size;
            } else if *p & 0x01 != 0 {
                std::ptr::copy_nonoverlapping(p, data.add(off), size);
                off += size;
            } else if a.attstorage as u8 != b'p' && can_make_short(p) {
                *data.add(off) = (((size - 3) << 1) | 0x01) as u8;
                std::ptr::copy_nonoverlapping(p.add(4), data.add(off + 1), size - 4);
                off += size - 3;
            } else {
                off = off.next_multiple_of(align_of(a));
                std::ptr::copy_nonoverlapping(p, data.add(off), size);
                off += size;
            }
        }
    }
}

/// heaptuple.c's heap_form_tuple.
#[no_mangle]
pub unsafe extern "C-unwind" fn heap_form_tuple(
    desc: pg_sys::TupleDesc,
    values: *const Datum,
    isnull: *const bool,
) -> pg_sys::HeapTuple {
    super::steps::record(super::steps::Step::Formed);
    super::steps::delay_form();
    // SAFETY: `values` and `isnull` hold an entry per attribute of `desc`.
    unsafe {
        let n = (*desc).natts as usize;
        let hasnull = std::slice::from_raw_parts(isnull, n).iter().any(|&b| b);
        let mut hoff = std::mem::offset_of!(pg_sys::HeapTupleHeaderData, t_bits);
        if hasnull {
            hoff += n.div_ceil(8);
        }
        hoff = hoff.next_multiple_of(8);
        let data_len = heap_compute_data_size(desc, values, isnull);
        let len = hoff + data_len;
        let tuplesize = size_of::<pg_sys::HeapTupleData>().next_multiple_of(8);
        let tuple = libc::calloc(1, tuplesize + len).cast::<pg_sys::HeapTupleData>();
        let td = tuple
            .cast::<u8>()
            .add(tuplesize)
            .cast::<pg_sys::HeapTupleHeaderData>();
        (*tuple).t_len = len as u32;
        (*tuple).t_self.ip_blkid = pg_sys::BlockIdData {
            bi_hi: 0xffff,
            bi_lo: 0xffff,
        };
        (*tuple).t_data = td;
        (*td).t_choice.t_datum.datum_len_ = (len as i32) << 2;
        (*td).t_choice.t_datum.datum_typmod = (*desc).tdtypmod;
        (*td).t_choice.t_datum.datum_typeid = (*desc).tdtypeid;
        (*td).t_infomask2 = n as u16;
        (*td).t_hoff = hoff as u8;
        let bits = if hasnull {
            (*td).t_bits.as_mut_ptr()
        } else {
            std::ptr::null_mut()
        };
        heap_fill_tuple(
            desc,
            values,
            isnull,
            td.cast::<c_char>().add(hoff),
            data_len,
            &mut (*td).t_infomask,
            bits,
        );
        tuple
    }
}

/// heaptuple.c's heap_deform_tuple: the attributes past the tuple's own
/// are NULL (none has a missing value).
#[no_mangle]
pub unsafe extern "C-unwind" fn heap_deform_tuple(
    tuple: pg_sys::HeapTuple,
    desc: pg_sys::TupleDesc,
    values: *mut Datum,
    isnull: *mut bool,
) {
    // SAFETY: a tuple of `desc`; an entry of `values` and `isnull` per
    // attribute.
    unsafe {
        let td = (*tuple).t_data;
        let hasnull = (*td).t_infomask & pg_sys::HEAP_HASNULL as u16 != 0;
        let bits = (*td).t_bits.as_ptr();
        let data = td.cast::<u8>().add((*td).t_hoff as usize);
        let natts = ((*td).t_infomask2 & pg_sys::HEAP_NATTS_MASK as u16) as usize;
        let mut off = 0usize;
        for i in 0..(*desc).natts as usize {
            if i >= natts || (hasnull && *bits.add(i / 8) & (1 << (i % 8)) == 0) {
                *values.add(i) = Datum::from(0usize);
                *isnull.add(i) = true;
                continue;
            }
            *isnull.add(i) = false;
            let a = &*attr(desc, i);
            if a.attlen > 0 {
                off = off.next_multiple_of(align_of(a));
                let p = data.add(off);
                *values.add(i) = Datum::from(match a.attlen {
                    1 => *p as usize,
                    2 => p.cast::<i16>().read_unaligned() as usize,
                    4 => p.cast::<i32>().read_unaligned() as usize,
                    _ => p.cast::<i64>().read_unaligned() as usize,
                });
                off += a.attlen as usize;
                continue;
            }
            // a 4-byte header is aligned, its pad bytes zero
            if *data.add(off) == 0 {
                off = off.next_multiple_of(align_of(a));
            }
            *values.add(i) = Datum::from(data.add(off));
            off += varsize_any(data.add(off));
        }
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn heap_freetuple(htup: pg_sys::HeapTuple) {
    // SAFETY: a tuple of heap_form_tuple.
    unsafe { libc::free(htup.cast()) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn HeapTupleHeaderGetDatum(tuple: pg_sys::HeapTupleHeader) -> Datum {
    Datum::from(tuple)
}
