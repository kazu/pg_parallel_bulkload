//! Tuple descriptors and heap tuples.

use std::marker::PhantomData;
use std::ptr::NonNull;

use pgrx::pg_sys;

pub use pg_sys::{BlockNumber, CommandId, Datum, ItemPointerData, OffsetNumber, TransactionId};

/// A tuple descriptor PostgreSQL owns (a relation's, or one `create_template` made).
#[derive(Clone, Copy)]
pub struct TupDesc(NonNull<pg_sys::TupleDescData>);

impl TupDesc {
    pub(crate) fn from_raw(p: pg_sys::TupleDesc) -> TupDesc {
        TupDesc(NonNull::new(p).expect("a NULL TupleDesc"))
    }

    pub(crate) fn raw(self) -> pg_sys::TupleDesc {
        self.0.as_ptr()
    }

    pub fn natts(self) -> usize {
        // SAFETY: a live descriptor.
        unsafe { (*self.0.as_ptr()).natts as usize }
    }

    /// `TupleDescAttr(desc, i)`: the full attribute after the compact ones (PG 18).
    pub(crate) fn attr(self, i: usize) -> &'static pg_sys::FormData_pg_attribute {
        assert!(i < self.natts());
        // SAFETY: the PG 18 layout: natts CompactAttributes, then natts
        // FormData_pg_attribute; the descriptor outlives the loader's use.
        unsafe {
            let desc = self.0.as_ptr();
            let base = (*desc).compact_attrs.as_ptr().add((*desc).natts as usize)
                as *const pg_sys::FormData_pg_attribute;
            &*base.add(i)
        }
    }

    /// `NameStr(attr->attname)`.
    pub fn attr_name(self, i: usize) -> String {
        let name = &self.attr(i).attname.data;
        // SAFETY: NameData is NUL-terminated within its 64 bytes.
        unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    /// `attr->attstorage`.
    pub fn attr_storage(self, i: usize) -> u8 {
        self.attr(i).attstorage as u8
    }

    /// `CreateTemplateTupleDesc(n)` with `TupleDescInitEntry(i + 1, NULL, types[i], -1, 0)`.
    pub fn of_types(types: &[pg_sys::Oid]) -> TupDesc {
        // SAFETY: plain calls; the entries are initialised in order.
        unsafe {
            let desc = pg_sys::CreateTemplateTupleDesc(types.len() as i32);
            for (i, t) in types.iter().enumerate() {
                pg_sys::TupleDescInitEntry(
                    desc,
                    (i + 1) as pg_sys::AttrNumber,
                    std::ptr::null(),
                    *t,
                    -1,
                    0,
                );
            }
            TupDesc::from_raw(desc)
        }
    }
}

/// A heap tuple PostgreSQL allocated in the current memory context (freed
/// with the context or by `free`), or one over bytes the caller holds
/// (`TupleBuf`).  Copying the handle does not copy the tuple; two handles
/// are equal when they are of the same tuple.
#[derive(Clone, Copy, PartialEq)]
pub struct Tuple(NonNull<pg_sys::HeapTupleData>);

impl Tuple {
    pub(crate) fn from_raw(p: pg_sys::HeapTuple) -> Tuple {
        Tuple(NonNull::new(p).expect("a NULL HeapTuple"))
    }

    pub fn raw(self) -> pg_sys::HeapTuple {
        self.0.as_ptr()
    }

    /// `t_len`.
    pub fn size(self) -> usize {
        // SAFETY: a live tuple.
        unsafe { (*self.0.as_ptr()).t_len as usize }
    }

