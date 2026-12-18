//! Memory contexts: creating, switching (restored on drop), resetting.

use std::ffi::CStr;
use std::ptr::NonNull;

use pgrx::pg_sys;
use ppbl_ring::blocks::Cutter;

/// A memory context PostgreSQL owns; copying the handle does not copy the context.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Context(pg_sys::MemoryContext);

/// `maintenance_work_mem`, in bytes.
pub fn maintenance_work_mem_bytes() -> usize {
    // SAFETY: a GUC global, in kilobytes.
    unsafe { pg_sys::maintenance_work_mem as usize * 1024 }
}

/// The previous context, switched back to on drop.
pub struct Switched(pg_sys::MemoryContext);

impl Context {
    pub fn current() -> Context {
        // SAFETY: a global the backend always has set.
        Context(unsafe { pg_sys::CurrentMemoryContext })
    }

    pub fn top_transaction() -> Context {
        // SAFETY: a global, valid inside a transaction (where every caller runs).
        Context(unsafe { pg_sys::TopTransactionContext })
    }

    /// `AllocSetContextCreate(parent, name, ALLOCSET_DEFAULT_SIZES)`.
    pub fn create(parent: Context, name: &'static CStr) -> Context {
        Context::create_keeping(parent, name, 0)
    }

    /// `AllocSetContextCreate(parent, name, keep, ALLOCSET_DEFAULT_INITSIZE,
    /// ALLOCSET_DEFAULT_MAXSIZE)`: the first `keep` bytes are the context's
    /// keeper block, which a reset does not free (nor page-fault in again).
    pub fn create_keeping(parent: Context, name: &'static CStr, keep: usize) -> Context {
        // SAFETY: `parent` is a live context; `name` lives as long as the
        // process (PostgreSQL keeps the pointer).
        Context(unsafe {
            pg_sys::AllocSetContextCreateInternal(
                parent.0,
                name.as_ptr(),
                keep,
                8 * 1024,
                8 * 1024 * 1024,
            )
        })
    }

    /// `BumpContextCreate(parent, name, 0, 8 KiB, 8 MiB)`: allocation without
    /// headers or pfree, for tuples that go away together at a reset.
    pub fn create_bump(parent: Context, name: &'static CStr) -> Context {
        // SAFETY: as create_keeping.
        Context(unsafe {
            pg_sys::BumpContextCreate(parent.0, name.as_ptr(), 0, 8 * 1024, 8 * 1024 * 1024)
        })
    }

    pub fn raw(self) -> pg_sys::MemoryContext {
        self.0
    }

    /// `bytes` copied into the context; the copy lives until the context is reset.
    pub fn copy_bytes(&self, bytes: &[u8]) -> &'static [u8] {
        // SAFETY: a live context; the allocation holds `bytes.len()` bytes,
        // filled before the slice is made.
        unsafe {
            let p = pg_sys::MemoryContextAlloc(self.0, bytes.len()) as *mut u8;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            std::slice::from_raw_parts(p, bytes.len())
        }
    }

    /// `len` zeroed bytes in the context, for the caller to fill; they live
    /// until the context is reset.
    pub fn alloc_zeroed(&self, len: usize) -> &'static mut [u8] {
        // SAFETY: a live context; the allocation holds `len` bytes, all zero.
        unsafe {
            let p = pg_sys::MemoryContextAllocZero(self.0, len) as *mut u8;
            std::slice::from_raw_parts_mut(p, len)
        }
    }

    /// Make this the current context until the returned guard drops.
    #[must_use]
    pub fn switch_to(self) -> Switched {
        // SAFETY: a live context.
        Switched(unsafe { pg_sys::MemoryContextSwitchTo(self.0) })
    }

    /// Free everything allocated in the context, keeping the context.
    pub fn reset(&self) {
        // SAFETY: a live context.
        unsafe { super::raw::MemoryContextReset(self.0) }
    }

    /// Delete the context and everything in it.
    pub fn delete(self) {
        // SAFETY: a live context the caller gives up.
        unsafe { pg_sys::MemoryContextDelete(self.0) }
    }
}

/// Small allocations cut in Rust from blocks of a context, one call into
/// the context per 64 KiB.  `reset` drops them but keeps the blocks for the
/// next ones, already in memory; the blocks live until `free`, or until the
/// context is reset or deleted, which ends these `Blocks` too.
pub struct Blocks {
    cx: Context,
    /// every block taken, in the order they are cut from
    blocks: Vec<(NonNull<u8>, usize)>,
    /// the block to cut from after the current one
    next: usize,
    cutter: Cutter<'static>,
}

impl Blocks {
    pub fn new(cx: Context) -> Blocks {
        Blocks {
            cx,
            blocks: Vec::new(),
            next: 0,
            cutter: Cutter::default(),
        }
    }

    pub fn write(&mut self, bound: usize, write: impl FnOnce(&mut [u8]) -> usize) -> &'static [u8] {
        let Blocks {
            cx,
            blocks,
            next,
            cutter,
        } = self;
        let source = |n: usize| {
            // the next kept block, or a new one in its place when it is short
            if blocks.get(*next).is_none_or(|&(_, len)| len < n) {
                let b = cx.alloc_zeroed(n);
                blocks.insert(*next, (NonNull::new(b.as_mut_ptr()).expect("palloc"), n));
            }
            let (p, len) = blocks[*next];
            *next += 1;
            // SAFETY: a block of the live context, `len` bytes; what was cut
            // from it before the last `reset` is no longer read.
            unsafe { std::slice::from_raw_parts_mut(p.as_ptr(), len) }
        };
        cutter.cut(bound, 64 * 1024, source, write)
    }

    /// As `Context::copy_bytes`.
    pub fn copy_bytes(&mut self, bytes: &[u8]) -> &'static [u8] {
        self.write(bytes.len(), |out| {
            out.copy_from_slice(bytes);
            bytes.len()
        })
    }

    /// Drop what was cut, keeping the blocks.
    pub fn reset(&mut self) {
        self.cutter.clear();
        self.next = 0;
    }

    /// Give the blocks back to the context.
    pub fn free(self) {
        for (p, _) in self.blocks {
            // SAFETY: a block palloc'd in the live context, freed once.
            unsafe { pg_sys::pfree(p.as_ptr().cast()) }
        }
    }
}

impl Drop for Switched {
    fn drop(&mut self) {
        // SAFETY: the context that was current when the guard was made.
        unsafe { pg_sys::MemoryContextSwitchTo(self.0) };
    }
}
