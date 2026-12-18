//! Bounded PostgreSQL diagnostic queues for the load workers.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::{self, NonNull};

use pgrx::pg_sys;

use crate::pg::dsm::Segment;
use crate::pg::pgtry::Caught;
use crate::shm::Region;

unsafe extern "C-unwind" {
    fn pq_redirect_to_shm_mq(seg: *mut pg_sys::dsm_segment, mqh: *mut pg_sys::shm_mq_handle);
    fn pq_parse_errornotice(msg: *mut pg_sys::StringInfoData, edata: *mut pg_sys::ErrorData);
}

pub const QUEUE_BYTES: usize = 16 * 1024;

thread_local! {
    static ERROR_EMITTED: Cell<bool> = const { Cell::new(false) };
}

pub fn estimate(workers: usize) -> usize {
    workers
        .checked_mul(QUEUE_BYTES)
        .expect("diagnostic queue size")
}

fn queue_at(region: Region, worker: usize) -> *mut pg_sys::shm_mq {
    let start = estimate(worker);
    let bytes = region.sub(start, QUEUE_BYTES).bytes_mut();
    assert_eq!(bytes.as_ptr() as usize % 8, 0, "unaligned diagnostic queue");
    bytes.as_mut_ptr().cast()
}

pub struct DiagnosticQueues {
    handles: Vec<Option<NonNull<pg_sys::shm_mq_handle>>>,
}

impl DiagnosticQueues {
    pub fn create(region: Region, seg: &Segment, workers: usize) -> Self {
        assert!(region.bytes().len() >= estimate(workers));
        let mut handles = Vec::with_capacity(workers);
        for worker in 0..workers {
            // SAFETY: the disjoint aligned slot belongs to the live mapped DSM.
            let mq = unsafe { pg_sys::shm_mq_create(queue_at(region, worker).cast(), QUEUE_BYTES) };
            // SAFETY: this backend is each queue's sole receiver.
            unsafe { pg_sys::shm_mq_set_receiver(mq, pg_sys::MyProc) };
            let handle = unsafe { pg_sys::shm_mq_attach(mq, seg.raw(), ptr::null_mut()) };
            let handle = NonNull::new(handle).expect("shm_mq_attach returned NULL");
            handles.push(Some(handle));
        }
        Self { handles }
    }

    /// Whether PostgreSQL's diagnostic sender is waiting for queue space.
    pub fn sender_waiting(&self, worker: usize) -> bool {
        let handle = self.handles[worker].expect("diagnostic queue is attached");
        // SAFETY: the live queue's sender is a PGPROC in cluster shared memory.
        // Read its wait event once, as pg_stat_get_activity does.
        unsafe {
            let sender = pg_sys::shm_mq_get_sender(pg_sys::shm_mq_get_queue(handle.as_ptr()));
            !sender.is_null()
                && (&raw const (*sender).wait_event_info).read_volatile()
                    == pg_sys::WaitEventIPC::WAIT_EVENT_MESSAGE_QUEUE_PUT_MESSAGE
        }
    }

    /// Replay the next message from the worker whose input is being served.
    pub fn replay_one(&self, worker: usize) -> bool {
        let mut len = 0;
        let mut data: *mut c_void = ptr::null_mut();
        let handle = self.handles[worker].expect("diagnostic queue is attached");
        // SAFETY: this backend is the sole receiver; the bytes live until next receive.
        let result = unsafe { pg_sys::shm_mq_receive(handle.as_ptr(), &mut len, &mut data, true) };
        if result == pg_sys::shm_mq_result::SHM_MQ_WOULD_BLOCK
            || result == pg_sys::shm_mq_result::SHM_MQ_DETACHED
        {
            return false;
        }
        assert_eq!(result, pg_sys::shm_mq_result::SHM_MQ_SUCCESS);
        assert!(len > 1 && len <= i32::MAX as usize);
        let data = NonNull::new(data.cast::<u8>())
            .expect("received NULL diagnostic")
            .as_ptr();
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        assert!(
            bytes[0] == b'N' || bytes[0] == b'E',
            "unknown diagnostic message"
        );
        if bytes[0] == b'N' {
            // The worker already applied client_min_messages. Re-reporting on
            // this backend would duplicate the notice in the server log.
            if unsafe { pg_sys::whereToSendOutput == pg_sys::CommandDest::DestRemote } {
                let mut msg = pg_sys::StringInfoData {
                    data: unsafe { data.add(1) }.cast(),
                    len: (len - 1) as i32,
                    maxlen: (len - 1) as i32,
                    cursor: b'N' as i32,
                };
                // SAFETY: the queue carries a PostgreSQL NoticeResponse body;
                // this call neither frees nor retains its storage.
                unsafe { pg_sys::pq_endmessage_reuse(&mut msg) };
            }
            return true;
        }
        let mut msg = pg_sys::StringInfoData {
            data: data.cast(),
            len: len as i32,
            maxlen: len as i32,
            cursor: 1,
        };
        let mut edata = pg_sys::ErrorData::default();
        // SAFETY: the cursor is after the PostgreSQL ErrorResponse type byte.
        unsafe {
            pq_parse_errornotice(&mut msg, &mut edata);
            pg_sys::ThrowErrorData(&mut edata);
        }
        true
    }

    /// Release a worker's receive queue and its reassembly buffer.
    pub fn detach(&mut self, worker: usize) {
        if let Some(handle) = self.handles[worker].take() {
            // SAFETY: this backend attached the handle and will not receive from it again.
            unsafe { pg_sys::shm_mq_detach(handle.as_ptr()) }
        }
    }
}

impl Drop for DiagnosticQueues {
    fn drop(&mut self) {
        for worker in 0..self.handles.len() {
            self.detach(worker);
        }
    }
}

pub fn worker_redirect(region: Region, worker: usize, seg: &Segment) {
    let mq = queue_at(region, worker);
    // SAFETY: the leader created this queue before workers began.
    unsafe { pg_sys::shm_mq_set_sender(mq, pg_sys::MyProc) };
    let handle = unsafe { pg_sys::shm_mq_attach(mq, seg.raw(), ptr::null_mut()) };
    let handle = NonNull::new(handle).expect("shm_mq_attach returned NULL");
    // SAFETY: PostgreSQL detaches the redirect with its DSM callback.
    unsafe { pq_redirect_to_shm_mq(seg.raw(), handle.as_ptr()) };
}

pub fn emit_caught_pg_error(caught: &Caught) {
    if caught.on_error_stack() {
        // SAFETY: Caught confirms the original PostgreSQL ERROR remains on stack.
        unsafe { pg_sys::EmitErrorReport() };
        ERROR_EMITTED.with(|emitted| emitted.set(true));
    }
}

/// The original ERROR already reached the queue and server log. The pool has
/// published FAILED, so finish through PostgreSQL's worker exit callbacks.
pub fn exit_if_error_emitted() {
    if ERROR_EMITTED.with(|emitted| emitted.replace(false)) {
        // SAFETY: this is a background worker after its failure was published.
        unsafe { pg_sys::proc_exit(1) };
        unreachable!("proc_exit returned");
    }
}
