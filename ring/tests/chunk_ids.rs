//! The TOAST chunk_ids' windows (ring/src/chunk_ids.rs): the sweep of the
//! ring, the worker's cold path, and the leader's exchange with the workers
//! over real `Exchange` headers, through the same functions the loader calls.

use std::sync::atomic::Ordering::SeqCst;

use ppbl_ring::chunk_ids::*;
use ppbl_ring::exchange::{Exchange, REQUEST, RESPONSE};

/// The chunk_ids already in the index, sorted.
#[derive(Clone, Default)]
struct Existing(Vec<u32>);

impl ExistingIds for Existing {
    fn find_next_existing(&mut self, from: u32) -> Option<u32> {
        self.0.get(self.0.partition_point(|&e| e < from)).copied()
    }
}

/// Takes `n` ids as a single load does, asking `pool` as worker 0: the ids,
/// and where the cold path cut the run (before the id at that index).
fn take(
    pool: &mut IdPool,
    ids: &mut ChunkIds,
    existing: &mut Existing,
    n: usize,
) -> (Vec<u32>, Vec<usize>) {
    let (mut out, mut cuts) = (Vec::new(), Vec::new());
    while out.len() < n {
        // as Toasting::save_datum and refill_ids: one answer of the cold
        // path but Spent, then the id
        if ids.is_spent() {
            loop {
                match ids.advance(existing) {
                    Advance::Up => break,
                    Advance::Down => break cuts.push(out.len()),
                    Advance::Spent => match pool.ask(0, existing) {
                        Some(w) => ids.set_window(w),
                        None => return (out, cuts),
                    },
                }
            }
        }
        out.push(ids.take());
    }
    (out, cuts)
}

/// A pool of `n` workers swept but for `left` windows, and the last window
/// cut, which worker 0 holds.
fn swept_pool(n: usize, left: u64) -> (IdPool, Window) {
    let mut pool = IdPool::new(FIRST_NORMAL_OID, n);
    let last = sweep_to(&mut pool, 0, &mut Existing::default(), left);
    (pool, last)
}

/// The last window cut for worker `w`, once the sweep has `left` windows to go.
fn sweep_to(pool: &mut IdPool, w: usize, existing: &mut Existing, left: u64) -> Window {
    let mut last = pool.ask(w, existing).unwrap();
    while RING_IDS - pool.swept > left * u64::from(WINDOW_IDS) {
        last = pool.ask(w, existing).unwrap();
    }
    last
}

fn exchanges(n: usize) -> Vec<Exchange> {
    (0..n).map(|_| Exchange::default()).collect()
}

#[test]
fn windows_follow_each_other_from_the_start() {
    let mut pool = IdPool::new(100_000, 1);
    for i in 0..3 {
        let w = pool.ask(0, &mut Existing::default()).unwrap();
        let start = 100_000 + i * WINDOW_IDS;
        assert_eq!(
            w,
            Window {
                start,
                len: WINDOW_IDS,
                may_skip: false
            }
        );
    }
    assert_eq!(pool.swept, 3 * u64::from(WINDOW_IDS));
}

#[test]
fn windows_wrap_past_2_32_on_from_first_normal_oid() {
    let start = u32::MAX - 100;
    let mut pool = IdPool::new(start, 1);
    let (ids, cuts) = take(
        &mut pool,
        &mut ChunkIds::default(),
        &mut Existing::default(),
        9000,
    );
    let want: Vec<u32> = (start..=u32::MAX)
        .chain(FIRST_NORMAL_OID..)
        .take(9000)
        .collect();
    assert_eq!(ids, want);
    assert_eq!(cuts, [101]);
}

#[test]
fn existing_ids_lengthen_the_window_and_are_skipped() {
    // the start itself, two in a row and the one before the window's end
    let mut existing = Existing(vec![50_000, 50_010, 50_011, 58_194]);
    let mut pool = IdPool::new(50_000, 1);
    let w = pool.ask(0, &mut existing.clone()).unwrap();
    assert_eq!(
        w,
        Window {
            start: 50_000,
            len: WINDOW_IDS + 4,
            may_skip: true
        }
    );
    let mut ids = ChunkIds::default();
    ids.set_window(w);
    let (got, cuts) = take(&mut pool, &mut ids, &mut existing, WINDOW_IDS as usize);
    let want: Vec<u32> = (50_000..58_196)
        .filter(|i| !existing.0.contains(i))
        .collect();
    assert_eq!(got, want);
    assert!(cuts.is_empty());
    let next = pool.ask(0, &mut existing).unwrap();
    assert_eq!(
        next,
        Window {
            start: 58_196,
            len: WINDOW_IDS,
            may_skip: false
        }
    );
}