    /// The tuple image `t_data` points at, `t_len` bytes.
    pub fn image(self) -> &'static [u8] {
        // SAFETY: a live tuple whose data is t_len bytes; the slice lives as
        // long as the tuple's memory context (the caller's responsibility, as in C).
        unsafe {
            let t = &*self.0.as_ptr();
            std::slice::from_raw_parts(t.t_data as *const u8, t.t_len as usize)
        }
    }

    /// `heap_form_tuple(desc, values, isnull)`.
    pub fn form(desc: TupDesc, values: &[Datum], isnull: &[bool]) -> Tuple {
        assert!(values.len() >= desc.natts() && isnull.len() >= desc.natts());
        // SAFETY: arrays of at least natts entries; heap_form_tuple copies them.
        unsafe {
            Tuple::from_raw(super::raw::heap_form_tuple(
                desc.raw(),
                values.as_ptr() as *mut Datum,
                isnull.as_ptr() as *mut bool,
            ))
        }
    }

    /// `heap_deform_tuple(tuple, desc, values, isnull)`.
    pub fn deform(self, desc: TupDesc, values: &mut [Datum], isnull: &mut [bool]) {
        assert!(values.len() >= desc.natts() && isnull.len() >= desc.natts());
        // SAFETY: arrays of at least natts entries.
        unsafe {
            super::raw::heap_deform_tuple(
                self.0.as_ptr(),
                desc.raw(),
                values.as_mut_ptr(),
                isnull.as_mut_ptr(),
            )
        }
    }

    /// Format a heap row as pg_bulkload writes a removed duplicate to its bad file.
    pub(crate) fn format_bulkload_record(self, desc: TupDesc) -> String {
        match String::from_utf8(self.format_bulkload_record_bytes(desc)) {
            Ok(text) => text,
            Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
        }
    }

    /// Format a bad-file row in the database encoding.
    pub(crate) fn format_bulkload_record_bytes(self, desc: TupDesc) -> Vec<u8> {
        let columns = desc.natts();
        let mut values = Box::<[Datum]>::new_uninit_slice(columns);
        let mut nulls = Box::<[bool]>::new_uninit_slice(columns);
        // SAFETY: Each output has desc.natts() slots. PG18 initializes both
        // outputs for every attribute, including NULL and missing attributes.
        let (values, nulls) = unsafe {
            super::raw::heap_deform_tuple(
                self.0.as_ptr(),
                desc.raw(),
                values.as_mut_ptr().cast(),
                nulls.as_mut_ptr().cast(),
            );
            (values.assume_init(), nulls.assume_init())
        };

        let mut bytes = Vec::new();
        let mut need_comma = false;
        let mut reserved_output = false;
        for i in 0..columns {
            let attr = desc.attr(i);
            if attr.attisdropped {
                continue;
            }
            if !nulls[i] && !reserved_output {
                bytes.reserve(self.size().max(16));
                reserved_output = true;
            }
            if need_comma {
                bytes.push(b',');
            }
            need_comma = true;
            if nulls[i] {
                continue;
            }

            // SAFETY: the descriptor gives the type of this live datum, and
            // PostgreSQL owns the output string in the current memory context.
            let value = unsafe {
                let mut output_oid = pg_sys::Oid::INVALID;
                let mut is_varlena = false;
                super::raw::getTypeOutputInfo(attr.atttypid, &mut output_oid, &mut is_varlena);
                std::ffi::CStr::from_ptr(super::raw::OidOutputFunctionCall(output_oid, values[i]))
                    .to_bytes()
            };
            let needs_quotes = value.is_empty()
                || value.iter().any(|&byte| {
                    matches!(byte, b'"' | b'\\' | b'(' | b')' | b',')
                        // SAFETY: isspace accepts the unsigned byte value as c_int.
                        || unsafe { libc::isspace(byte as i32) != 0 }
                });
            if needs_quotes {
                bytes.push(b'"');
            }
            for &byte in value {
                if matches!(byte, b'"' | b'\\') {
                    bytes.push(byte);
                }
                bytes.push(byte);
            }
            if needs_quotes {
                bytes.push(b'"');
            }
        }
        bytes
    }

    /// `heap_copytuple`: a copy in the current memory context.
    pub fn copy(self) -> Tuple {
        // SAFETY: a live tuple.
        unsafe { Tuple::from_raw(super::raw::heap_copytuple(self.0.as_ptr())) }
    }

    /// `heap_freetuple`.
    pub fn free(self) {
        // SAFETY: a tuple made in one palloc as heap_form_tuple makes it
        // (heap_copytuple, ToastWriter::toast), given up here.
        unsafe { super::raw::heap_freetuple(self.0.as_ptr()) }
    }

    /// `t_self`.
    pub fn tid(self) -> ItemPointerData {
        // SAFETY: a live tuple.
        unsafe { (*self.0.as_ptr()).t_self }
    }

    /// `ItemPointerSet(&tuple->t_self, blkno, offnum)`.
    pub fn set_tid(self, blkno: BlockNumber, offnum: OffsetNumber) {
        // SAFETY: a live tuple.
        unsafe {
            let t = &mut *self.0.as_ptr();
            t.t_self.ip_blkid.bi_hi = (blkno >> 16) as u16;
            t.t_self.ip_blkid.bi_lo = (blkno & 0xffff) as u16;
            t.t_self.ip_posid = offnum;
        }
    }

    /// pg_bulkload's DIRECT stamping before the tuple is placed: no
    /// transaction bits, xmin/cmin from the leader, xmax invalid.
    pub fn stamp(self, xid: TransactionId, cid: CommandId) {
        // SAFETY: a live tuple with a header; the fields are those of
        // HeapTupleHeaderSetXmin/SetCmin/SetXmax.
        unsafe {
            let h = &mut *(*self.0.as_ptr()).t_data;
            h.t_infomask &= !(pg_sys::HEAP_XACT_MASK as u16);
            h.t_infomask2 &= !(pg_sys::HEAP2_XACT_MASK as u16);
            h.t_infomask |= pg_sys::HEAP_XMAX_INVALID as u16;
            h.t_choice.t_heap.t_xmin = xid;
            h.t_choice.t_heap.t_field3.t_cid = cid;
            h.t_infomask &= !(pg_sys::HEAP_COMBOCID as u16);
            h.t_choice.t_heap.t_xmax = TransactionId::INVALID;
        }
    }
}

