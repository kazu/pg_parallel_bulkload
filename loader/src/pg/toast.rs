//! TOAST: the toast_helper steps of `heap_toast_insert_or_update`, varlena
//! headers, and the pieces `toast_save_datum` is made of.

use std::ptr::NonNull;

use pgrx::pg_sys;
use ppbl_ring::toast::Moved;

use super::relation::{LockMode, Oid, Rel};
use super::tuple::{Datum, TupDesc, Tuple};

/// `MaximumBytesPerTuple(TOAST_TUPLES_PER_PAGE)` with BLCKSZ 8192: the
/// threshold and the target (`TOAST_TUPLE_THRESHOLD`, `TOAST_TUPLE_TARGET`).
pub const TOAST_TUPLE_THRESHOLD: usize = 2032;
pub const TOAST_TUPLE_TARGET: i32 = 2032;
/// `MaximumBytesPerTuple(TOAST_TUPLES_PER_PAGE_MAIN)`.
pub const TOAST_TUPLE_TARGET_MAIN: usize = 8160;
/// `EXTERN_TUPLE_MAX_SIZE - MAXALIGN(SizeofHeapTupleHeader) - sizeof(int32) - VARHDRSZ - sizeof(Oid)`.
pub const TOAST_MAX_CHUNK_SIZE: usize = 1996;
/// `sizeof(HeapTupleHeaderData)` less the bitmap: 23.
pub const SIZEOF_HEAP_TUPLE_HEADER: usize = 23;
/// `MAXALIGN(sizeof(HeapTupleData))`.
pub const HEAPTUPLESIZE: usize = 32;
pub const VARHDRSZ: usize = 4;
/// `VARHDRSZ_EXTERNAL + sizeof(varatt_external)`.
const TOAST_POINTER_SIZE: usize = 2 + std::mem::size_of::<pg_sys::varatt_external>();
const VARTAG_ONDISK: u8 = 18;
const VARLENA_EXTSIZE_BITS: u32 = 30;
const VARLENA_EXTSIZE_MASK: u32 = (1 << VARLENA_EXTSIZE_BITS) - 1;

/// `TYPSTORAGE_EXTENDED`.
pub const TYPSTORAGE_EXTENDED: u8 = b'x';

// ring's copies of the toast_helper.h flags `externalize` sets
const _: () = assert!(
    ppbl_ring::toast::TOAST_NEEDS_FREE == pg_sys::TOAST_NEEDS_FREE as u8
        && ppbl_ring::toast::TOAST_NEEDS_CHANGE == pg_sys::TOAST_NEEDS_CHANGE as u8
        && ppbl_ring::toast::TOASTCOL_NEEDS_FREE == pg_sys::TOASTCOL_NEEDS_FREE as u8
        && ppbl_ring::toast::TOASTCOL_IGNORE == pg_sys::TOASTCOL_IGNORE as u8
);

/// `BITMAPLEN(natts)`.
pub const fn bitmap_len(natts: usize) -> usize {
    natts.div_ceil(8)
}

/// `toast_get_valid_index(toastrelid, lock)`.
pub fn valid_toast_index(toast_relid: Oid, lock: LockMode) -> Oid {
    // SAFETY: plain call.
    unsafe { pg_sys::toast_get_valid_index(toast_relid, lock.raw()) }
}

/// `GetNewObjectId()` on the row's path: the OID counter goes on by one, as
/// for pg_bulkload's chunk_id.
pub fn advance_oid_counter() {
    // SAFETY: plain call.
    unsafe { super::raw::GetNewObjectId() };
}

/// `GetNewObjectId()`.
pub fn get_new_object_id() -> Oid {
    // SAFETY: plain call.
    unsafe { pg_sys::GetNewObjectId() }
}

/// The `ToastTupleContext` of one tuple being toasted: its deformed values
/// and the per-attribute bookkeeping of toast_helper.
pub struct ToastContext<'b> {
    ttc: pg_sys::ToastTupleContext,
    values: &'b mut [Datum],
    isnull: &'b mut [bool],
    attrs: &'b mut [pg_sys::ToastAttrInfo],
    desc: TupDesc,
    moved: &'b mut Moved<Datum>,
}

