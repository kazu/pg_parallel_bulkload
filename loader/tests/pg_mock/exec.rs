//! The executor's and the memory contexts' objects a load makes for a table:
//! an EState, a ResultRelInfo with the table's indexes open, slots and
//! expression contexts, and memory contexts that are only names (memory.rs
//! allocates from the C library).  pg_prng.c's generator as PostgreSQL has it.

use std::ffi::{c_char, c_int, c_void};

use pgrx::pg_sys;

fn zeroed<T>() -> *mut T {
    // SAFETY: plain call; all-zero is valid for the node types here.
    unsafe { libc::calloc(1, size_of::<T>()).cast() }
}

fn context(name: *const c_char, parent: pg_sys::MemoryContext) -> pg_sys::MemoryContext {
    let cx = zeroed::<pg_sys::MemoryContextData>();
    // SAFETY: a new context node.
    unsafe {
        (*cx).type_ = pg_sys::NodeTag::T_AllocSetContext;
        (*cx).name = name;
        (*cx).parent = parent;
        (*cx).isReset = true;
    }
    cx
}

#[no_mangle]
pub extern "C-unwind" fn AllocSetContextCreateInternal(
    parent: pg_sys::MemoryContext,
    name: *const c_char,
    _min_context_size: usize,
    _init_block_size: usize,
    _max_block_size: usize,
) -> pg_sys::MemoryContext {
    context(name, parent)
}

#[no_mangle]
pub extern "C-unwind" fn BumpContextCreate(
    parent: pg_sys::MemoryContext,
    name: *const c_char,
    _min_context_size: usize,
    _init_block_size: usize,
    _max_block_size: usize,
) -> pg_sys::MemoryContext {
    context(name, parent)
}

#[no_mangle]
pub extern "C-unwind" fn MemoryContextReset(_context: pg_sys::MemoryContext) {}

#[no_mangle]
pub extern "C-unwind" fn MemoryContextDelete(_context: pg_sys::MemoryContext) {}

#[no_mangle]
pub extern "C-unwind" fn CreateExecutorState() -> *mut pg_sys::EState {
    let e = zeroed::<pg_sys::EState>();
    // SAFETY: a new EState.
    unsafe {
        (*e).type_ = pg_sys::NodeTag::T_EState;
        (*e).es_query_cxt = context(c"ExecutorState".as_ptr(), std::ptr::null_mut());
    }
    e
}

#[no_mangle]
pub extern "C-unwind" fn FreeExecutorState(_estate: *mut pg_sys::EState) {}

#[no_mangle]
pub extern "C-unwind" fn MakePerTupleExprContext(
    estate: *mut pg_sys::EState,
) -> *mut pg_sys::ExprContext {
    let cx = zeroed::<pg_sys::ExprContext>();
    // SAFETY: a new ExprContext of `estate`.
    unsafe {
        (*cx).type_ = pg_sys::NodeTag::T_ExprContext;
        (*cx).ecxt_estate = estate;
        (*cx).ecxt_per_tuple_memory = context(c"ExprContext".as_ptr(), std::ptr::null_mut());
        (*cx).ecxt_per_query_memory = (*estate).es_query_cxt;
        (*estate).es_per_tuple_exprcontext = cx;
    }
    cx
}

/// execIndexing.c: every index of the table's index list opened, with its
/// IndexInfo.
#[no_mangle]
pub unsafe extern "C-unwind" fn ExecOpenIndices(
    relinfo: *mut pg_sys::ResultRelInfo,
    _speculative: bool,
) {
    // SAFETY: a ResultRelInfo; the index list is an OID List or NIL.
    unsafe {
        let list = super::rel::RelationGetIndexList((*relinfo).ri_RelationDesc);
        let n = if list.is_null() { 0 } else { (*list).length };
        (*relinfo).ri_NumIndices = n;
        (*relinfo).ri_IndexRelationDescs = std::ptr::null_mut();
        (*relinfo).ri_IndexRelationInfo = std::ptr::null_mut();
        if n == 0 {
            return;
        }
        let descs =
            libc::calloc(n as usize, size_of::<pg_sys::Relation>()).cast::<pg_sys::Relation>();
        let infos = libc::calloc(n as usize, size_of::<*mut pg_sys::IndexInfo>())
            .cast::<*mut pg_sys::IndexInfo>();
        for i in 0..n as usize {
            let oid = (*(*list).elements.add(i)).oid_value;
            let index = super::index::index_open(oid, pg_sys::RowExclusiveLock as c_int);
            *descs.add(i) = index;
            *infos.add(i) = super::index::BuildIndexInfo(index);
        }
        (*relinfo).ri_IndexRelationDescs = descs;
        (*relinfo).ri_IndexRelationInfo = infos;
    }
}

