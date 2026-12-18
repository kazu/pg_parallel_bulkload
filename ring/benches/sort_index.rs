//! One run's sort (`SortBuf::sort`, `compare_memkeys`) of each of the six
//! indexes of bench.packed (bench/schema.sql) over two layouts of the sort
//! buffer's entry.  Every key column is memcomparable (the varchar columns
//! are `COLLATE "C"`), so every index sorts by the prefix u64 then the
//! memcomparable key's bytes, in Rust; no comparison reaches PostgreSQL.
//! The rows are in the order a worker meets them: seq a running number (so
//! the PK arrives sorted), ts a second of 2020, key15/key14/key20 distinct
//! strings of alphanumerics at their full length, n1 an int4; all from one
//! xorshift sequence made here (bench/generate.c makes lowercase hex from
//! another sequence); the heap TID ascending.  The keys are `ppbl_ring::memkey`'s.
//! The layouts:
//!  - entry40: the loader's `keycmp::Entry` before the commit "keycmp:
//!    shrink a sort entry to 32 bytes": `datum1: Option<Datum>` (16), the
//!    tuple pointer (8), `keys: &[u8]` (16);
//!  - entry32: `datum1` a plain u64 (the key's prefix), the tuple pointer,
//!    `keys: &[u8]`.
//!
//! A run holds what the loader's budget holds (maintenance_work_mem = 64MB
//! over 6 indexes, `SortBuf::add`'s bytes an entry: maxalign(tuple) + 40 +
//! key; the same count for both layouts, so that only the layout differs).
//!
//! After the criterion groups the bench prints, for each index and layout,
//! one run's median sort time, the index's runs in a load of `ROWS` rows
//! (env `SORT_INDEX_ROWS`; the default is 1 GiB of bench.packed rows at
//! their full width, about 930 bytes a row) over 8 workers, and the seconds
//! its sorts take.

use std::cmp::Ordering;
use std::hint::black_box;
use std::time::Instant;

use criterion::{criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion, Throughput};
use ppbl_ring::memkey::{column_bound, key_prefix, tid_bytes, write_column, Column, Kind, Value};

/// rows per heap page of bench.packed (about 930-byte rows)
const ROWS_PER_BLOCK: u64 = 8;
/// maintenance_work_mem = 64MB over the 6 indexes (`resolve_sort_budget`)
const RUN_BUDGET: usize = 64 * 1024 * 1024 / 6;
/// the loader's entry before "keycmp: shrink a sort entry to 32 bytes"
const ENTRY_BYTES: usize = 40;
/// 1 GiB of full-width rows
const DEFAULT_ROWS: u64 = 1_150_000;
const WORKERS: u64 = 8;
const ALNUM: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// xorshift64, a fixed sequence
fn next(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

/// The rows of one run in arrival order.
struct Rows {
    seq: Vec<i64>,
    /// microseconds since 2000-01-01, as PostgreSQL's timestamp
    ts: Vec<i64>,
    n1: Vec<i32>,
    /// the strings of the three key columns, `len` bytes each
    key15: Vec<u8>,
    key14: Vec<u8>,
    key20: Vec<u8>,
}

fn alnum(state: &mut u64, len: usize, out: &mut Vec<u8>) {
    for _ in 0..len {
        out.push(ALNUM[(next(state) % ALNUM.len() as u64) as usize]);
    }
}

fn rows(n: usize) -> Rows {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    // 2020-01-01 in seconds since 2000-01-01
    let base_secs: i64 = 631_152_000;
    let mut r = Rows {
        seq: Vec::with_capacity(n),
        ts: Vec::with_capacity(n),
        n1: Vec::with_capacity(n),
        key15: Vec::with_capacity(n * 15),
        key14: Vec::with_capacity(n * 14),
        key20: Vec::with_capacity(n * 20),
    };
    for i in 0..n {
        let value = next(&mut state);
        r.seq.push(1 + i as i64);
        r.ts.push((base_secs + (value % 31_536_000) as i64) * 1_000_000);
        r.n1.push(next(&mut state) as i32);
        alnum(&mut state, 15, &mut r.key15);
        alnum(&mut state, 14, &mut r.key14);
        alnum(&mut state, 20, &mut r.key20);
    }
    r
}

// --- entry40: keycmp::Entry before "keycmp: shrink a sort entry to 32 bytes" ---

/// pgrx's Datum: a usize newtype, no niche
#[derive(Clone, Copy)]
struct Datum(usize);

#[derive(Clone, Copy)]
struct Entry40<'a> {
    datum1: Option<Datum>,
    tuple: *const u8,
    keys: &'a [u8],
}

