//! Probe-only sort benchmark (notes/sort-compare.md): the leaf entries of a
//! table's index, read once, made sort buffer entries two ways, through the
//! index's comparators (PostgreSQL's SortSupport by FFI, as an index without
//! memcomparable keys sorts) and with their memcomparable keys, and sorted by
//! each with the sort buffer's `sort_unstable_by`.  Each repetition lays the
//! tuples out again in its order, as `SortBuf::add` forms them one by one;
//! each side's time is its entries' making and their sort, and the
//! memcomparable keys, made from those tuples' values as `SortBuf::add`
//! makes them, are timed on their own.
use std::time::Instant;

use crate::keycmp::{compare_memkeys, Entry, KeyCompare};
use crate::pg::btree::{self, IndexTuple, OldIndex};
use crate::pg::index::{self, OpenIndexes};
use crate::pg::memory::{Blocks, Context};
use crate::pg::os;
use crate::pg::relation::{Rel, ACCESS_SHARE_LOCK, NO_LOCK};
use crate::pg::srf::Call;
use crate::pg::tuple::{Datum, TupDesc};
use crate::pg::xact::Oid;
use pgrx::IntoDatum;

/// `sort_compare.run(table, entries, pattern, reps)`: the first `entries`
/// leaf entries of the table's index in the order of `pattern` (0:
/// shuffled, 1: index order, 2: reversed), one row per repetition after a
/// warm-up one: the two sides' seconds, the keys' seconds, the sorts' CPU
/// (cores), whether both sorted alike.
pub fn run(call: Call) -> Datum {
    let table: Oid = call.arg(0).expect("STRICT");
    let n: i32 = call.arg(1).expect("STRICT");
    let pattern: i32 = call.arg(2).expect("STRICT");
    let reps: i32 = call.arg(3).expect("STRICT");
    assert!(n >= 1 && (0..=2).contains(&pattern) && (1..=10).contains(&reps));
    call.init_materialized();
    let rel = Rel::open_table(table, ACCESS_SHARE_LOCK);
    let indexes = OpenIndexes::open(&rel);
    let index = indexes.index(0).expect("an index");
    let (mut reader, _) = OldIndex::open(index, index.locator());
    let mut tuples: Vec<IndexTuple> = Vec::new();
    while tuples.len() < n as usize {
        match reader.next_item() {
            Some(t) => tuples.push(t.copy()),
            None => break,
        }
    }
    reader.close();
    assert_eq!(tuples.len(), n as usize, "the index has fewer entries");
    let comparators = KeyCompare::comparators_only(index);
    let mem = KeyCompare::new(index);
    assert!(
        mem.memkey_unavailable().is_none(),
        "the index's keys are memcomparable"
    );
    let desc = TupDesc::from_raw(index::descr_raw(index));
    let cx = Context::create_bump(Context::current(), c"sort compare");
    // the keys' blocks kept across the repetitions, as a sort buffer keeps them
    let mut blocks = Blocks::new(Context::current());
    let mut scratch = Vec::new();
    // the key values as FormIndexDatum gives them to SortBuf::add, packed
    // `k` to an entry (its array is in cache there, one row at a time)
    let k = desc.natts();
    let mut values = vec![Datum::from(0usize); k * tuples.len()];
    let mut isnull = vec![false; k * tuples.len()];
    let mut keys: Vec<&'static [u8]> = Vec::with_capacity(tuples.len());
    let mut a: Vec<Entry> = Vec::with_capacity(tuples.len());
    let mut b: Vec<Entry> = Vec::with_capacity(tuples.len());
    for rep in 0..=reps {
        let order = order_of(tuples.len(), pattern, 42 + rep as u64);
        let arrived: Vec<IndexTuple> = order
            .iter()
            .map(|&i| IndexTuple::at(cx.copy_bytes(tuples[i].image())))
            .collect();
        for (j, t) in arrived.iter().enumerate() {
            t.deform(desc, &mut values[j * k..][..k], &mut isnull[j * k..][..k]);
        }
        keys.clear();
        let began = Instant::now();
        for (j, t) in arrived.iter().enumerate() {
            let (v, n) = (&values[j * k..][..k], &isnull[j * k..][..k]);
            keys.push(mem.entry_keys(v, n, t.tid(), &mut blocks, &mut scratch));
        }
        let encode = began.elapsed().as_secs_f64();
        // the entries' vectors kept, as a sort buffer keeps its own
        let mut pg = || {
            measure(|| {
                a.clear();
                a.extend(arrived.iter().map(|&t| comparators.entry(t, &[])));
                a.sort_unstable_by(|x, y| comparators.compare_entries(x, y));
            })
        };
        let mut rust = || {
            measure(|| {
                b.clear();
                b.extend(arrived.iter().zip(&keys).map(|(&t, k)| mem.entry(t, k)));
                b.sort_unstable_by(compare_memkeys);
            })
        };
        let (p, r) = if rep % 2 == 0 {
            let p = pg();
            (p, rust())
        } else {
            let r = rust();
            (pg(), r)
        };
        let equal = a
            .iter()
            .zip(&b)
            .all(|(x, y)| btree::compare_tids(x.tuple.tid(), y.tuple.tid()) == 0)
            && a.windows(2)
                .all(|w| comparators.compare_entries(&w[0], &w[1]).is_lt());
        if rep != 0 {
            call.put_values(
                &[
                    Datum::from(rep),
                    p.0.into_datum().unwrap(),
                    r.0.into_datum().unwrap(),
                    encode.into_datum().unwrap(),
                    p.1.into_datum().unwrap(),
                    r.1.into_datum().unwrap(),
                    Datum::from(equal),
                ],
                &[false; 7],
            );
        }
        blocks.reset();
        cx.reset();
    }
    blocks.free();
    cx.delete();
    for t in tuples {
        t.free();
    }
    indexes.close();
    rel.close(NO_LOCK);
    Datum::from(0usize)
}

/// Positions `0..n` in `pattern`'s order; the shuffle is xorshift-driven
/// Fisher-Yates from `seed`.
fn order_of(n: usize, pattern: i32, seed: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..n).collect();
    match pattern {
        1 => {}
        2 => order.reverse(),
        _ => {
            let mut state = seed;
            for i in (1..n).rev() {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                order.swap(i, (state % (i as u64 + 1)) as usize);
            }
        }
    }
    order
}

/// The seconds `f` takes and the cores it keeps busy (cgroup CPU time).
fn measure(f: impl FnOnce()) -> (f64, f64) {
    let cpu = os::cgroup_cpu_secs();
    let start = Instant::now();
    f();
    let seconds = start.elapsed().as_secs_f64();
    (seconds, (os::cgroup_cpu_secs() - cpu) / seconds)
}
