//! The TOAST chunk_ids of a load, distinct even when the OID counter wraps
//! around during it.  The ids are the OID ring: FIRST_NORMAL_OID up to
//! 2^32 - 1, then FIRST_NORMAL_OID again, as `GetNewObjectId` goes.  The
//! leader (`IdPool`) sweeps the ring once from the counter's value at the
//! load's start, skipping the chunk_ids already in the TOAST index, and cuts
//! it into windows of `WINDOW_IDS` free ids; a worker (`ChunkIds`) holds one
//! window at a time and asks for the next when it has spent it.  Once the
//! ring is swept, an ask the leader cannot answer waits, and the leader takes
//! what is left of the windows of the workers that wait for a response or
//! have finished (`serve_header`), handing the pieces to the waiting asks in
//! turn.  So an ask waits for good only when every free id of the ring went
//! to the load's values: pg_bulkload's `GetNewOidWithIndex` searches for good
//! there too.

use std::collections::VecDeque;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};

use crate::exchange::{
    Exchange, IDS_ASK, IDS_FINISHED, IDS_GIVEN, IDS_GIVEN_SKIP, IDS_NONE, REQUEST,
};

/// transam.h's FirstNormalObjectId: the ring's first id.
pub const FIRST_NORMAL_OID: u32 = 16384;
/// The free ids of a window.
pub const WINDOW_IDS: u32 = 8192;
/// One past the ring's last id.
const WRAP: u64 = 1 << 32;
/// The ids on the ring.
pub const RING_IDS: u64 = WRAP - FIRST_NORMAL_OID as u64;

/// `len` ids of the ring from `start`, going on from FIRST_NORMAL_OID past
/// 2^32 - 1, and whether chunk_ids already in the index may be among them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: u32,
    pub len: u32,
    pub may_skip: bool,
}

/// The chunk_ids already in the TOAST index.
pub trait ExistingIds {
    /// The least one at or above `from`.  Below the last call's `from` (past
    /// the wrap, or a leftover below the last window), the search starts over
    /// at `from`.
    fn find_next_existing(&mut self, from: u32) -> Option<u32>;
}

impl<T: ExistingIds> ExistingIds for Option<T> {
    fn find_next_existing(&mut self, from: u32) -> Option<u32> {
        self.as_mut()?.find_next_existing(from)
    }
}

/// The leader's side: the ring swept from `start`, `swept` ids so far, and
/// the workers `waiting` for a window.
pub struct IdPool {
    pub start: u32,
    pub swept: u64,
    pub waiting: VecDeque<usize>,
    /// where the sweep goes on
    at: u32,
    /// whether the sweep met a chunk_id in the index
    hit: bool,
    /// leftovers taken, for the waiting
    pieces: VecDeque<Window>,
    /// the workers that hold a window
    holds: Vec<bool>,
}

impl IdPool {
    pub fn new(start: u32, nworkers: usize) -> IdPool {
        IdPool {
            start,
            swept: 0,
            waiting: VecDeque::new(),
            at: start,
            hit: false,
            pieces: VecDeque::new(),
            holds: vec![false; nworkers],
        }
    }

    /// Worker `w` has spent its window: the next one, or None with `w`
    /// waiting (once).
    pub fn ask(&mut self, w: usize, existing: &mut impl ExistingIds) -> Option<Window> {
        let given = if self.waiting.is_empty() {
            self.pieces.pop_front().or_else(|| self.cut(existing))
        } else {
            None
        };
        self.holds[w] = given.is_some();
        if given.is_none() && !self.waiting.contains(&w) {
            self.waiting.push_back(w);
        }
        given
    }

    /// What is left of worker `w`'s window, read while an ask waits: taken
    /// unless empty.
    pub fn offer(&mut self, w: usize, leftover: Window) {
        self.holds[w] = false;
        if leftover.len > 0 {
            self.pieces.push_back(Window {
                may_skip: self.hit,
                ..leftover
            });
        }
    }

    /// The first waiting worker and a piece for it, while there are both.
    pub fn grant(&mut self) -> Option<(usize, Window)> {
        let w = *self.waiting.front()?;
        let piece = self.pieces.pop_front()?;
        self.waiting.pop_front();
        self.holds[w] = true;
        Some((w, piece))
    }

    /// An ask waits, and no free id is left anywhere (a worker waits only
    /// once the ring is swept).
    pub fn is_exhausted(&self) -> bool {
        !self.waiting.is_empty() && self.pieces.is_empty() && !self.holds.contains(&true)
    }

    /// The single load's window ends where the sweep is: the sweep goes back
    /// to `next`, the first id of its leftover.
    pub fn rewind_to(&mut self, next: u32) {
        self.swept -= count_steps(next, self.at);
        self.at = next;
    }

    /// Sweeps on for WINDOW_IDS free ids, or what is left of the ring.
    fn cut(&mut self, existing: &mut impl ExistingIds) -> Option<Window> {
        let (start, mut len, mut free) = (self.at, 0, 0);
        let want = u64::from(WINDOW_IDS);
        while free < want && self.swept < RING_IDS {
            let at = u64::from(self.at);
            let bound = at + (WRAP - at).min(RING_IDS - self.swept).min(want - free);
            let e = find_free_end(existing, self.at, bound);
            let hit = e < bound;
            self.hit |= hit;
            free += e - at;
            let steps = e - at + u64::from(hit);
            len += steps;
            self.swept += steps;
            self.at = wrap(at + steps);
        }
        (free > 0).then_some(Window {
            start,
            len: len as u32,
            may_skip: len > free,
        })
    }
}

