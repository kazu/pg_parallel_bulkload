//! Request/response area between one worker and the leader, served in input
//! order (notes/T4.md 8).  A request covers the input records
//! [first_record, first_record + span) and lists, in record order, what the
//! worker made of them:
//!
//! - a run of `count` rows that passed, from record offset `rec_off` (len 0);
//!   on the leader FILTER route one argument tuple per row instead (count 1,
//!   the MAXALIGNed body after the header);
//! - a rejected row (`field` >= 0: pg_bulkload's parsing_field) with its
//!   error message after the header.
//!
//! A rejected row and an argument tuple also say where the row's input bytes
//! are, for PARSE_BADFILE: `raw_off` in the input file, or `raw_len` bytes
//! after the body when they travel inline (stdin, `RAW_INLINE`).  Skipped
//! records (SKIP) are listed by neither.  The response repeats the entries in
//! order: `count` of a run is how many of its rows are adopted, a tuple's len
//! is the FILTER result or 0 for a row rejected or not adopted.  Adoption
//! stops for good when the leader sets `cut`.  A response may cover only the
//! first `nentries` of the request when the results do not fit; the worker
//! then sends the rest again under the same first_record and span, and the
//! leader advances by `span` once the whole request is served.  An entry
//! whose body is longer than the whole area travels in a DSM segment of its
//! own (`segment`): the header alone is in the area, and the sender keeps the
//! segment attached until the receiver has read it (the request's until the
//! response, the response's until the worker leaves the RESPONSE state).
//!
//! Beside `state`, the worker gets the TOAST chunk_ids it hands out from the
//! leader a window at a time (`chunk_ids`).  Placing rows with its window
//! spent, the worker sets `ids_state` to `IDS_ASK` and waits; the leader
//! writes a window in `ids_start` and `ids_len` and sets `IDS_GIVEN`, or
//! `IDS_GIVEN_SKIP` when chunk_ids already in the TOAST index may be in it.
//! Before each request and when it has placed its last row (`IDS_FINISHED`),
//! the worker writes what is left of its window there; while a worker waits
//! for a window, the leader takes such leftovers by setting `ids_len` to 0,
//! and the worker drops its window when it reads 0 in the response.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize};

/// PostgreSQL's `MAXALIGN`: the next multiple of 8.
pub const fn maxalign(len: usize) -> usize {
    (len + 7) & !7
}

pub const IDLE: u32 = 0;
pub const REQUEST: u32 = 1;
pub const RESPONSE: u32 = 2;

/// `ids_state`: no window asked or given
pub const IDS_NONE: u32 = 0;
/// `ids_state`: the worker asks for a window
pub const IDS_ASK: u32 = 1;
/// `ids_state`: the leader gave a window without chunk_ids in the index
pub const IDS_GIVEN: u32 = 2;
/// `ids_state`: the leader gave a window chunk_ids in the index may be in
pub const IDS_GIVEN_SKIP: u32 = IDS_GIVEN + 1;
/// `ids_state`: the worker placed its last row
pub const IDS_FINISHED: u32 = 4;

/// `raw_off` of a row whose bytes travel inline.
pub const RAW_INLINE: u64 = u64::MAX;

/// `DSM_HANDLE_INVALID`: the body follows the header in the area.
pub const NO_SEGMENT: u32 = 0;

/// The area's header; the data area of `exchange_bytes` follows it.
#[repr(C)]
#[derive(Default)]
pub struct Exchange {
    pub state: AtomicU32,
    /// the TOAST chunk_ids' exchange (`IDS_*`)
    pub ids_state: AtomicU32,
    /// the worker's latch (`LatchAddr`), set when it opens its run
    pub worker_latch: AtomicUsize,
    /// first input record of the request
    pub first_record: AtomicU64,
    /// input records the request covers
    pub span: AtomicU32,
    pub nentries: AtomicU32,
    /// a window of chunk_ids on the ring: the one the leader gives, or what
    /// is left of the worker's
    pub ids_start: AtomicU32,
    pub ids_len: AtomicU32,
}

/// Bytes of the header, MAXALIGNed: where the data area starts.
pub const HEADER: usize = maxalign(std::mem::size_of::<Exchange>());

/// One entry's header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Entry {
    /// body bytes after the header (tuple, or message + inline raw)
    pub len: u32,
    /// input record offset from first_record
    pub rec_off: u32,
    /// -1: rows that passed; >= 0: a rejected row
    pub field: i32,
    /// rows in a run
    pub count: u32,
    /// the row's bytes in the input file; RAW_INLINE: after the body
    pub raw_off: u64,
    pub raw_len: u32,
    /// the body, when longer than the area; else NO_SEGMENT
    pub segment: u32,
}

