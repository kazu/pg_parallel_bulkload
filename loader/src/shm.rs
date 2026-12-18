//! Typed views of shared memory: the one place a byte range of a segment
//! becomes a `&T`.  Everything placed in shared memory is `#[repr(C)]`,
//! valid when zeroed, and written by one process only before an atomic
//! release that the other process acquires before reading.

use std::mem::{align_of, size_of};

/// A `#[repr(C)]` type whose all-zero bytes are a valid value and whose
/// fields the other process writes only as valid values (atomics, integers,
/// Oids, bools set from bools, byte arrays).  No pointers Rust must track.
///
/// # Safety
/// The implementor guarantees the above.
pub unsafe trait Pod: Sized {}

// SAFETY: repr(C), all-zero valid (IDLE), every field atomic.
unsafe impl Pod for ppbl_ring::exchange::Exchange {}

// SAFETY: repr(C), all-zero valid (nothing spent yet).
unsafe impl Pod for ppbl_ring::stage::IndexNs {}

fn check<T>(bytes: &[u8], n: usize) {
    assert!(
        bytes.len() >= n * size_of::<T>(),
        "{} bytes hold no {n} x {} ({} bytes)",
        bytes.len(),
        std::any::type_name::<T>(),
        size_of::<T>()
    );
    assert_eq!(
        bytes.as_ptr() as usize % align_of::<T>(),
        0,
        "{} is not aligned for {}",
        bytes.as_ptr() as usize,
        std::any::type_name::<T>()
    );
}

/// Zero the first `size_of::<T>()` bytes and view them as a `T`.
pub fn zeroed<T: Pod>(bytes: &mut [u8]) -> &mut T {
    &mut zeroed_slice::<T>(bytes, 1)[0]
}

/// Zero `n` consecutive `T`s and view them.
pub fn zeroed_slice<T: Pod>(bytes: &mut [u8], n: usize) -> &mut [T] {
    check::<T>(bytes, n);
    bytes[..n * size_of::<T>()].fill(0);
    // SAFETY: in bounds, aligned (check), and all-zero is valid for a Pod.
    unsafe { std::slice::from_raw_parts_mut(bytes.as_mut_ptr() as *mut T, n) }
}

/// View the first `size_of::<T>()` bytes as a `T` another process (or this
/// one, through `zeroed`) initialised.
pub fn view<T: Pod>(bytes: &[u8]) -> &T {
    &view_slice::<T>(bytes, 1)[0]
}

pub fn view_mut<T: Pod>(bytes: &mut [u8]) -> &mut T {
    &mut view_slice_mut::<T>(bytes, 1)[0]
}

pub fn view_slice<T: Pod>(bytes: &[u8], n: usize) -> &[T] {
    check::<T>(bytes, n);
    // SAFETY: in bounds and aligned (check); the bytes hold valid `T`s by the Pod contract.
    unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const T, n) }
}

pub fn view_slice_mut<T: Pod>(bytes: &mut [u8], n: usize) -> &mut [T] {
    check::<T>(bytes, n);
    // SAFETY: as `view_slice`, through the unique reference.
    unsafe { std::slice::from_raw_parts_mut(bytes.as_mut_ptr() as *mut T, n) }
}

/// A region of memory shared with other processes (a segment, or the local
/// buffer of a one-process load), held by address so that every view of it
/// is made fresh from the pointer: nothing a reference would let the
/// compiler assume about the bytes outlives one view.  Reads of what another
/// process wrote follow an atomic acquire; writes precede an atomic release
/// that hands the range over (the exchange protocol), so a `bytes_mut` view
/// is exclusive while it is used.
#[derive(Clone, Copy)]
pub struct Region {
    base: *mut u8,
    len: usize,
}

impl Region {
    pub fn from_slice(bytes: &mut [u8]) -> Region {
        Region {
            base: bytes.as_mut_ptr(),
            len: bytes.len(),
        }
    }

    /// `len` bytes at `base`, mapped for the life of the load.
    pub fn from_raw(base: *mut u8, len: usize) -> Region {
        Region { base, len }
    }

    pub fn len(self) -> usize {
        self.len
    }

    pub fn is_empty(self) -> bool {
        self.len == 0
    }

    /// The sub-region `[start, start + len)`.
    pub fn sub(self, start: usize, len: usize) -> Region {
        assert!(start + len <= self.len, "{start}+{len} beyond {}", self.len);
        // SAFETY: in bounds of the region.
        Region {
            base: unsafe { self.base.add(start) },
            len,
        }
    }

    /// The bytes, to read: valid as long as the region is mapped (the load).
    pub fn bytes<'a>(self) -> &'a [u8] {
        // SAFETY: a mapped region of `len` bytes; the lifetime is the caller's
        // responsibility, as described on the type.
        unsafe { std::slice::from_raw_parts(self.base, self.len) }
    }

    /// The bytes, to write: exclusive by the protocol described on the type.
    pub fn bytes_mut<'a>(self) -> &'a mut [u8] {
        // SAFETY: as `bytes`, with the exclusivity the protocol gives.
        unsafe { std::slice::from_raw_parts_mut(self.base, self.len) }
    }
}

pub fn view_slice_bytes<T: Pod, const N: usize>(values: &[T]) -> &[[u8; N]] {
    assert_eq!(size_of::<T>(), N);
    // SAFETY: a Pod of exactly N bytes has the layout of its byte array.
    unsafe { std::slice::from_raw_parts(values.as_ptr() as *const [u8; N], values.len()) }
}

/// `view_slice_bytes`, writable: a Pod's bytes are all valid for it.
pub fn view_slice_bytes_mut<T: Pod, const N: usize>(values: &mut [T]) -> &mut [[u8; N]] {
    assert_eq!(size_of::<T>(), N);
    // SAFETY: as view_slice_bytes; any bytes make a valid Pod.
    unsafe { std::slice::from_raw_parts_mut(values.as_mut_ptr() as *mut [u8; N], values.len()) }
}

// SAFETY: a plain integer: any bytes are valid, no padding.

unsafe impl Pod for u64 {}

// SAFETY: plain integer lengths and handles; every bit pattern is valid.
unsafe impl Pod for u32 {}

// SAFETY: integer offsets, written before publishing the containing input slot.
unsafe impl Pod for usize {}

/// A mapping handed to a producer thread. The owner must join that thread
/// before unmapping; slot ownership must exclude simultaneous byte access.
pub struct ThreadRegion(Region);

impl ThreadRegion {
    pub fn new(region: Region) -> Self {
        Self(region)
    }
    pub fn region(&self) -> Region {
        self.0
    }
}

// SAFETY: moving the address does not access memory. Input's slot protocol
// synchronizes access, and its Producers owner joins before detaching the DSM.
unsafe impl Send for ThreadRegion {}