/// What the cold path (`ChunkIds::advance`) found.
#[derive(Debug, PartialEq, Eq)]
pub enum Advance {
    /// go on upwards
    Up,
    /// go on below the last id: cut the run
    Down,
    /// the window is spent
    Spent,
}

/// A worker's window, handed out from `next` on.  `end` is where the cold
/// path must look: the window's end, 2^32 or a chunk_id in the index,
/// whichever comes first.
#[derive(Default)]
pub struct ChunkIds {
    pub next: u64,
    pub end: u64,
    /// the window's end, past 2^32 when it wraps
    stop: u64,
    /// the highest `next` left, or 2^32 once wrapped, since the cold path
    /// last found an id: below it, the run goes down
    before: u64,
}

impl ChunkIds {
    #[inline]
    pub fn is_spent(&self) -> bool {
        self.next == self.end
    }

    #[inline]
    pub fn take(&mut self) -> u32 {
        let id = self.next as u32;
        self.next += 1;
        id
    }

    pub fn set_window(&mut self, w: Window) {
        self.before = self.before.max(self.next);
        self.next = u64::from(w.start);
        self.stop = self.next + u64::from(w.len);
        self.end = self.next;
    }

    pub fn leftover(&self) -> Window {
        Window {
            start: wrap(self.next),
            len: (self.stop - self.next) as u32,
            may_skip: false,
        }
    }

    pub fn drop_window(&mut self) {
        self.stop = self.next;
        self.end = self.next;
    }

    /// At `end`: steps past the chunk_ids in the index and over 2^32.
    #[cold]
    pub fn advance(&mut self, existing: &mut impl ExistingIds) -> Advance {
        loop {
            if self.next == self.stop {
                return Advance::Spent;
            }
            if self.next == WRAP {
                self.next = u64::from(FIRST_NORMAL_OID);
                self.stop -= RING_IDS;
                self.before = WRAP;
            }
            self.end = find_free_end(existing, self.next as u32, self.stop.min(WRAP));
            if self.end != self.next {
                let down = self.next < std::mem::take(&mut self.before);
                return if down { Advance::Down } else { Advance::Up };
            }
            self.next += 1;
        }
    }
}

/// The steps on the ring from `from` to `to`.
pub fn count_steps(from: u32, to: u32) -> u64 {
    (u64::from(to) + RING_IDS - u64::from(from)) % RING_IDS
}

/// The more `GetNewObjectId` calls, after one `counter_steps` from the
/// load's start, that bring the counter past the `swept` ids.
pub fn count_catch_up_calls(swept: u64, counter_steps: u64) -> u64 {
    swept.saturating_sub(counter_steps + 1)
}

/// The leader reads worker `w`'s header: answers its ask (true: set the
/// worker's latch, and go on to the next round) and, while an ask waits,
/// takes what is left of its window when it waits for a response or has
/// finished.  An ask that starts to wait is true as well: the next round
/// takes the leftovers this one read before it.
pub fn serve_header(
    pool: &mut IdPool,
    w: usize,
    ex: &Exchange,
    existing: &mut impl ExistingIds,
) -> bool {
    let ids = ex.ids_state.load(Acquire);
    if ids == IDS_ASK {
        let waiting = pool.waiting.len();
        let given = pool.ask(w, existing).map(|win| give_header(ex, win));
        return given.is_some() || pool.waiting.len() > waiting;
    }
    if !pool.waiting.is_empty() && (ids == IDS_FINISHED || ex.state.load(Acquire) == REQUEST) {
        pool.offer(w, read_window(ex, false));
        ex.ids_len.store(0, Relaxed);
    }
    false
}

pub fn give_header(ex: &Exchange, w: Window) {
    put_leftover(ex, w);
    ex.ids_state
        .store(IDS_GIVEN + u32::from(w.may_skip), Release);
}

pub fn ask_header(ex: &Exchange) {
    ex.ids_state.store(IDS_ASK, Release);
}

/// The window the leader gave, once.
pub fn read_given(ex: &Exchange) -> Option<Window> {
    let s = ex.ids_state.load(Acquire);
    if s != IDS_GIVEN && s != IDS_GIVEN_SKIP {
        return None;
    }
    let w = read_window(ex, s == IDS_GIVEN_SKIP);
    ex.ids_state.store(IDS_NONE, Relaxed);
    Some(w)
}

/// Where the free ids from `from` end: the first chunk_id in the index at or
/// above it, or `bound` if that comes first.
fn find_free_end(existing: &mut impl ExistingIds, from: u32, bound: u64) -> u64 {
    let e = existing.find_next_existing(from);
    e.map_or(bound, |e| bound.min(u64::from(e)))
}

fn read_window(ex: &Exchange, may_skip: bool) -> Window {
    Window {
        start: ex.ids_start.load(Relaxed),
        len: ex.ids_len.load(Relaxed),
        may_skip,
    }
}

/// Before a request: the request's release of `state` publishes it.
pub fn put_leftover(ex: &Exchange, w: Window) {
    ex.ids_start.store(w.start, Relaxed);
    ex.ids_len.store(w.len, Relaxed);
}

pub fn finish_header(ex: &Exchange, w: Window) {
    put_leftover(ex, w);
    ex.ids_state.store(IDS_FINISHED, Release);
}

/// After a response: the leader took the leftover put before the request.
pub fn is_taken(ex: &Exchange) -> bool {
    ex.ids_len.load(Relaxed) == 0
}

fn wrap(at: u64) -> u32 {
    if at == WRAP {
        FIRST_NORMAL_OID
    } else {
        at as u32
    }
}