#[test]
fn existing_ids_up_to_2_32_go_on_from_first_normal_oid() {
    // the window's first ids, the last two below 2^32, are in the index
    let mut existing = Existing(vec![u32::MAX - 1, u32::MAX]);
    let mut pool = IdPool::new(u32::MAX - 1, 1);
    let (ids, cuts) = take(&mut pool, &mut ChunkIds::default(), &mut existing, 3);
    let want: Vec<u32> = (FIRST_NORMAL_OID..).take(3).collect();
    assert_eq!(ids, want);
    assert_eq!(cuts, [0]);
}

#[test]
fn an_existing_id_at_the_window_end_spends_the_window() {
    // the ring's last id from the start is in the index: the last window
    // ends with it
    let start = 1_000_000;
    let mut existing = Existing(vec![start - 1]);
    let mut pool = IdPool::new(start, 1);
    let last = sweep_to(&mut pool, 0, &mut existing, 0);
    let mut ids = ChunkIds::default();
    ids.set_window(last);
    let (got, _) = take(&mut pool, &mut ids, &mut existing, WINDOW_IDS as usize);
    let want: Vec<u32> = (last.start..start - 1).collect();
    assert_eq!(got, want);
}

#[test]
fn sweeping_the_ring_hands_out_each_free_id_once() {
    let start = 3_000_000_000;
    let ids = vec![
        FIRST_NORMAL_OID,
        FIRST_NORMAL_OID + 1,
        start - 1,
        start,
        4_000_000_000,
        u32::MAX,
    ];
    let mut existing = Existing(ids.clone());
    let mut pool = IdPool::new(start, 1);
    let (mut at, mut len, mut free) = (start, 0, 0);
    while let Some(w) = pool.ask(0, &mut existing) {
        assert_eq!(w.start, at);
        let inside = ids
            .iter()
            .filter(|&&e| count_steps(w.start, e) < u64::from(w.len))
            .count();
        assert_eq!(w.may_skip, inside > 0);
        let wfree = u64::from(w.len) - inside as u64;
        assert!(wfree == u64::from(WINDOW_IDS) || pool.swept == RING_IDS);
        (len, free) = (len + u64::from(w.len), free + wfree);
        let end = u64::from(w.start) + u64::from(w.len);
        at = if end >= 1 << 32 { end - RING_IDS } else { end } as u32;
    }
    assert_eq!(
        (at, len, free),
        (start, RING_IDS, RING_IDS - ids.len() as u64)
    );
    assert_eq!(pool.waiting, [0]);
    assert!(pool.is_exhausted());
}

#[test]
fn chunk_ids_go_in_window_order_and_go_down_only_to_cut_the_run() {
    let mut none = Existing::default();
    let mut ids = ChunkIds::default();
    assert_eq!(ids.advance(&mut none), Advance::Spent);
    ids.set_window(Window {
        start: 20_000,
        len: 3,
        may_skip: false,
    });
    assert_eq!(ids.advance(&mut none), Advance::Up);
    assert_eq!(
        [ids.take(), ids.take(), ids.take()],
        [20_000, 20_001, 20_002]
    );
    assert!(ids.is_spent());
    assert_eq!(ids.leftover().len, 0);
    assert_eq!(ids.advance(&mut none), Advance::Spent);
    ids.set_window(Window {
        start: 30_000,
        len: 2,
        may_skip: false,
    });
    assert_eq!(ids.advance(&mut none), Advance::Up);
    assert_eq!(ids.take(), 30_000);
    assert_eq!(
        ids.leftover(),
        Window {
            start: 30_001,
            len: 1,
            may_skip: false
        }
    );
    // the leader took the leftover
    ids.drop_window();
    assert!(ids.is_spent());
    assert_eq!(ids.advance(&mut none), Advance::Spent);
    ids.set_window(Window {
        start: 25_000,
        len: 1,
        may_skip: false,
    });
    assert_eq!(ids.advance(&mut none), Advance::Down);
    assert_eq!(ids.take(), 25_000);
    ids.set_window(Window {
        start: u32::MAX - 1,
        len: 4,
        may_skip: false,
    });
    assert_eq!(ids.advance(&mut none), Advance::Up);
    assert_eq!([ids.take(), ids.take()], [u32::MAX - 1, u32::MAX]);
    assert!(ids.is_spent());
    assert_eq!(
        ids.leftover(),
        Window {
            start: FIRST_NORMAL_OID,
            len: 2,
            may_skip: false
        }
    );
    assert_eq!(ids.advance(&mut none), Advance::Down);
    assert_eq!(
        [ids.take(), ids.take()],
        [FIRST_NORMAL_OID, FIRST_NORMAL_OID + 1]
    );
    assert_eq!(ids.advance(&mut none), Advance::Spent);
}