/// `EXCHANGE_HEADER`: the entry header's bytes, MAXALIGNed.
pub const ENTRY_HEADER: usize = 32;

/// `EXCHANGE_ENTRY(len)`: an entry with a body of `len` bytes.
pub const fn entry_size(len: usize) -> usize {
    ENTRY_HEADER + maxalign(len)
}

impl Entry {
    pub fn to_bytes(&self) -> [u8; ENTRY_HEADER] {
        let mut b = [0u8; ENTRY_HEADER];
        b[0..4].copy_from_slice(&self.len.to_ne_bytes());
        b[4..8].copy_from_slice(&self.rec_off.to_ne_bytes());
        b[8..12].copy_from_slice(&self.field.to_ne_bytes());
        b[12..16].copy_from_slice(&self.count.to_ne_bytes());
        b[16..24].copy_from_slice(&self.raw_off.to_ne_bytes());
        b[24..28].copy_from_slice(&self.raw_len.to_ne_bytes());
        b[28..32].copy_from_slice(&self.segment.to_ne_bytes());
        b
    }

    pub fn from_bytes(b: &[u8]) -> Entry {
        let u32_at = |i: usize| u32::from_ne_bytes(b[i..i + 4].try_into().expect("4 bytes"));
        Entry {
            len: u32_at(0),
            rec_off: u32_at(4),
            field: i32::from_ne_bytes(b[8..12].try_into().expect("4 bytes")),
            count: u32_at(12),
            raw_off: u64::from_ne_bytes(b[16..24].try_into().expect("8 bytes")),
            raw_len: u32_at(24),
            segment: u32_at(28),
        }
    }

    /// Bytes this entry takes in the area: the header, and the body unless it is in a segment.
    pub fn size_in_area(&self) -> usize {
        if self.segment != NO_SEGMENT {
            ENTRY_HEADER
        } else {
            entry_size(self.len as usize)
        }
    }

    /// Whether the entry's body does not fit the area at all.
    pub fn needs_segment(&self, exchange_bytes: usize) -> bool {
        entry_size(self.len as usize) > exchange_bytes
    }

    /// Whether the request of `args_len` bytes so far must go before this
    /// entry: the area has no room for it, or it needs a segment and the
    /// request already carries one (one segment per request, since the DSM
    /// slots are few).
    pub fn starts_new_request(
        &self,
        args_len: usize,
        exchange_bytes: usize,
        segments: usize,
    ) -> bool {
        let in_segment = self.needs_segment(exchange_bytes);
        let room = if in_segment {
            ENTRY_HEADER
        } else {
            self.size_in_area()
        };
        args_len + room > exchange_bytes || (in_segment && segments > 0)
    }
}

/// The area's bytes for an input whose frames hold `per_frame` records of at
/// most `max_frame_bytes` together: an entry header for every record (each
/// may be one) and bodies of at most twice the frame's bytes.
pub fn area_bytes(per_frame: u64, max_frame_bytes: u32) -> u32 {
    (per_frame * ENTRY_HEADER as u64 + 2 * max_frame_bytes as u64) as u32
}

/// Append an entry: the header, `body` (`len` less the inline raw bytes),
/// then `raw` when inline, padded to MAXALIGN.  A body in a segment takes
/// only its header.
pub fn put_entry(buf: &mut Vec<u8>, e: &Entry, body: &[u8], raw: Option<&[u8]>) {
    buf.extend_from_slice(&e.to_bytes());
    if e.segment != NO_SEGMENT {
        return;
    }
    let inline_len = raw.map_or(0, |r| r.len());
    let body_len = e.len as usize - inline_len;
    buf.extend_from_slice(&body[..body_len]);
    if let Some(raw) = raw {
        buf.extend_from_slice(raw);
    }
    buf.resize(buf.len() + maxalign(e.len as usize) - e.len as usize, 0);
}

/// Read the entry at `*cursor` and step over it.
pub fn next_entry(area: &[u8], cursor: &mut usize) -> Entry {
    let e = Entry::from_bytes(&area[*cursor..*cursor + ENTRY_HEADER]);
    *cursor += e.size_in_area();
    e
}

/// The body of an entry in the area, right after its header at `at`.
pub fn body_in_area<'a>(area: &'a [u8], at: usize, e: &Entry) -> &'a [u8] {
    &area[at + ENTRY_HEADER..at + ENTRY_HEADER + e.len as usize]
}
