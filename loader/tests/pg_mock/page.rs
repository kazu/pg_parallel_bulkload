//! bufpage.c's functions on heap pages, and readers of a written page for the
//! tests.

use std::ffi::c_int;

use pgrx::pg_sys;

const HEADER: usize = std::mem::offset_of!(pg_sys::PageHeaderData, pd_linp);
const ITEM_ID: usize = size_of::<pg_sys::ItemIdData>();

fn maxalign(n: usize) -> usize {
    n.next_multiple_of(8)
}

/// The page header of `page`.
pub fn header(page: &[u8]) -> pg_sys::PageHeaderData {
    // SAFETY: a page begins with its header.
    unsafe { std::ptr::read_unaligned(page.as_ptr().cast()) }
}

/// The line pointer `i` of `page`: (offset, flags, length).
fn item_id(page: &[u8], i: usize) -> (usize, u32, usize) {
    let at = HEADER + i * ITEM_ID;
    let v = u32::from_ne_bytes(page[at..at + 4].try_into().unwrap());
    ((v & 0x7fff) as usize, (v >> 15) & 3, (v >> 17) as usize)
}

/// The data of the normal tuples of a heap page, each after its t_hoff.
pub fn tuple_data(page: &[u8]) -> Vec<&[u8]> {
    let n = (header(page).pd_lower as usize - HEADER) / ITEM_ID;
    let hoff = std::mem::offset_of!(pg_sys::HeapTupleHeaderData, t_hoff);
    (0..n)
        .map(|i| item_id(page, i))
        .filter(|&(_, flags, _)| flags == pg_sys::LP_NORMAL)
        .map(|(off, _, len)| &page[off + page[off + hoff] as usize..off + len])
        .collect()
}

/// The headers of the normal tuples of a heap page.
pub fn tuples(page: &[u8]) -> Vec<pg_sys::HeapTupleHeaderData> {
    let n = (header(page).pd_lower as usize - HEADER) / ITEM_ID;
    (0..n)
        .map(|i| item_id(page, i))
        .filter(|&(_, flags, _)| flags == pg_sys::LP_NORMAL)
        // SAFETY: a normal line pointer points at a tuple header.
        .map(|(off, _, _)| unsafe { std::ptr::read_unaligned(page[off..].as_ptr().cast()) })
        .collect()
}