/// The ring from FIRST_NORMAL_OID + 2, the two ids before it in the index,
/// for `n` workers: worker 1 has taken the first window's first id.
fn ring_ending_in_the_index(n: usize) -> (IdPool, Existing, ChunkIds) {
    let mut existing = Existing(vec![FIRST_NORMAL_OID, FIRST_NORMAL_OID + 1]);
    let mut pool = IdPool::new(FIRST_NORMAL_OID + 2, n);
    let mut other = ChunkIds::default();
    other.set_window(pool.ask(1, &mut existing).unwrap());
    take(&mut pool, &mut other, &mut existing, 1);
    (pool, existing, other)
}

#[test]
fn a_window_spent_in_the_index_past_2_32_still_cuts_the_run() {
    // worker 0 takes the ring's last free ids up to 2^32 - 1, finds the rest
    // of its window in the index, then gets worker 1's leftover
    let (mut pool, mut existing, other) = ring_ending_in_the_index(2);
    let mut ids = ChunkIds::default();
    ids.set_window(sweep_to(&mut pool, 0, &mut existing, 0));
    let (got, _) = take(&mut pool, &mut ids, &mut existing, WINDOW_IDS as usize);
    assert_eq!(got.last(), Some(&u32::MAX));
    pool.offer(1, other.leftover());
    ids.set_window(pool.grant().unwrap().1);
    let want = (vec![FIRST_NORMAL_OID + 3], vec![0]);
    assert_eq!(take(&mut pool, &mut ids, &mut existing, 1), want);
}

#[test]
fn a_leftover_all_in_the_index_still_cuts_the_run() {
    // worker 0 has taken the second window; worker 2 takes the ring's last
    // free ids, 2 short of a window, and leaves the ids past 2^32, all in
    // the index, to worker 0, which then gets worker 1's leftover
    let (mut pool, mut existing, other) = ring_ending_in_the_index(3);
    let mut ids = ChunkIds::default();
    take(&mut pool, &mut ids, &mut existing, WINDOW_IDS as usize);
    let mut last = ChunkIds::default();
    last.set_window(sweep_to(&mut pool, 2, &mut existing, 0));
    take(&mut pool, &mut last, &mut existing, WINDOW_IDS as usize - 2);
    let waits = (vec![], vec![]);
    assert_eq!(take(&mut pool, &mut ids, &mut existing, 1), waits);
    pool.offer(2, last.leftover());
    ids.set_window(pool.grant().unwrap().1);
    assert_eq!(take(&mut pool, &mut ids, &mut existing, 1), waits);
    pool.offer(1, other.leftover());
    ids.set_window(pool.grant().unwrap().1);
    let want = (vec![FIRST_NORMAL_OID + 3], vec![0]);
    assert_eq!(take(&mut pool, &mut ids, &mut existing, 1), want);
}

#[test]
fn catch_up_calls_bring_the_counter_past_the_swept_ids() {
    assert_eq!(count_catch_up_calls(10, 3), 6);
    assert_eq!(count_catch_up_calls(10, 9), 0);
    assert_eq!(count_catch_up_calls(10, 10), 0);
    // swept past 2^32, the counter before and after it
    let start = u32::MAX - 5;
    assert_eq!(count_steps(start, u32::MAX - 2), 3);
    assert_eq!(count_steps(start, FIRST_NORMAL_OID + 2), 8);
    assert_eq!(count_steps(start, start - 1), RING_IDS - 1);
    assert_eq!(count_catch_up_calls(20, 3), 16);
    assert_eq!(count_catch_up_calls(20, 8), 11);
}

#[test]
fn a_single_load_rewinds_the_sweep_to_its_leftover() {
    let mut pool = IdPool::new(20_000, 1);
    let mut ids = ChunkIds::default();
    take(&mut pool, &mut ids, &mut Existing::default(), 100);
    let left = ids.leftover();
    assert_eq!(
        left,
        Window {
            start: 20_100,
            len: WINDOW_IDS - 100,
            may_skip: false
        }
    );
    pool.rewind_to(left.start);
    assert_eq!(pool.swept, 100);
    assert_eq!(pool.ask(0, &mut Existing::default()).unwrap().start, 20_100);
}