/// The arrays a `ToastContext` works in, allocated once per writer (the C
/// code has them on the stack, `MaxHeapAttributeNumber` long).
pub struct ToastBuffers {
    values: Vec<Datum>,
    isnull: Vec<bool>,
    attrs: Vec<pg_sys::ToastAttrInfo>,
    /// the values the last tuple toasted in these buffers moved out, added to
    /// by `externalize_with` and emptied by the toaster's caller
    pub moved: Moved<Datum>,
}

impl ToastBuffers {
    pub fn new(natts: usize) -> ToastBuffers {
        ToastBuffers {
            values: vec![Datum::from(0usize); natts],
            isnull: vec![false; natts],
            // SAFETY: a zeroed ToastAttrInfo is what toast_tuple_init overwrites.
            attrs: vec![unsafe { std::mem::zeroed::<pg_sys::ToastAttrInfo>() }; natts],
            moved: Moved::new(),
        }
    }
}

impl<'b> ToastContext<'b> {
    /// Deform `tuple` and `toast_tuple_init` over `rel`, in `bufs`.
    pub fn init(rel: &Rel, tuple: Tuple, bufs: &'b mut ToastBuffers) -> ToastContext<'b> {
        let desc = rel.descr();
        let natts = desc.natts();
        let values = &mut bufs.values[..natts];
        let isnull = &mut bufs.isnull[..natts];
        let attrs = &mut bufs.attrs[..natts];
        tuple.deform(desc, values, isnull);
        let mut ctx = ToastContext {
            ttc: pg_sys::ToastTupleContext {
                ttc_rel: rel.raw(),
                ttc_values: std::ptr::null_mut(),
                ttc_isnull: std::ptr::null_mut(),
                ttc_oldvalues: std::ptr::null_mut(),
                ttc_oldisnull: std::ptr::null_mut(),
                ttc_attr: std::ptr::null_mut(),
                ttc_flags: 0,
            },
            values,
            isnull,
            attrs,
            desc,
            moved: &mut bufs.moved,
        };
        ctx.ttc.ttc_values = ctx.values.as_mut_ptr();
        ctx.ttc.ttc_isnull = ctx.isnull.as_mut_ptr();
        ctx.ttc.ttc_attr = ctx.attrs.as_mut_ptr();
        // SAFETY: the context points at the borrowed arrays, which outlive it.
        unsafe { super::raw::toast_tuple_init(&mut ctx.ttc) };
        ctx
    }

    pub fn natts(&self) -> usize {
        self.values.len()
    }

    /// `ttc_flags & TOAST_HAS_NULLS`.
    pub fn has_nulls(&self) -> bool {
        self.ttc.ttc_flags & pg_sys::TOAST_HAS_NULLS as u8 != 0
    }

    /// `ttc_flags & TOAST_NEEDS_CHANGE`.
    pub fn needs_change(&self) -> bool {
        self.ttc.ttc_flags & pg_sys::TOAST_NEEDS_CHANGE as u8 != 0
    }

    /// `heap_compute_data_size(desc, values, isnull)`.
    pub fn data_size(&self) -> usize {
        // SAFETY: arrays of natts entries.
        unsafe {
            super::raw::heap_compute_data_size(
                self.desc.raw(),
                self.values.as_ptr() as *mut Datum,
                self.isnull.as_ptr() as *mut bool,
            )
        }
    }

    /// `toast_tuple_find_biggest_attribute`: `None` for its -1.
    pub fn find_biggest_attribute(
        &mut self,
        for_compression: bool,
        check_main: bool,
    ) -> Option<usize> {
        // SAFETY: an initialised context.
        let n = unsafe {
            super::raw::toast_tuple_find_biggest_attribute(
                &mut self.ttc,
                for_compression,
                check_main,
            )
        };
        usize::try_from(n).ok()
    }

    /// `toast_tuple_try_compression(ttc, attribute)`.
    pub fn try_compression(&mut self, attribute: usize) {
        // SAFETY: an initialised context and an attribute below natts.
        unsafe { super::raw::toast_tuple_try_compression(&mut self.ttc, attribute as i32) }
    }

    /// `attr->tai_colflags |= TOASTCOL_INCOMPRESSIBLE`.
    pub fn mark_incompressible(&mut self, attribute: usize) {
        self.attrs[attribute].tai_colflags |= pg_sys::TOASTCOL_INCOMPRESSIBLE as u8;
    }

    /// `attr->tai_size`.
    pub fn attr_size(&self, attribute: usize) -> usize {
        self.attrs[attribute].tai_size as usize
    }

    /// `TupleDescAttr(desc, attribute)->attstorage`.
    pub fn attr_storage(&self, attribute: usize) -> u8 {
        self.desc.attr_storage(attribute)
    }

    /// `toast_tuple_externalize(ttc, attribute, 0)` with `save` in place of
    /// `toast_save_datum`: the value is replaced by what `save` makes of it
    /// and kept in the buffers' `moved` (`ppbl_ring::toast::externalize`).
    pub fn externalize_with(&mut self, attribute: usize, save: impl FnOnce(Varlena) -> Datum) {
        ppbl_ring::toast::externalize(
            attribute,
            &mut self.values[attribute],
            &mut self.attrs[attribute].tai_colflags,
            &mut self.ttc.ttc_flags,
            |old| save(Varlena::of_datum(old)),
            self.moved,
        );
    }

    /// The tuple over the changed values, as heap_toast_insert_or_update
    /// builds it: the old header, natts and hoff reset, `heap_fill_tuple`.
    pub fn form_changed_tuple(&self, original: Tuple) -> Tuple {
        let natts = self.natts();
        let mut header_len = SIZEOF_HEAP_TUPLE_HEADER;
        if self.has_nulls() {
            header_len += bitmap_len(natts);
        }
        let header_len = super::page::maxalign(header_len);
        let data_len = self.data_size();
        let tuple_len = header_len + data_len;
        // SAFETY: palloc0 of HEAPTUPLESIZE + tuple_len, laid out as
        // heap_form_tuple does (HeapTupleData, then the header and data).
        unsafe {
            let t = super::raw::palloc0(HEAPTUPLESIZE + tuple_len) as pg_sys::HeapTuple;
            let old = &*original.raw();
            (*t).t_len = tuple_len as u32;
            (*t).t_self = old.t_self;
            (*t).t_tableOid = old.t_tableOid;
            let new_data = (t as *mut u8).add(HEAPTUPLESIZE) as pg_sys::HeapTupleHeader;
            (*t).t_data = new_data;
            std::ptr::copy_nonoverlapping(
                old.t_data as *const u8,
                new_data as *mut u8,
                SIZEOF_HEAP_TUPLE_HEADER,
            );
            // HeapTupleHeaderSetNatts
            (*new_data).t_infomask2 =
                ((*new_data).t_infomask2 & !(pg_sys::HEAP_NATTS_MASK as u16)) | natts as u16;
            (*new_data).t_hoff = header_len as u8;
            super::raw::heap_fill_tuple(
                self.desc.raw(),
                self.values.as_ptr() as *mut Datum,
                self.isnull.as_ptr() as *mut bool,
                (new_data as *mut u8).add(header_len) as *mut i8,
                data_len,
                &mut (*new_data).t_infomask,
                if self.has_nulls() {
                    (*new_data).t_bits.as_mut_ptr()
                } else {
                    std::ptr::null_mut()
                },
            );
            Tuple::from_raw(t)
        }
    }

    /// `toast_tuple_cleanup`.
    pub fn cleanup(mut self) {
        // SAFETY: an initialised context.
        unsafe { super::raw::toast_tuple_cleanup(&mut self.ttc) }
    }
}

/// Free a value the toaster made (`TOASTCOL_NEEDS_FREE`), moved out of a
/// row whose entries no longer read it.
pub fn free_value(value: Datum) {
    // SAFETY: a value toast_helper palloc'd, no longer referenced.
    unsafe { super::raw::pfree(value.cast_mut_ptr()) }
}

/// An in-memory varlena (never an external pointer here) and what
/// `toast_save_datum` reads off its header.
pub struct Varlena(NonNull<u8>);

/// The bytes to chunk and the toast pointer's size fields.
pub struct VarlenaView<'a> {
    pub data: &'a [u8],
    pub rawsize: i32,
    /// `va_extinfo`: the external size with the compression method in the top bits
    pub extinfo: u32,
}