/// A `HeapTupleData` over bytes the caller holds (an exchange body): no
/// allocation, valid while the bytes are.
pub struct TupleBuf<'a> {
    data: pg_sys::HeapTupleData,
    _bytes: PhantomData<&'a [u8]>,
}

impl<'a> TupleBuf<'a> {
    pub fn over(image: &'a [u8]) -> TupleBuf<'a> {
        TupleBuf {
            data: pg_sys::HeapTupleData {
                t_len: image.len() as u32,
                t_self: ItemPointerData::default(),
                t_tableOid: pg_sys::Oid::INVALID,
                t_data: image.as_ptr() as pg_sys::HeapTupleHeader,
            },
            _bytes: PhantomData,
        }
    }

    pub fn tuple(&mut self) -> Tuple {
        Tuple(NonNull::from(&mut self.data))
    }
}

/// The 16 bytes of a uuid value (not NULL), where the value lies.
pub fn uuid_bytes(datum: Datum) -> &'static [u8; 16] {
    // SAFETY: a uuid datum points to its pg_uuid_t, 16 bytes.
    unsafe { &*datum.cast_mut_ptr::<[u8; 16]>() }
}

/// The data of a varlena value (not NULL) where it lies, unless it is
/// compressed or external (`VarData` detoasts those): one read of its header.
#[inline]
pub fn var_bytes(datum: Datum) -> Option<&'static [u8]> {
    use pgrx::varlena::{varatt_is_1b, varatt_is_1b_e, varatt_is_4b_c, varsize_1b, varsize_4b};
    let raw = datum.cast_mut_ptr::<pg_sys::varlena>();
    // SAFETY: a varlena datum; a short (1-byte) header that is not external,
    // or a 4-byte one that is not compressed, has its data right after it.
    unsafe {
        let (data, len) = if varatt_is_1b(raw) {
            if varatt_is_1b_e(raw) {
                return None;
            }
            (
                pgrx::varlena::vardata_1b(raw),
                varsize_1b(raw) - pg_sys::VARHDRSZ_SHORT,
            )
        } else if varatt_is_4b_c(raw) {
            return None;
        } else {
            (
                pgrx::varlena::vardata_4b(raw),
                varsize_4b(raw) - pg_sys::VARHDRSZ,
            )
        };
        Some(std::slice::from_raw_parts(data as *const u8, len))
    }
}

/// The data bytes of a varlena value (not NULL) once detoasted: from its
/// header, or for a compressed or external one `toast_raw_datum_size`.
#[inline]
pub fn var_data_len(datum: Datum) -> usize {
    // SAFETY: a varlena datum.
    var_bytes(datum).map_or_else(
        || unsafe { pg_sys::toast_raw_datum_size(datum) } - pg_sys::VARHDRSZ,
        <[u8]>::len,
    )
}

/// A varlena value's data, detoasted (`pg_detoast_datum_packed`) while
/// this lives; a copy detoasting made is freed on drop.
pub struct VarData {
    raw: *mut pg_sys::varlena,
    v: *mut pg_sys::varlena,
}

impl VarData {
    /// `datum`: a value (not NULL) of a varlena type.
    pub fn of(datum: Datum) -> VarData {
        let raw = datum.cast_mut_ptr::<pg_sys::varlena>();
        // SAFETY: a varlena datum; pg_detoast_datum_packed returns it as it
        // is unless it is compressed or external (fmgr.c, `var_bytes`'s
        // `None`), and is asked only then.
        let v = match var_bytes(datum) {
            Some(_) => raw,
            None => unsafe { pg_sys::pg_detoast_datum_packed(raw) },
        };
        VarData { raw, v }
    }

    /// The data, without the varlena header.
    pub fn data(&self) -> &[u8] {
        // SAFETY: a detoasted varlena holds `varsize_any_exhdr` data bytes.
        unsafe {
            std::slice::from_raw_parts(
                pgrx::varlena::vardata_any(self.v) as *const u8,
                pgrx::varlena::varsize_any_exhdr(self.v),
            )
        }
    }
}

impl Drop for VarData {
    fn drop(&mut self) {
        if self.v != self.raw {
            // SAFETY: the copy pg_detoast_datum_packed palloc'd.
            unsafe { pg_sys::pfree(self.v.cast()) }
        }
    }
}