#[no_mangle]
pub extern "C-unwind" fn ExecCloseIndices(_relinfo: *mut pg_sys::ResultRelInfo) {}

#[no_mangle]
pub unsafe extern "C-unwind" fn lappend(
    list: *mut pg_sys::List,
    datum: *mut c_void,
) -> *mut pg_sys::List {
    let mut items = Vec::new();
    if !list.is_null() {
        // SAFETY: a pointer List.
        unsafe {
            for i in 0..(*list).length as usize {
                items.push((*(*list).elements.add(i)).ptr_value);
            }
        }
    }
    items.push(datum);
    super::call::list(items)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn MakeSingleTupleTableSlot(
    desc: pg_sys::TupleDesc,
    ops: *const pg_sys::TupleTableSlotOps,
) -> *mut pg_sys::TupleTableSlot {
    let slot = zeroed::<pg_sys::HeapTupleTableSlot>().cast::<pg_sys::TupleTableSlot>();
    // SAFETY: a new slot over `desc`.
    unsafe {
        let n = (*desc).natts.max(1) as usize;
        (*slot).type_ = pg_sys::NodeTag::T_TupleTableSlot;
        (*slot).tts_flags = pg_sys::TTS_FLAG_EMPTY as u16 | pg_sys::TTS_FLAG_FIXED as u16;
        (*slot).tts_ops = ops;
        (*slot).tts_tupleDescriptor = desc;
        (*slot).tts_values = libc::calloc(n, size_of::<pg_sys::Datum>()).cast();
        (*slot).tts_isnull = libc::calloc(n, size_of::<bool>()).cast();
    }
    slot
}

#[no_mangle]
pub unsafe extern "C-unwind" fn ExecStoreHeapTuple(
    tuple: pg_sys::HeapTuple,
    slot: *mut pg_sys::TupleTableSlot,
    _should_free: bool,
) -> *mut pg_sys::TupleTableSlot {
    // SAFETY: a heap slot of MakeSingleTupleTableSlot.
    unsafe {
        let h = slot.cast::<pg_sys::HeapTupleTableSlot>();
        (*h).tuple = tuple;
        (*h).off = 0;
        (*slot).tts_flags &= !(pg_sys::TTS_FLAG_EMPTY as u16);
        (*slot).tts_nvalid = 0;
        (*slot).tts_tid = (*tuple).t_self;
    }
    slot
}

/// execTuples.c's slot_getsomeattrs_int of a heap slot: its tuple deformed
/// into the slot's values, every attribute at once.
#[no_mangle]
pub unsafe extern "C-unwind" fn slot_getsomeattrs_int(
    slot: *mut pg_sys::TupleTableSlot,
    _attnum: c_int,
) {
    // SAFETY: a heap slot of MakeSingleTupleTableSlot holding a tuple.
    unsafe {
        let desc = (*slot).tts_tupleDescriptor;
        super::tuple::heap_deform_tuple(
            (*slot.cast::<pg_sys::HeapTupleTableSlot>()).tuple,
            desc,
            (*slot).tts_values,
            (*slot).tts_isnull,
        );
        (*slot).tts_nvalid = (*desc).natts as pg_sys::AttrNumber;
    }
}

#[no_mangle]
pub extern "C-unwind" fn ExecDropSingleTupleTableSlot(_slot: *mut pg_sys::TupleTableSlot) {}

fn rotl(x: u64, k: u32) -> u64 {
    x.rotate_left(k)
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E3779B97F4A7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^ (z >> 31)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pg_prng_seed(state: *mut pg_sys::pg_prng_state, seed: u64) {
    let mut s = seed;
    // SAFETY: a state to fill.
    unsafe {
        (*state).s0 = splitmix64(&mut s);
        (*state).s1 = splitmix64(&mut s);
    }
}

unsafe fn xoroshiro128ss(state: *mut pg_sys::pg_prng_state) -> u64 {
    // SAFETY: a seeded state.
    unsafe {
        let s0 = (*state).s0;
        let mut s1 = (*state).s1;
        let result = rotl(s0.wrapping_mul(5), 7).wrapping_mul(9);
        s1 ^= s0;
        (*state).s0 = rotl(s0, 24) ^ s1 ^ (s1 << 16);
        (*state).s1 = rotl(s1, 37);
        result
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pg_prng_uint64_range(
    state: *mut pg_sys::pg_prng_state,
    rmin: u64,
    rmax: u64,
) -> u64 {
    if rmax <= rmin {
        return rmin;
    }
    let range = rmax - rmin;
    let rshift = 63 - (range | 1).leading_zeros() as c_int;
    let mask = if rshift >= 63 {
        u64::MAX
    } else {
        (2u64 << rshift) - 1
    };
    loop {
        // SAFETY: a seeded state.
        let val = unsafe { xoroshiro128ss(state) } & mask;
        if val <= range {
            return rmin + val;
        }
    }
}