#[test]
fn leftovers_stay_while_no_ask_waits() {
    let mut pool = IdPool::new(20_000, 2);
    let mut none = Existing::default();
    let ex = exchanges(2);
    for e in &ex {
        ask_header(e);
    }
    assert!(serve_header(&mut pool, 0, &ex[0], &mut none));
    assert!(serve_header(&mut pool, 1, &ex[1], &mut none));
    let w = [read_given(&ex[0]).unwrap(), read_given(&ex[1]).unwrap()];
    assert_eq!(read_given(&ex[0]), None);
    put_leftover(&ex[0], w[0]);
    ex[0].state.store(REQUEST, SeqCst);
    finish_header(&ex[1], w[1]);
    assert!(!serve_header(&mut pool, 0, &ex[0], &mut none));
    assert!(!serve_header(&mut pool, 1, &ex[1], &mut none));
    assert!(!is_taken(&ex[0]) && !is_taken(&ex[1]));
}

#[test]
fn asks_wait_in_turn_for_the_leftovers_of_requests() {
    let (mut pool, last) = swept_pool(3, 0);
    let mut none = Existing::default();
    let ex = exchanges(3);
    // a new wait goes on to the next round, a wait read again does not
    ask_header(&ex[1]);
    assert!(serve_header(&mut pool, 1, &ex[1], &mut none));
    assert!(!serve_header(&mut pool, 1, &ex[1], &mut none));
    ask_header(&ex[2]);
    assert!(serve_header(&mut pool, 2, &ex[2], &mut none));
    assert_eq!(pool.waiting, [1, 2]);
    // worker 0 holds a window
    assert!(!pool.is_exhausted());
    let left = Window {
        start: last.start + 8000,
        len: WINDOW_IDS - 8000,
        may_skip: false,
    };
    put_leftover(&ex[0], left);
    ex[0].state.store(REQUEST, SeqCst);
    assert!(!serve_header(&mut pool, 0, &ex[0], &mut none));
    assert!(is_taken(&ex[0]));
    assert_eq!(pool.grant(), Some((1, left)));
    assert_eq!(pool.grant(), None);
    give_header(&ex[1], left);
    assert_eq!(read_given(&ex[1]), Some(left));
    assert!(!pool.is_exhausted());
    let rest = Window {
        start: left.start + 50,
        len: left.len - 50,
        may_skip: false,
    };
    put_leftover(&ex[1], rest);
    ex[1].state.store(REQUEST, SeqCst);
    assert!(!serve_header(&mut pool, 1, &ex[1], &mut none));
    assert_eq!(pool.grant(), Some((2, rest)));
}

#[test]
fn a_finished_leftover_is_taken_once_for_a_waiting_ask() {
    let (mut pool, last) = swept_pool(2, 0);
    let mut none = Existing::default();
    let ex = exchanges(2);
    let left = Window {
        start: last.start + 8100,
        len: 92,
        may_skip: false,
    };
    finish_header(&ex[0], left);
    assert!(!serve_header(&mut pool, 0, &ex[0], &mut none));
    assert!(!is_taken(&ex[0]));
    ask_header(&ex[1]);
    assert!(serve_header(&mut pool, 1, &ex[1], &mut none));
    assert!(!serve_header(&mut pool, 0, &ex[0], &mut none));
    assert!(is_taken(&ex[0]));
    assert_eq!(pool.grant(), Some((1, left)));
    // worker 1 spends it and asks again: no free id is left
    ask_header(&ex[1]);
    assert!(serve_header(&mut pool, 1, &ex[1], &mut none));
    assert!(!serve_header(&mut pool, 0, &ex[0], &mut none));
    assert_eq!(pool.grant(), None);
    assert!(pool.is_exhausted());
}