impl Varlena {
    fn of_datum(value: Datum) -> Varlena {
        Varlena(NonNull::new(value.cast_mut_ptr::<u8>()).expect("a NULL varlena"))
    }

    /// The header cases of `toast_save_datum`: short, compressed, or plain.
    pub fn view(&self) -> VarlenaView<'_> {
        // SAFETY: a varlena in memory; its header says how long it is.
        unsafe {
            let p = self.0.as_ptr();
            let b0 = *p;
            if b0 & 0x01 == 0x01 {
                // VARATT_IS_SHORT
                let len = ((b0 >> 1) & 0x7f) as usize - 1;
                VarlenaView {
                    data: std::slice::from_raw_parts(p.add(1), len),
                    rawsize: (len + VARHDRSZ) as i32,
                    extinfo: len as u32,
                }
            } else {
                let header = u32::from_ne_bytes(*(p as *const [u8; 4]));
                let size = ((header >> 2) & 0x3fff_ffff) as usize;
                let data = std::slice::from_raw_parts(p.add(VARHDRSZ), size - VARHDRSZ);
                if b0 & 0x03 == 0x02 {
                    // VARATT_IS_COMPRESSED
                    let tcinfo = u32::from_ne_bytes(*(p.add(4) as *const [u8; 4]));
                    VarlenaView {
                        data,
                        rawsize: ((tcinfo & VARLENA_EXTSIZE_MASK) as usize + VARHDRSZ) as i32,
                        extinfo: (size - VARHDRSZ) as u32
                            | ((tcinfo >> VARLENA_EXTSIZE_BITS) << VARLENA_EXTSIZE_BITS),
                    }
                } else {
                    VarlenaView {
                        data,
                        rawsize: size as i32,
                        extinfo: (size - VARHDRSZ) as u32,
                    }
                }
            }
        }
    }
}