#[no_mangle]
pub unsafe extern "C-unwind" fn PageInit(
    page: pg_sys::Page,
    page_size: usize,
    special_size: usize,
) {
    let special = maxalign(special_size);
    // SAFETY: a page of `page_size` bytes.
    unsafe {
        std::ptr::write_bytes(page.cast::<u8>(), 0, page_size);
        let h = page.cast::<pg_sys::PageHeaderData>();
        (*h).pd_lower = HEADER as u16;
        (*h).pd_upper = (page_size - special) as u16;
        (*h).pd_special = (page_size - special) as u16;
        (*h).pd_pagesize_version = page_size as u16 | pg_sys::PG_PAGE_LAYOUT_VERSION as u16;
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn PageGetFreeSpace(page: pg_sys::Page) -> usize {
    // SAFETY: an initialised page.
    let h = unsafe { &*page.cast::<pg_sys::PageHeaderData>() };
    (h.pd_upper as usize - h.pd_lower as usize).saturating_sub(ITEM_ID)
}

/// PageAddItemExtended for a new line pointer: at the end (the heap pages'
/// form), or at `offset_number`, moving the line pointers from there up
/// (a B-tree page's); with PAI_OVERWRITE, into that line pointer when it
/// is there and unused (a B-tree page's high key).
#[no_mangle]
pub unsafe extern "C-unwind" fn PageAddItemExtended(
    page: pg_sys::Page,
    item: *const std::ffi::c_void,
    size: usize,
    offset_number: pg_sys::OffsetNumber,
    flags: c_int,
) -> pg_sys::OffsetNumber {
    // SAFETY: an initialised page; `item` holds `size` bytes.
    unsafe {
        let h = page.cast::<pg_sys::PageHeaderData>();
        let n = ((*h).pd_lower as usize - HEADER) / ITEM_ID;
        let at = if offset_number == pg_sys::InvalidOffsetNumber {
            n + 1
        } else {
            offset_number as usize
        };
        if at > n + 1 {
            return pg_sys::InvalidOffsetNumber;
        }
        let overwrite = flags & pg_sys::PAI_OVERWRITE as c_int != 0 && at <= n;
        if overwrite && line_pointer(page, at).read_unaligned() != 0 {
            return pg_sys::InvalidOffsetNumber;
        }
        let lower = (*h).pd_lower as usize + if overwrite { 0 } else { ITEM_ID };
        let aligned = maxalign(size);
        if lower > (*h).pd_upper as usize || (*h).pd_upper as usize - aligned < lower {
            return pg_sys::InvalidOffsetNumber;
        }
        let upper = (*h).pd_upper as usize - aligned;
        let ids = page.cast::<u8>().add(HEADER);
        if !overwrite {
            std::ptr::copy(
                ids.add((at - 1) * ITEM_ID),
                ids.add(at * ITEM_ID),
                (n + 1 - at) * ITEM_ID,
            );
        }
        std::ptr::copy_nonoverlapping(item.cast::<u8>(), page.cast::<u8>().add(upper), size);
        let id = (upper as u32) | (pg_sys::LP_NORMAL << 15) | ((size as u32) << 17);
        std::ptr::write_unaligned(ids.add((at - 1) * ITEM_ID).cast::<u32>(), id);
        (*h).pd_lower = lower as u16;
        (*h).pd_upper = upper as u16;
        at as pg_sys::OffsetNumber
    }
}

/// The line pointer of offset `off` (lp_off, lp_flags, lp_len in 15, 2
/// and 15 bits), and its storage.
unsafe fn line_pointer(page: pg_sys::Page, off: usize) -> *mut u32 {
    // SAFETY: an initialised page with that line pointer.
    unsafe { page.cast::<u8>().add(HEADER + (off - 1) * ITEM_ID).cast() }
}

fn lp_off(id: u32) -> usize {
    (id & 0x7FFF) as usize
}

/// bufpage.c's PageIndexTupleDelete: the line pointers after `offnum`, and
/// the tuples before its tuple, close up the space.
#[no_mangle]
pub unsafe extern "C-unwind" fn PageIndexTupleDelete(
    page: pg_sys::Page,
    offnum: pg_sys::OffsetNumber,
) {
    // SAFETY: an initialised index page holding `offnum`.
    unsafe {
        let h = page.cast::<pg_sys::PageHeaderData>();
        let n = ((*h).pd_lower as usize - HEADER) / ITEM_ID;
        let off = offnum as usize;
        assert!(off >= 1 && off <= n, "invalid index offnum: {off}");
        let id = line_pointer(page, off).read_unaligned();
        let (offset, size) = (lp_off(id), maxalign((id >> 17) as usize));
        std::ptr::copy(
            line_pointer(page, off + 1).cast::<u8>(),
            line_pointer(page, off).cast::<u8>(),
            (n - off) * ITEM_ID,
        );
        let upper = (*h).pd_upper as usize;
        let base = page.cast::<u8>();
        std::ptr::copy(base.add(upper), base.add(upper + size), offset - upper);
        (*h).pd_upper += size as u16;
        (*h).pd_lower -= ITEM_ID as u16;
        for i in 1..n {
            let p = line_pointer(page, i);
            let id = p.read_unaligned();
            if lp_off(id) <= offset {
                p.write_unaligned(id + size as u32);
            }
        }
    }
}

/// bufpage.c's PageIndexTupleOverwrite: the tuple of `offnum` replaced in
/// place, the tuples before it moved by the change of size.
#[no_mangle]
pub unsafe extern "C-unwind" fn PageIndexTupleOverwrite(
    page: pg_sys::Page,
    offnum: pg_sys::OffsetNumber,
    newtup: *const std::ffi::c_void,
    newsize: usize,
) -> bool {
    // SAFETY: as PageIndexTupleDelete; `newtup` holds `newsize` bytes.
    unsafe {
        let h = page.cast::<pg_sys::PageHeaderData>();
        let n = ((*h).pd_lower as usize - HEADER) / ITEM_ID;
        let off = offnum as usize;
        assert!(off >= 1 && off <= n, "invalid index offnum: {off}");
        let tid = line_pointer(page, off);
        let id = tid.read_unaligned();
        let offset = lp_off(id);
        let oldsize = maxalign((id >> 17) as usize);
        let aligned = maxalign(newsize);
        let upper = (*h).pd_upper as usize;
        if aligned > oldsize + (upper - (*h).pd_lower as usize) {
            return false;
        }
        let diff = oldsize as isize - aligned as isize;
        if diff != 0 {
            let base = page.cast::<u8>();
            std::ptr::copy(
                base.add(upper),
                base.offset(upper as isize + diff),
                offset - upper,
            );
            (*h).pd_upper = (upper as isize + diff) as u16;
            for i in 1..=n {
                let p = line_pointer(page, i);
                let id = p.read_unaligned();
                if lp_off(id) <= offset {
                    p.write_unaligned((id as i64 + diff as i64) as u32);
                }
            }
        }
        let new_off = (offset as isize + diff) as u32;
        let flags = tid.read_unaligned() & (0x3 << 15);
        tid.write_unaligned(new_off | flags | ((newsize as u32) << 17));
        std::ptr::copy_nonoverlapping(
            newtup.cast::<u8>(),
            page.cast::<u8>().add(new_off as usize),
            newsize,
        );
        true
    }
}
