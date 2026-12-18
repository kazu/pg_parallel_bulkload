//! A run file written by `RunFileWriter` two ways, from the same runs (the
//! first a quarter of the others' size), each range one record: `compress`,
//! its bound taking every record, so one compression writes them all;
//! `append`, its bound twice the first run's largest range, which the later
//! runs outgrow, so they go on by one append (as a loader's file does once
//! an entry outgrows its frame).  Its `grown` asks for the file's size as
//! the loader's does.
use std::fs::File;
use std::path::{Path, PathBuf};

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use ppbl_ring::runfile::{default_level, RunFileWriter, RunReader};

const LEN: usize = 4;
const RANGES: usize = 64;
const ENTRY: usize = 16;

fn record(body: &[u8]) -> Vec<u8> {
    let mut r = Vec::with_capacity(LEN + body.len());
    r.extend_from_slice(&(body.len() as u32).to_le_bytes());
    r.extend_from_slice(body);
    r
}

/// The records of `runs` runs of `run_bytes` each, the first of a quarter of
/// that: a run's bitmap, then its ranges of sorted 16-byte entries (a block,
/// an offset, a t_info, a key), which a run file holds as they are
/// (MAXALIGNed, without sort keys).
fn records(runs: usize, run_bytes: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for run in 0..runs {
        let size = if run == 0 { run_bytes / 4 } else { run_bytes };
        let per = size / RANGES / ENTRY;
        out.push(record(&[0xff; RANGES / 8]));
        for range in 0..RANGES {
            let mut r = Vec::with_capacity(per * ENTRY);
            for i in 0..per {
                let tid = (run * per + i) as u64;
                let key = ((range as u64) << 40) | ((i as u64) << 8) | run as u64;
                r.extend_from_slice(&((tid / 291) as u32).to_le_bytes());
                r.extend_from_slice(&((tid % 291) as u16).to_le_bytes());
                r.extend_from_slice(&(ENTRY as u16).to_le_bytes());
                r.extend_from_slice(&key.to_be_bytes());
            }
            out.push(record(&r));
        }
    }
    out
}

/// The largest range of the runs in `records`.
fn largest(records: &[Vec<u8>]) -> usize {
    records.iter().map(|r| r.len() - LEN).max().unwrap()
}

/// `records` into a run file at `path` by `RunFileWriter` of `bound`, run by
/// run.
fn write(path: &Path, records: &[Vec<u8>], bound: usize) {
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .unwrap();
    let at = path.to_path_buf();
    let grown = move || std::fs::metadata(&at).map(|_| ());
    let mut w = RunFileWriter::create(file, bound, default_level(), grown).unwrap();
    for run in records.chunks(RANGES + 1) {
        let ranges = &run[1..];
        let bytes: Vec<u32> = ranges.iter().map(|r| (r.len() - LEN) as u32).collect();
        let entries = ranges
            .iter()
            .map(|r| r[LEN..].chunks(ENTRY).map(|e| (e, &[][..])));
        w.append_run(&bytes, &[1; RANGES], false, entries).unwrap();
    }
    w.finish().unwrap();
}

/// Every range of the file at `path` reads back as `records` holds it.
fn check(path: &Path, records: &[Vec<u8>], runs: usize) {
    let mut reader = RunReader::open(path).unwrap();
    assert_eq!(reader.runs(), runs);
    for run in 0..runs {
        for range in 0..RANGES {
            let want = &records[run * (RANGES + 1) + 1 + range][LEN..];
            assert_eq!(reader.bytes(run, range) as usize, want.len());
            let mut got = vec![0; want.len()];
            reader.read(run, range, &mut got).unwrap();
            assert_eq!(got, want);
        }
    }
}

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

fn bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("runfile");
    group.sample_size(10);
    for (runs, run_bytes) in [
        (16, 1 << 20),
        (128, 1 << 20),
        (16, 16 << 20),
        (2, 256 << 20),
    ] {
        let records = records(runs, run_bytes);
        let total: usize = records.iter().map(Vec::len).sum();
        group.throughput(Throughput::Bytes(total as u64));
        let case = format!("{runs}x{}MiB", run_bytes >> 20);
        let first = largest(&records[..RANGES + 1]);
        let ways = [("compress", 2 * largest(&records)), ("append", 2 * first)];
        for (name, bound) in ways {
            let path = dir().join(format!("runfile-{name}-{case}"));
            write(&path, &records, bound);
            check(&path, &records, runs);
            group.bench_with_input(BenchmarkId::new(name, &case), &records, |b, records| {
                b.iter(|| write(&path, records, bound))
            });
            std::fs::remove_file(&path).unwrap();
        }
    }
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