/// The palloc'd on-disk toast pointer (`VARTAG_ONDISK`) for a saved datum.
pub fn toast_pointer_datum(rawsize: i32, extinfo: u32, valueid: Oid, toastrelid: Oid) -> Datum {
    let pointer = pg_sys::varatt_external {
        va_rawsize: rawsize,
        va_extinfo: extinfo,
        va_valueid: valueid,
        va_toastrelid: toastrelid,
    };
    // SAFETY: TOAST_POINTER_SIZE bytes: the 2-byte external header, then the struct.
    unsafe {
        let p = super::raw::palloc(TOAST_POINTER_SIZE) as *mut u8;
        *p = 0x01;
        *p.add(1) = VARTAG_ONDISK;
        std::ptr::copy_nonoverlapping(
            &pointer as *const pg_sys::varatt_external as *const u8,
            p.add(2),
            std::mem::size_of::<pg_sys::varatt_external>(),
        );
        Datum::from(p as *mut std::ffi::c_void)
    }
}

/// A chunk's varlena buffer (`chunk_data` of toast_save_datum): one
/// 4-byte header and up to TOAST_MAX_CHUNK_SIZE bytes.
#[repr(C, align(4))]
pub struct ChunkBuf([u8; TOAST_MAX_CHUNK_SIZE + VARHDRSZ]);

impl ChunkBuf {
    pub fn new() -> ChunkBuf {
        ChunkBuf([0; TOAST_MAX_CHUNK_SIZE + VARHDRSZ])
    }

    /// `SET_VARSIZE(&chunk_data, len + VARHDRSZ); memcpy(VARDATA(&chunk_data), data, len)`,
    /// and the Datum pointing at the buffer.
    pub fn fill(&mut self, data: &[u8]) -> Datum {
        assert!(data.len() <= TOAST_MAX_CHUNK_SIZE);
        let size = (data.len() + VARHDRSZ) as u32;
        self.0[..VARHDRSZ].copy_from_slice(&(size << 2).to_ne_bytes());
        self.0[VARHDRSZ..VARHDRSZ + data.len()].copy_from_slice(data);
        Datum::from(self.0.as_mut_ptr() as *mut std::ffi::c_void)
    }
}

impl Default for ChunkBuf {
    fn default() -> Self {
        Self::new()
    }
}
