//! Files through PostgreSQL's fd.c (which keeps the backend under its
//! descriptor limit) and the C stdio it hands out, and the file a thread
//! other than the backend's opens itself (`open_plain`).

use std::ffi::CStr;
use std::ptr::NonNull;

use pgrx::pg_sys;

/// `errno` of the last failed call.
pub fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// A file descriptor fd.c opened, or `open_plain` (one a thread holds while
/// it calls on it, not counted by fd.c).  Closed explicitly; never by drop.
#[derive(Clone, Copy)]
pub struct Fd(i32);

/// A descriptor opened outside fd.c, counted in its budget for the process
/// (fd.h's `AcquireExternalFD` and `ReserveExternalFD`) until dropped.
pub struct ExternalFd(());

impl ExternalFd {
    /// Counted when fd.c has room for one more, `None` when it has none.
    pub fn acquire() -> Option<ExternalFd> {
        // SAFETY: a counter of fd.c's; it raises nothing.
        unsafe { pg_sys::AcquireExternalFD() }.then(|| ExternalFd(()))
    }

    /// Counted whether or not fd.c has room (it closes its own files first).
    pub fn reserve() -> ExternalFd {
        // SAFETY: as `acquire`.
        unsafe { pg_sys::ReserveExternalFD() };
        ExternalFd(())
    }
}

impl Drop for ExternalFd {
    fn drop(&mut self) {
        // SAFETY: one `acquire` or `reserve` counted it.
        unsafe { pg_sys::ReleaseExternalFD() };
    }
}

/// `unlink(2)`; `Err(errno)` when it fails.
pub fn unlink(name: &CStr) -> Result<(), i32> {
    // SAFETY: a NUL-terminated path.
    if unsafe { libc::unlink(name.as_ptr()) } < 0 {
        Err(last_errno())
    } else {
        Ok(())
    }
}

/// Whether `pg_fsync` syncs at all (the `fsync` setting, `enableFsync`).
pub fn fsync_enabled() -> bool {
    // SAFETY: a bool PostgreSQL sets from the configuration, read by value
    // on the backend's thread.
    unsafe { pg_sys::enableFsync }
}

/// `BasicOpenFilePerm(name, flags, mode)`: `Err(errno)` on failure.
pub fn basic_open_perm(name: &CStr, flags: i32, mode: u32) -> Result<Fd, i32> {
    // SAFETY: a NUL-terminated name.
    let fd = unsafe { pg_sys::BasicOpenFilePerm(name.as_ptr(), flags, mode) };
    if fd < 0 {
        Err(last_errno())
    } else {
        Ok(Fd(fd))
    }
}

/// `open(2)`, for a thread other than the backend's, which must not call
/// fd.c (`basic_open_perm`).
pub fn open_plain(name: &CStr, flags: i32) -> Result<Fd, i32> {
    // SAFETY: a NUL-terminated name.
    let fd = unsafe { libc::open(name.as_ptr(), flags) };
    if fd < 0 {
        Err(last_errno())
    } else {
        Ok(Fd(fd))
    }
}

/// `OpenTransientFile(name, flags)`: closed by the transaction if not by `close_transient`.
pub fn open_transient(name: &CStr, flags: i32) -> Result<Fd, i32> {
    // SAFETY: a NUL-terminated name.
    let fd = unsafe { pg_sys::OpenTransientFile(name.as_ptr(), flags) };
    if fd < 0 {
        Err(last_errno())
    } else {
        Ok(Fd(fd))
    }
}

/// `CloseTransientFile`.
pub fn close_transient(fd: Fd) {
    // SAFETY: a descriptor open_transient returned.
    unsafe { pg_sys::CloseTransientFile(fd.0) };
}

/// `CloseTransientFile` with its close error returned to the caller.
pub fn close_transient_checked(fd: Fd) -> Result<(), i32> {
    // SAFETY: a descriptor open_transient returned.
    if unsafe { pg_sys::CloseTransientFile(fd.0) } == 0 {
        Ok(())
    } else {
        Err(last_errno())
    }
}

impl Fd {
    /// A POSIX whole-file record lock, including remote NFS access.
    pub fn lock_exclusive(self) -> Result<(), i32> {
        let mut lock = libc::flock {
            l_type: libc::F_WRLCK as i16,
            l_whence: libc::SEEK_SET as i16,
            l_start: 0,
            l_len: 0,
            l_pid: 0,
        };
        // SAFETY: a live descriptor and a writable lock description.
        if unsafe { libc::fcntl(self.0, libc::F_SETLKW, &mut lock) } == 0 {
            Ok(())
        } else {
            Err(last_errno())
        }
    }

    /// Release the POSIX whole-file record lock.
    pub fn unlock(self) -> Result<(), i32> {
        let mut lock = libc::flock {
            l_type: libc::F_UNLCK as i16,
            l_whence: libc::SEEK_SET as i16,
            l_start: 0,
            l_len: 0,
            l_pid: 0,
        };
        // SAFETY: a live descriptor and a writable lock description.
        if unsafe { libc::fcntl(self.0, libc::F_SETLK, &mut lock) } == 0 {
            Ok(())
        } else {
            Err(last_errno())
        }
    }

    /// `lseek(fd, 0, SEEK_END)`, including the error for nonseekable files.
    pub fn seek_end(self) -> Result<(), i32> {
        // SAFETY: a live descriptor.
        if unsafe { libc::lseek(self.0, 0, libc::SEEK_END) } >= 0 {
            Ok(())
        } else {
            Err(last_errno())
        }
    }