/// `keycmp::compare_memkeys`
fn memkeys40(a: &Entry40, b: &Entry40) -> Ordering {
    let prefix = |e: &Entry40| e.datum1.map_or(0, |d| d.0);
    prefix(a).cmp(&prefix(b)).then_with(|| a.keys.cmp(b.keys))
}

// --- entry32: datum1 a plain u64 ------------------------------------------

#[derive(Clone, Copy)]
struct Entry32<'a> {
    datum1: u64,
    tuple: *const u8,
    keys: &'a [u8],
}

fn memkeys32(a: &Entry32, b: &Entry32) -> Ordering {
    a.datum1.cmp(&b.datum1).then_with(|| a.keys.cmp(b.keys))
}

struct Case {
    name: &'static str,
    /// maxalign(index tuple size): 8 of header and the key's bytes
    tuple_bytes: usize,
    /// the memcomparable key's bytes: marker, value (strings: + 2 of
    /// terminator), TID
    key_bytes: usize,
}

const CASES: [Case; 6] = [
    Case {
        name: "seq",
        tuple_bytes: 16,
        key_bytes: 15,
    },
    Case {
        name: "ts",
        tuple_bytes: 16,
        key_bytes: 15,
    },
    Case {
        name: "key15",
        tuple_bytes: 24,
        key_bytes: 24,
    },
    Case {
        name: "key14",
        tuple_bytes: 24,
        key_bytes: 23,
    },
    Case {
        name: "key20",
        tuple_bytes: 32,
        key_bytes: 29,
    },
    Case {
        name: "n1",
        tuple_bytes: 16,
        key_bytes: 11,
    },
];

/// One run's keys and the two layouts' entries, in arrival order.
impl Case {
    fn run_entries(&self) -> usize {
        RUN_BUDGET / (self.tuple_bytes + ENTRY_BYTES + self.key_bytes)
    }

    /// The memcomparable keys of the run's rows, one arena in arrival order.
    fn keys(&self, r: &Rows) -> Vec<u8> {
        let mut out = Vec::with_capacity(r.seq.len() * self.key_bytes);
        let mut buf = [0u8; 64];
        for i in 0..r.seq.len() {
            let (kind, value) = match self.name {
                "seq" => (Kind::Int8, Value::Int(r.seq[i])),
                "ts" => (Kind::Int8, Value::Int(r.ts[i])),
                "n1" => (Kind::Int4, Value::Int(r.n1[i].into())),
                "key15" => (Kind::Bytes, Value::Bytes(&r.key15[i * 15..(i + 1) * 15])),
                "key14" => (Kind::Bytes, Value::Bytes(&r.key14[i * 14..(i + 1) * 14])),
                "key20" => (Kind::Bytes, Value::Bytes(&r.key20[i * 20..(i + 1) * 20])),
                name => panic!("no key for {name}"),
            };
            let col = Column {
                kind,
                desc: false,
                nulls_first: false,
            };
            let out_buf = &mut buf[..column_bound(kind, 20)];
            let n = write_column(&col, value, out_buf);
            out.extend_from_slice(&out_buf[..n]);
            let block = (i as u64 / ROWS_PER_BLOCK) as u32;
            let offset = (i as u64 % ROWS_PER_BLOCK) as u16 + 1;
            out.extend_from_slice(&tid_bytes(block, offset, false));
        }
        assert_eq!(out.len(), r.seq.len() * self.key_bytes);
        out
    }