#[test]
fn every_leftover_goes_to_the_waiting_asks_in_turn() {
    let (mut pool, last) = swept_pool(4, 1);
    let mut none = Existing::default();
    let ex = exchanges(4);
    ask_header(&ex[3]);
    assert!(serve_header(&mut pool, 3, &ex[3], &mut none));
    let w3 = read_given(&ex[3]).unwrap();
    for w in [1, 2] {
        ask_header(&ex[w]);
        assert!(serve_header(&mut pool, w, &ex[w], &mut none));
    }
    // pieces smaller than a window: worker 0 has finished, worker 3 requests
    let left0 = Window {
        start: last.start + (WINDOW_IDS - 3),
        len: 3,
        may_skip: false,
    };
    let left3 = Window {
        start: w3.start + (WINDOW_IDS - 5),
        len: 5,
        may_skip: false,
    };
    finish_header(&ex[0], left0);
    put_leftover(&ex[3], left3);
    ex[3].state.store(REQUEST, SeqCst);
    for (w, e) in ex.iter().enumerate() {
        serve_header(&mut pool, w, e, &mut none);
    }
    assert_eq!(pool.grant(), Some((1, left0)));
    assert_eq!(pool.grant(), Some((2, left3)));
    assert_eq!(pool.grant(), None);
}

#[derive(PartialEq)]
enum Phase {
    Place,
    Ask,
    Request,
    Done,
}

/// A worker as the loader's runs one: it places `batch` values a response,
/// asks for a window when it has spent its own, puts its leftover before
/// each request and in its finish (after the cut, instead of a request).
struct Worker {
    ex: Exchange,
    ids: ChunkIds,
    need: u32,
    batch: u32,
    left: u32,
    partials: u32,
    phase: Phase,
    placed: Vec<u32>,
}

impl Worker {
    /// Runs until it waits: true when it set the leader's latch on the way
    /// (its ask, request or finish).
    fn step(&mut self, cut: bool) -> bool {
        loop {
            match self.phase {
                Phase::Done => return false,
                Phase::Ask => match read_given(&self.ex) {
                    Some(w) => {
                        self.ids.set_window(w);
                        self.phase = Phase::Place;
                    }
                    None => return false,
                },
                Phase::Request => {
                    if self.ex.state.load(SeqCst) != RESPONSE {
                        return false;
                    }
                    if is_taken(&self.ex) {
                        self.ids.drop_window();
                    }
                    (self.left, self.phase) = (self.batch, Phase::Place);
                }
                Phase::Place if self.need == 0 || (self.left == 0 && cut) => {
                    finish_header(&self.ex, self.ids.leftover());
                    self.phase = Phase::Done;
                    return true;
                }
                Phase::Place if self.left == 0 => {
                    put_leftover(&self.ex, self.ids.leftover());
                    self.ex.state.store(REQUEST, SeqCst);
                    self.phase = Phase::Request;
                    return true;
                }
                Phase::Place if self.ids.is_spent() => {
                    if self.ids.advance(&mut None::<Existing>) == Advance::Spent {
                        ask_header(&self.ex);
                        self.phase = Phase::Ask;
                        return true;
                    }
                }
                Phase::Place => {
                    self.placed.push(self.ids.take());
                    (self.need, self.left) = (self.need - 1, self.left - 1);
                }
            }
        }
    }
}

/// The leader and its workers, the ring swept but for worker 0's window.
struct Load {
    pool: IdPool,
    ws: Vec<Worker>,
    turn: usize,
    cut: bool,
    stopped: bool,
    /// the leader's latch, set by the workers
    latch: bool,
    /// the last round answered or gave: the next one follows at once
    progress: bool,
}

impl Load {
    /// A round of the leader's loop: the headers, the response to the
    /// request in turn (it stays in turn after a partial one), the pieces
    /// for the waiting, and whether the load is out of free ids.  As
    /// serve_requests, it runs after a round that went on, or else once a
    /// worker set the latch (wait_mine resets it): false when it sleeps on.
    fn lead(&mut self) -> bool {
        if !self.progress && !std::mem::take(&mut self.latch) {
            return false;
        }
        self.progress = false;
        let n = self.ws.len();
        for _ in 0..n {
            if self.ws[self.turn].phase == Phase::Done {
                self.turn = (self.turn + 1) % n;
            }
        }
        for w in 0..n {
            let wk = &mut self.ws[w];
            self.progress |= serve_header(&mut self.pool, w, &wk.ex, &mut None::<Existing>);
            if w == self.turn && wk.ex.state.load(SeqCst) == REQUEST {
                wk.ex.state.store(RESPONSE, SeqCst);
                self.progress = true;
                match wk.partials {
                    0 => self.turn = (w + 1) % n,
                    _ => wk.partials -= 1,
                }
            }
        }
        while let Some((w, win)) = self.pool.grant() {
            give_header(&self.ws[w].ex, win);
            self.progress = true;
        }
        self.stopped = self.pool.is_exhausted();
        true
    }