    /// `pwrite` until the whole buffer is written.
    pub fn pwrite_all(self, mut buf: &[u8], mut offset: u64) -> Result<(), i32> {
        while !buf.is_empty() {
            // SAFETY: `buf` is readable for its length.
            let n = unsafe {
                libc::pwrite(
                    self.0,
                    buf.as_ptr().cast(),
                    buf.len(),
                    offset as libc::off_t,
                )
            };
            if n < 0 {
                return Err(last_errno());
            }
            buf = &buf[n as usize..];
            offset += n as u64;
        }
        Ok(())
    }

    /// `write` of the whole buffer in one call, preserving the older caller's
    /// errno even when a short positive write leaves it unchanged.
    pub fn write_once(self, buf: &[u8]) -> Result<(), i32> {
        // SAFETY: `buf` is readable for its length.
        let n = unsafe { libc::write(self.0, buf.as_ptr().cast(), buf.len()) };
        if n == buf.len() as isize {
            Ok(())
        } else {
            Err(last_errno())
        }
    }

    /// One-call write for new sinks: a short positive write has no errno, so
    /// report EIO instead of the previous syscall's stale errno.
    pub fn write_once_eio(self, buf: &[u8]) -> Result<(), i32> {
        // SAFETY: `buf` is readable for its length.
        let n = unsafe { libc::write(self.0, buf.as_ptr().cast(), buf.len()) };
        if n == buf.len() as isize {
            Ok(())
        } else if n >= 0 {
            Err(libc::EIO)
        } else {
            Err(last_errno())
        }
    }

    /// `pwrite` of exactly `buf.len()` bytes in one call, as the C code checks it.
    pub fn pwrite_once(self, buf: &[u8], offset: u64) -> Result<(), i32> {
        // SAFETY: `buf` is readable for its length.
        let n = unsafe {
            libc::pwrite(
                self.0,
                buf.as_ptr().cast(),
                buf.len(),
                offset as libc::off_t,
            )
        };
        if n == buf.len() as isize {
            Ok(())
        } else {
            Err(last_errno())
        }
    }

    /// `pread` of exactly `buf.len()` bytes in one call, as the C code checks it.
    pub fn pread_once(self, buf: &mut [u8], offset: u64) -> Result<(), i32> {
        // SAFETY: `buf` is writable for its length.
        let n = unsafe {
            libc::pread(
                self.0,
                buf.as_mut_ptr().cast(),
                buf.len(),
                offset as libc::off_t,
            )
        };
        if n == buf.len() as isize {
            Ok(())
        } else {
            Err(last_errno())
        }
    }

    /// `pg_flush_data`'s `sync_file_range(SYNC_FILE_RANGE_WRITE)`: start
    /// writing `nbytes` at `offset` back to the device, without waiting.
    pub fn flush_range(self, offset: u64, nbytes: u64) -> Result<(), i32> {
        // SAFETY: an open descriptor.
        if unsafe {
            libc::sync_file_range(
                self.0,
                offset as libc::off64_t,
                nbytes as libc::off64_t,
                libc::SYNC_FILE_RANGE_WRITE,
            )
        } == 0
        {
            Ok(())
        } else {
            Err(last_errno())
        }
    }

    /// `pg_fsync`.
    pub fn fsync(self) -> Result<(), i32> {
        // SAFETY: an open descriptor.
        if unsafe { pg_sys::pg_fsync(self.0) } == 0 {
            Ok(())
        } else {
            Err(last_errno())
        }
    }

    /// `fsync(2)` alone, for a thread other than the backend's: `pg_fsync`
    /// reads fd.c's settings, which only the backend's thread may.  The
    /// caller checks `fsync_enabled` first, as `pg_fsync` does.
    pub fn fsync_plain(&self) -> Result<(), i32> {
        // SAFETY: an open descriptor.
        if unsafe { libc::fsync(self.0) } == 0 {
            Ok(())
        } else {
            Err(last_errno())
        }
    }

    /// `close(2)`.
    pub fn close(self) -> Result<(), i32> {
        // SAFETY: an open descriptor the caller gives up.
        if unsafe { libc::close(self.0) } == 0 {
            Ok(())
        } else {
            Err(last_errno())
        }
    }
}

/// A `FILE *` from `AllocateFile`: closed by the transaction if not by `free`.
pub struct Stream(NonNull<libc::FILE>);

impl Stream {
    /// `AllocateFile(name, mode)`.
    pub fn allocate(name: &CStr, mode: &CStr) -> Result<Stream, i32> {
        // SAFETY: NUL-terminated strings.
        let fp = unsafe { pg_sys::AllocateFile(name.as_ptr(), mode.as_ptr()) };
        NonNull::new(fp as *mut libc::FILE)
            .map(Stream)
            .ok_or_else(last_errno)
    }

    /// `fwrite(buf, 1, len, fp) == len`.
    pub fn write_all(&self, buf: &[u8]) -> bool {
        // SAFETY: an open stream; `buf` is readable for its length.
        unsafe { libc::fwrite(buf.as_ptr().cast(), 1, buf.len(), self.0.as_ptr()) == buf.len() }
    }

    /// `fputc(c, fp) != EOF`.
    pub fn put_byte(&self, c: u8) -> bool {
        // SAFETY: an open stream.
        unsafe { libc::fputc(c as i32, self.0.as_ptr()) != libc::EOF }
    }

    /// `fflush(fp) == 0`.
    pub fn flush(&self) -> bool {
        // SAFETY: an open stream.
        unsafe { libc::fflush(self.0.as_ptr()) == 0 }
    }

    /// `FreeFile(fp)`: `Err(errno)` when the close failed.
    pub fn free(self) -> Result<(), i32> {
        // SAFETY: a stream AllocateFile returned, given up here.
        if unsafe { pg_sys::FreeFile(self.0.as_ptr() as *mut pg_sys::FILE) } == 0 {
            Ok(())
        } else {
            Err(last_errno())
        }
    }
}
