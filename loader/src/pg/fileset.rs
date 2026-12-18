//! Temporary files through fd.c, read and written at offsets: a process's
//! own (`OpenTemporaryFile`, gone with the transaction), or the named files
//! of a `SharedFileSet` in a DSM segment, which every process attached to
//! the segment can open and which go when the segment does.

use std::ffi::CStr;
use std::mem::size_of;
use std::ptr::NonNull;

use pgrx::pg_sys;

use super::dsm::Segment;
use crate::shm;

/// A `File` of fd.c.  Closed explicitly; never by drop.
#[derive(Clone, Copy)]
pub struct File(pg_sys::File);

impl File {
    /// `OpenTemporaryFile(false)`: a nameless file of this process, closed
    /// and deleted at the end of the transaction if not before.
    pub fn temporary() -> File {
        // SAFETY: plain call; it raises instead of returning a bad File.
        File(unsafe { pg_sys::OpenTemporaryFile(false) })
    }

    /// `FileWrite` of the whole buffer at `offset`; `Err(errno)` on failure.
    pub fn write_at(&self, buf: &[u8], offset: u64) -> Result<(), i32> {
        let mut done = 0usize;
        while done < buf.len() {
            let iov = pg_sys::iovec {
                iov_base: buf[done..].as_ptr() as *mut _,
                iov_len: buf.len() - done,
            };
            // SAFETY: one iovec over our buffer; the file is open.
            let n = unsafe {
                pg_sys::FileWriteV(
                    self.0,
                    &iov,
                    1,
                    (offset + done as u64) as i64,
                    pg_sys::WaitEventIO::WAIT_EVENT_BUFFILE_WRITE,
                )
            };
            if n <= 0 {
                return Err(super::fd::last_errno());
            }
            done += n as usize;
        }
        Ok(())
    }

    /// `FileRead` into the buffer at `offset`: the bytes read (fewer than the
    /// buffer at the end of the file); `Err(errno)` on failure.
    pub fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<usize, i32> {
        let mut done = 0usize;
        while done < buf.len() {
            let iov = pg_sys::iovec {
                iov_base: buf[done..].as_mut_ptr().cast(),
                iov_len: buf.len() - done,
            };
            // SAFETY: one iovec over our buffer; the file is open.
            let n = unsafe {
                pg_sys::FileReadV(
                    self.0,
                    &iov,
                    1,
                    (offset + done as u64) as i64,
                    pg_sys::WaitEventIO::WAIT_EVENT_BUFFILE_READ,
                )
            };
            if n < 0 {
                return Err(super::fd::last_errno());
            }
            if n == 0 {
                break;
            }
            done += n as usize;
        }
        Ok(done)
    }

    /// `FileClose`.
    pub fn close(self) {
        // SAFETY: an open file given up here.
        unsafe { pg_sys::FileClose(self.0) }
    }
}

/// A `SharedFileSet` living in a shared area.
#[derive(Clone, Copy)]
pub struct SharedFileSet(NonNull<pg_sys::SharedFileSet>);

impl SharedFileSet {
    /// Bytes of the area it needs (MAXALIGNed by the caller).
    pub const SIZE: usize = size_of::<pg_sys::SharedFileSet>();

    fn at(region: shm::Region) -> SharedFileSet {
        assert!(region.len() >= Self::SIZE);
        let p = region.bytes_mut().as_mut_ptr() as *mut pg_sys::SharedFileSet;
        assert!(p.is_aligned(), "a SharedFileSet area must be aligned");
        SharedFileSet(NonNull::new(p).expect("a shared area"))
    }

    /// The leader: `SharedFileSetInit` in the area, tied to `seg` (the files
    /// are deleted when the last process detaches).
    pub fn init(region: shm::Region, seg: &Segment) -> SharedFileSet {
        let s = Self::at(region);
        // SAFETY: an aligned area of SIZE bytes inside the segment.
        unsafe { pg_sys::SharedFileSetInit(s.0.as_ptr(), seg.raw()) };
        s
    }

    /// Another process: `SharedFileSetAttach`.
    pub fn attach(region: shm::Region, seg: &Segment) -> SharedFileSet {
        let s = Self::at(region);
        // SAFETY: an area the leader initialised inside the segment.
        unsafe { pg_sys::SharedFileSetAttach(s.0.as_ptr(), seg.raw()) };
        s
    }

    /// `FileSetCreate(name)`: a new file of the set, open for writing.
    pub fn create(&self, name: &CStr) -> File {
        // SAFETY: a live set and a NUL-terminated name; it raises on failure.
        File(unsafe { pg_sys::FileSetCreate(&mut (*self.0.as_ptr()).fs, name.as_ptr()) })
    }

    /// `FileSetOpen(name, O_RDONLY)`: a file another process created.
    pub fn open(&self, name: &CStr) -> File {
        // SAFETY: as `create`; a missing file raises.
        File(unsafe {
            pg_sys::FileSetOpen(&mut (*self.0.as_ptr()).fs, name.as_ptr(), libc::O_RDONLY)
        })
    }
}