    /// The run's entries in both layouts, pointing into `keys`.
    fn entries<'a>(&self, keys: &'a [u8]) -> (Vec<Entry40<'a>>, Vec<Entry32<'a>>) {
        let n = keys.len() / self.key_bytes;
        let mut e40 = Vec::with_capacity(n);
        let mut e32 = Vec::with_capacity(n);
        for k in keys.chunks_exact(self.key_bytes) {
            let prefix = key_prefix(k);
            e40.push(Entry40 {
                datum1: Some(Datum(prefix as usize)),
                tuple: k.as_ptr(),
                keys: k,
            });
            e32.push(Entry32 {
                datum1: prefix,
                tuple: k.as_ptr(),
                keys: k,
            });
        }
        (e40, e32)
    }
}

/// The median of 5 sorts of `entries` by `sort`, in ms.
fn median_ms<E: Clone>(entries: &[E], mut sort: impl FnMut(&mut [E])) -> f64 {
    let mut took: Vec<f64> = (0..5)
        .map(|_| {
            let mut v = entries.to_vec();
            let t = Instant::now();
            sort(&mut v);
            black_box(&v);
            t.elapsed().as_secs_f64() * 1e3
        })
        .collect();
    took.sort_by(|a, b| a.partial_cmp(b).unwrap());
    took[2]
}

fn bench(c: &mut Criterion) {
    assert_eq!(std::mem::size_of::<Entry40>(), ENTRY_BYTES);
    assert_eq!(std::mem::size_of::<Entry32>(), 32);
    let rows_total: u64 = std::env::var("SORT_INDEX_ROWS")
        .ok()
        .map(|s| s.parse().expect("a row count"))
        .unwrap_or(DEFAULT_ROWS);
    let mut group = c.benchmark_group("sort_index");
    group.sample_size(20);
    // (index, entries, runs in the load, [ms of entry40, entry32])
    let mut summary = Vec::new();
    for case in &CASES {
        let keys = case.keys(&rows(case.run_entries()));
        let (e40, e32) = case.entries(&keys);
        let n = e40.len();
        group.throughput(Throughput::Elements(n as u64));
        let id = |layout: &str| BenchmarkId::new(format!("{}/{layout}", case.name), n);
        group.bench_with_input(id("entry40"), &e40, |b, e| {
            b.iter_batched(
                || e.clone(),
                |mut v| {
                    v.sort_unstable_by(memkeys40);
                    black_box(v)
                },
                BatchSize::LargeInput,
            )
        });
        group.bench_with_input(id("entry32"), &e32, |b, e| {
            b.iter_batched(
                || e.clone(),
                |mut v| {
                    v.sort_unstable_by(memkeys32);
                    black_box(v)
                },
                BatchSize::LargeInput,
            )
        });
        // the two orders agree
        let mut s40 = e40.clone();
        s40.sort_unstable_by(memkeys40);
        let mut s32 = e32.clone();
        s32.sort_unstable_by(memkeys32);
        for (a, b) in s40.iter().zip(&s32) {
            assert_eq!(a.tuple, b.tuple);
        }
        let ms = [
            median_ms(&e40, |v| v.sort_unstable_by(memkeys40)),
            median_ms(&e32, |v| v.sort_unstable_by(memkeys32)),
        ];
        let runs = (rows_total / WORKERS).div_ceil(n as u64) * WORKERS;
        summary.push((case.name, n, runs, ms));
    }
    group.finish();
    eprintln!(
        "sort_index: {rows_total} rows over {WORKERS} workers; one run's sort (ms) and the load's (s), by layout:"
    );
    eprintln!(
        "{:>8} {:>8} {:>5} | {:>8} {:>8} | {:>7} {:>7}",
        "index", "entries", "runs", "40 ms", "32 ms", "40 s", "32 s"
    );
    let mut total = [0.0f64; 2];
    for (name, n, runs, ms) in &summary {
        let s: Vec<f64> = ms.iter().map(|m| m * *runs as f64 / 1e3).collect();
        for (t, v) in total.iter_mut().zip(&s) {
            *t += v;
        }
        eprintln!(
            "{name:>8} {n:>8} {runs:>5} | {:>8.3} {:>8.3} | {:>7.3} {:>7.3}",
            ms[0], ms[1], s[0], s[1]
        );
    }
    eprintln!(
        "{:>8} {:>8} {:>5} | {:>8} {:>8} | {:>7.3} {:>7.3}",
        "sum", "", "", "", "", total[0], total[1]
    );
}

criterion_group!(benches, bench);
criterion_main!(benches);