    /// Runs `script` (L the leader, a digit a worker, ! the cut), then
    /// every one in turn until the load ends or stops.
    fn run(needs: [u32; 3], batches: [u32; 3], partials: [u32; 3], script: &str) -> Load {
        let (pool, last) = swept_pool(3, 0);
        let mut ws: Vec<Worker> = (0..3)
            .map(|w| Worker {
                ex: Exchange::default(),
                ids: ChunkIds::default(),
                need: needs[w],
                batch: batches[w],
                left: 0,
                partials: partials[w],
                phase: Phase::Place,
                placed: Vec::new(),
            })
            .collect();
        ws[0].ids.set_window(last);
        let mut load = Load {
            pool,
            ws,
            turn: 0,
            cut: false,
            stopped: false,
            latch: false,
            progress: true,
        };
        for s in script.split(' ') {
            match s {
                "L" => _ = load.lead(),
                "!" => load.cut = true,
                w => load.latch |= load.ws[w.parse::<usize>().unwrap()].step(load.cut),
            }
        }
        for _ in 0..100 {
            if load.stopped || load.ws.iter().all(|w| w.phase == Phase::Done) {
                return load;
            }
            let led = load.lead();
            load.latch |= load.ws.iter_mut().fold(false, |l, w| w.step(load.cut) | l);
            assert!(led || load.latch, "the leader sleeps for good: {script}");
        }
        panic!("the load neither ends nor stops: {script}");
    }
}

/// The script's first steps, the needs (summing to the free ids left,
/// worker 0's window), batches and partial responses.
type Order = (&'static str, [u32; 3], [u32; 3], [u32; 3]);

/// The run orders 1 to 9 of the design (git_task 025 comment 111, 3.4), and
/// 4 with no one else to wake the leader (comment 190).
const ORDERS: [Order; 10] = [
    // 1. another places rows holding its window
    ("0 1 L 1 L 0 L", [2730, 2731, 2731], [1000; 3], [0; 3]),
    // 2. another waits in a request out of turn
    ("0 L 1 L 0 1 L L", [2730, 2731, 2731], [1000; 3], [0; 3]),
    // 3. the request in turn asks placing a partial response, the rest wait
    (
        "0 L 0 2 1 L 1 L L",
        [2730, 2731, 2731],
        [1000; 3],
        [0, 1, 0],
    ),
    // 4. another has finished
    ("0 L 0 1 L 1 L L", [500, 3846, 3846], [1000; 3], [0; 3]),
    // 5. two ask at once
    ("0 1 2 L 1 2 L 0 L", [2730, 2731, 2731], [1000; 3], [0; 3]),
    // 6. the holder spends its own window
    (
        "1 2 0 L 1 2 L 0 L",
        [8092, 50, 50],
        [8192, 1000, 1000],
        [0; 3],
    ),
    // 7. a leftover of exactly 0
    ("0 1 2 L 0 L", [8192, 0, 0], [8192; 3], [0; 3]),
    // 8. the request comes right after the leader read the header
    (
        "1 0 L 1 L 0 L L",
        [4000, 2096, 2096],
        [4000, 1000, 1000],
        [0; 3],
    ),
    // 9. an ask after the cut (worker 2 has no response before it)
    ("0 1 L ! 1 L 0 L", [5000, 3192, 0], [5000, 3200, 1], [0; 3]),
    // 10. another has finished holding ids, read before the ask the leader
    // wakes to: no one sets the latch after it
    ("2 0 L 0 1 L L L 1 L", [500, 7692, 0], [1000; 3], [0; 3]),
];

#[test]
fn no_run_order_stops_while_a_free_id_is_left() {
    for (script, needs, batches, partials) in ORDERS {
        for more in [0, 1] {
            let needs = [needs[0], needs[1] + more, needs[2]];
            let load = Load::run(needs, batches, partials, script);
            let mut placed: Vec<u32> = load.ws.iter().flat_map(|w| w.placed.clone()).collect();
            let n = placed.len();
            placed.sort_unstable();
            placed.dedup();
            assert_eq!(placed.len(), n, "{script}: an id twice");
            // the needs sum to the free ids left; one more for worker 1 stops
            // the load, every free id placed
            assert_eq!(load.stopped, more == 1, "{script}");
            assert_eq!(n as u32, WINDOW_IDS, "{script}");
        }
    }
}
