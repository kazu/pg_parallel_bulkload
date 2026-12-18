//! Probes for the worker pool (loader/tests/probe.sql): each worker reports
//! the state it inherited from the leader so the SQL can compare it with the
//! leader's own view.  Built with the `probe` feature only.

use std::mem::{align_of, size_of};

use pgrx::PgSqlErrorCode;

use std::cmp::Ordering;

use ppbl_ring::chunk_ids::{IdPool, RING_IDS};
use ppbl_ring::csv::Format;

use crate::keycmp::{KeyCompare, Keyed};
use crate::load::CsvFormat;
use crate::pg::bgworker::WorkerContext;
use crate::pg::btree::{self, IndexTuple, OldIndex};
use crate::pg::error;
use crate::pg::index::OpenIndexes;
use crate::pg::relation::{Rel, ACCESS_EXCLUSIVE_LOCK, ACCESS_SHARE_LOCK, NO_LOCK};
use crate::pg::srf::{self, Call, Datum};
use crate::pg::xact::{self, Oid, TimestampTz, TransactionId};
use crate::sample;
use crate::shm::{self, Pod};
use crate::worker_pool::{Pool, LIBRARY};

const SEARCH_PATH_LEN: usize = 256;

#[repr(C)]
struct Report {
    pid: i32,
    dbid: Oid,
    authenticated: Oid,
    session_user: Oid,
    current_user: Oid,
    xmin: TransactionId,
    xmin_again: TransactionId,
    xid: TransactionId,
    xact_ts: TimestampTz,
    opened_locked_table: bool,
    read_only: bool,
    search_path: [u8; SEARCH_PATH_LEN],
}

// SAFETY: repr(C), valid when zero, written by one worker before it reports DONE.
unsafe impl Pod for Report {}

#[repr(C)]
struct Shared {
    locked_table: Oid,
    fail_last_worker: bool,
}

// SAFETY: repr(C), valid when zero, written by the leader before launch.
unsafe impl Pod for Shared {}

const REPORTS_OFFSET: usize = size_of::<Shared>().next_multiple_of(align_of::<Report>());

fn shared_size(nworkers: usize) -> usize {
    REPORTS_OFFSET + nworkers * size_of::<Report>()
}

/// Worker entry point `ProbeLoadWorker`.
pub fn worker(ctx: &mut WorkerContext) {
    let (worker_number, nworkers, xid) = (ctx.worker_number, ctx.nworkers, ctx.xid);
    let extra = ctx.extra();
    let shared = shm::view::<Shared>(extra.sub(0, REPORTS_OFFSET).bytes());
    // this worker's own report, written before it reports DONE
    let reports = shm::view_slice_mut::<Report>(
        extra
            .sub(REPORTS_OFFSET, nworkers as usize * size_of::<Report>())
            .bytes_mut(),
        nworkers as usize,
    );
    let report = &mut reports[worker_number as usize];

    report.pid = xact::my_pid();
    report.dbid = xact::my_database_id();
    report.authenticated = xact::authenticated_user_id();
    report.session_user = xact::session_user_id();
    report.current_user = xact::user_id();
    report.xmin = xact::transaction_snapshot().xmin();
    report.xmin_again = xact::transaction_snapshot().xmin();
    report.xid = xid;
    report.xact_ts = xact::transaction_start_timestamp();
    report.read_only = xact::is_read_only();
    let search_path = xact::config_option(c"search_path");
    let n = search_path.len().min(SEARCH_PATH_LEN - 1);
    report.search_path[..n].copy_from_slice(&search_path.as_bytes()[..n]);
    report.search_path[n] = 0;

    // the leader holds AccessExclusiveLock; only a lock group member gets in
    Rel::open_table(shared.locked_table, ACCESS_SHARE_LOCK).close(ACCESS_SHARE_LOCK);
    report.opened_locked_table = true;

    if shared.fail_last_worker && worker_number == nworkers - 1 {
        error::raise(
            PgSqlErrorCode::ERRCODE_DIVISION_BY_ZERO,
            "probe failure requested",
        );
    }
}

/// `probe.load_workers(nworkers, table, sequence, fail_last_worker)`.
pub fn load_workers(call: Call) -> Datum {
    let nworkers: i32 = call.arg(0).expect("STRICT");
    let table: Oid = call.arg(1).expect("STRICT");
    let sequence: Oid = call.arg(2).expect("STRICT");
    let fail_last_worker: bool = call.arg(3).expect("STRICT");
    let nworkers = nworkers as usize;

    call.init_materialized();

    let rel = Rel::open_table(table, ACCESS_EXCLUSIVE_LOCK);
    let leader_xmin = xact::active_snapshot().xmin();
    let leader_xact_ts = xact::transaction_start_timestamp();

    let mut pool = Pool::create(nworkers, LIBRARY, "ProbeLoadWorker", shared_size(nworkers));
    let leader_xid = xact::current_xid();
    {
        let shared = shm::view_mut::<Shared>(pool.extra_mut());
        shared.locked_table = table;
        shared.fail_last_worker = fail_last_worker;
    }
    // the probe reports on every worker it asked for, as before the pool ran
    // with the ones registered
    pool.launch(nworkers, |_| Vec::new());
    pool.start();

    // the leader is not in parallel mode, so this must keep working
    let leader_nextval = xact::nextval(sequence, true);

    pool.wait_done();

    let reports = shm::view_slice::<Report>(
        pool.extra()
            .sub(REPORTS_OFFSET, nworkers * size_of::<Report>())
            .bytes(),
        nworkers,
    );
    for (i, report) in reports.iter().enumerate() {
        let search_path = std::ffi::CStr::from_bytes_until_nul(&report.search_path)
            .expect("NUL-terminated")
            .to_string_lossy();
        let values = [
            Datum::from(i as i32),
            Datum::from(report.pid),
            Datum::from(report.dbid.to_u32()),
            Datum::from(report.authenticated.to_u32()),
            Datum::from(report.session_user.to_u32()),
            Datum::from(report.current_user.to_u32()),
            Datum::from(report.xmin),
            Datum::from(report.xmin_again),
            Datum::from(report.xid),
            Datum::from(leader_xmin),
            Datum::from(leader_xid),
            Datum::from(report.xact_ts),
            Datum::from(leader_xact_ts),
            srf::text_datum(&search_path),
            Datum::from(report.opened_locked_table),
            Datum::from(report.read_only),
            Datum::from(leader_nextval),
        ];
        call.put_values(&values, &[false; 17]);
    }

    pool.stop();
    rel.close(NO_LOCK);
    Datum::from(0usize)
}

/// `probe_direct_load(table, path, filter, nworkers, extent_blocks, nslots,
/// slot_bytes, max_parse_errors)`: load a CSV file into a table with N
/// workers writing heap pages directly, optionally through a FILTER, so
/// direct.sql can check COMMIT visibility, ROLLBACK invisibility,
/// verify_heapam and the placement of the FILTER.
pub fn direct_load(call: Call) -> Datum {
    use crate::load::{self, CsvFormat, Options};
    let table: Oid = call.arg(0).expect("a table");
    let path: String = call.arg(1).expect("a path");
    let filter: Option<String> = call.arg(2);
    let nworkers: i32 = call.arg(3).expect("nworkers");
    let extent_blocks: i32 = call.arg(4).expect("extent_blocks");
    let nslots: i32 = call.arg(5).expect("nslots");
    let slot_bytes: i32 = call.arg(6).expect("slot_bytes");
    let max_parse_errors: i64 = call.arg(7).expect("max_parse_errors");
    call.init_materialized();
    let rel = Rel::open_table(table, ACCESS_EXCLUSIVE_LOCK);
    // LoadDirect with pg_bulkload's CSV defaults and no SKIP
    let opts = Options {
        inputs: vec![path.as_str().into()],
        path,
        filter,
        nworkers: nworkers as usize,
        merge_workers: nworkers as usize,
        sample_seed: 1,
        sample_fraction: 0.0,
        merge_range_bytes: crate::pg::memory::maintenance_work_mem_bytes(),
        sort_buffer_bytes: 0,
        run_records: 0,
        run_dir: None,
        index_extent_blocks: crate::options::INDEX_EXTENT_BLOCKS,
        verify_index_order: true,
        index_stats: false,
        affinity: false,
        extent_blocks: extent_blocks as u32,
        extent_claims: crate::options::EXTENT_CLAIMS,
        nslots: nslots as u32,
        slot_bytes: slot_bytes as u32,
        max_parse_errors,
        limit: i64::MAX,
        parse_badfile: None,
        csv: CsvFormat::defaults(),
        force_not_null: None,
        offset: 0,
        encoding: -1,
        check_constraints: false,
        binary: false,
        stride: 0,
        parser_params: Vec::new(),
        max_dup_errors: 0,
        on_duplicate: crate::bl::OnDuplicate::KeepNew,
        dup_badfile: None,
        writer: None,
    };
    let result = load::load_direct(&rel, &opts);
    let values = [
        Datum::from(result.rows as i64),
        Datum::from(result.first_block as i64),
        Datum::from(result.end_block as i64),
        Datum::from(result.leader_filter_rows as i64),
        Datum::from(result.parse_errors as i64),
    ];
    call.put_values(&values, &[false; 5]);
    rel.close(NO_LOCK);
    Datum::from(0usize)
}

/// `probe.nextval_in_parallel_mode(sequence)`: a leader that has entered
/// parallel mode (as it would with ParallelContext) cannot call nextval()
/// itself.  The error propagates to SQL; ExitParallelMode runs on the abort
/// path via the transaction state.
pub fn nextval_in_parallel_mode(call: Call) -> Datum {
    let sequence: Oid = call.arg(0).expect("STRICT");
    xact::enter_parallel_mode();
    let value = xact::nextval(sequence, true);
    xact::exit_parallel_mode();
    Datum::from(value)
}

/// `keycmp.index_order(table)`: for every B-tree index of the table, its
/// leaf entries read in index order (from the data file: the caller
/// checkpoints first), shuffled and sorted again with `KeyCompare`.  One row
/// per index: name, entries, whether the sort gave the index order back.
pub fn index_order(call: Call) -> Datum {
    let table: Oid = call.arg(0).expect("STRICT");
    call.init_materialized();
    leaf_entries(table, |index, entries| {
        // a fixed shuffle: the odd positions backwards, then the even ones
        let odd = entries.iter().copied().skip(1).step_by(2).rev();
        let mut shuffled: Vec<IndexTuple> = odd.chain(entries.iter().copied().step_by(2)).collect();
        let cmp = KeyCompare::new(index);
        shuffled.sort_unstable_by(|a, b| cmp.compare(*a, *b));
        let same = entries
            .iter()
            .zip(&shuffled)
            .all(|(a, b)| btree::compare_tids(a.tid(), b.tid()) == 0);
        let values = [
            srf::text_datum(&btree::relation_name(index)),
            Datum::from(entries.len() as i64),
            Datum::from(same),
        ];
        call.put_values(&values, &[false; 3]);
    });
    Datum::from(0usize)
}

/// Every B-tree index of `table` with its leaf entries in index order (read
/// from the data file: the caller checkpoints first), copied.
fn leaf_entries(table: Oid, mut each: impl FnMut(btree::IndexRel, &[IndexTuple])) {
    let rel = Rel::open_table(table, ACCESS_SHARE_LOCK);
    let indexes = OpenIndexes::open(&rel);
    for i in 0..indexes.count() {
        let index = indexes.index(i).expect("an open index");
        if !index.is_btree() {
            continue;
        }
        let (mut reader, _) = OldIndex::open(index, index.locator());
        let mut entries = Vec::new();
        while let Some(t) = reader.next_item() {
            entries.push(t.copy());
        }
        reader.close();
        each(index, &entries);
        for t in entries {
            t.free();
        }
    }
    indexes.close();
    rel.close(NO_LOCK);
}

/// `memkey.check(table)`: for every B-tree index of the table, whether its
/// keys are memcomparable (or why not) and, if so, over pairs of its leaf
/// entries (every neighbour, every pair of 500 spread over the index, and
/// 200,000 more drawn at random), how many disagree with its comparators:
/// in the order with the heap TID, in the order of the keys alone, or in
/// key equality and its NULL.
pub fn memkey_check(call: Call) -> Datum {
    let table: Oid = call.arg(0).expect("STRICT");
    call.init_materialized();
    leaf_entries(table, |index, entries| {
        let cmp = KeyCompare::new(index);
        let name = srf::text_datum(&btree::relation_name(index));
        // `attr` reads as PostgreSQL's own index_deform_tuple, in every index
        let desc = crate::pg::tuple::TupDesc::from_raw(crate::pg::index::descr_raw(index));
        for t in entries {
            for a in 1..=desc.natts() {
                let (ours, pg) = (t.attr(a, desc), t.attr_pg(a, desc));
                assert_eq!(
                    ours.map(|d| d.value()),
                    pg.map(|d| d.value()),
                    "index_getattr"
                );
            }
        }
        if let Some(why) = cmp.memkey_unavailable() {
            let zero = Datum::from(0usize);
            let values = [
                name,
                Datum::from(false),
                srf::text_datum(why),
                zero,
                zero,
                zero,
            ];
            call.put_values(&values, &[false, false, false, true, true, true]);
            return;
        }
        let keys: Vec<Vec<u8>> = entries
            .iter()
            .map(|t| {
                let mut k = Vec::new();
                cmp.memkey_of(*t, true, &mut k);
                k
            })
            .collect();
        // a new entry's keys, made from its values, are the same bytes
        let cx = crate::pg::memory::Context::create_bump(
            crate::pg::memory::Context::current(),
            c"memkey check",
        );
        let mut blocks = crate::pg::memory::Blocks::new(cx);
        let n = crate::pg::index::INDEX_MAX_KEYS as usize;
        let (mut values, mut isnull) = (vec![Datum::from(0usize); n], vec![false; n]);
        for (t, k) in entries.iter().zip(&keys) {
            t.deform(desc, &mut values, &mut isnull);
            let made = cmp.entry_keys(&values, &isnull, t.heap_tid(), &mut blocks, &mut Vec::new());
            assert_eq!(made, k.as_slice(), "an entry's keys from its values");
        }
        cx.delete();
        let key = |k: &[u8]| k[..k.len() - ppbl_ring::memkey::TID_LEN].to_vec();
        let n = entries.len();
        let mut pairs: Vec<(usize, usize)> = (1..n).map(|i| (i - 1, i)).collect();
        let spread: Vec<usize> = (0..n.min(500)).map(|i| i * n / n.min(500)).collect();
        for &a in &spread {
            pairs.extend(spread.iter().map(|&b| (a, b)));
        }
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..if n > 0 { 200_000 } else { 0 } {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            pairs.push(((x >> 33) as usize % n, (x >> 13) as usize % n));
        }
        let mismatches = pairs
            .iter()
            .filter(|&&(a, b)| {
                let (ta, tb) = (entries[a], entries[b]);
                let (ka, kb) = (&keys[a], &keys[b]);
                let equal = (key(ka) == key(kb)).then(|| ppbl_ring::memkey::has_null(ka));
                ka.cmp(kb) != cmp.compare(ta, tb)
                    || key(ka).cmp(&key(kb)) != cmp.compare_keys(ta, tb)
                    || equal != cmp.equal_keys(ta, tb)
            })
            .count();
        let values = [
            name,
            Datum::from(true),
            Datum::from(0usize),
            Datum::from(n as i64),
            Datum::from(pairs.len() as i64),
            Datum::from(mismatches as i64),
        ];
        call.put_values(&values, &[false, false, true, false, false, false]);
    });
    Datum::from(0usize)
}

/// `memkey.sorted(table, index_name)`: the heap TIDs of the index's leaf
/// entries in the order of their memcomparable keys (block, offset), for the
/// SQL to hold against ORDER BY.
pub fn memkey_sorted(call: Call) -> Datum {
    let table: Oid = call.arg(0).expect("STRICT");
    let wanted: String = call.arg(1).expect("STRICT");
    call.init_materialized();
    leaf_entries(table, |index, entries| {
        if btree::relation_name(index) != wanted {
            return;
        }
        let cmp = KeyCompare::new(index);
        let mut keyed: Vec<(Vec<u8>, IndexTuple)> = entries
            .iter()
            .rev()
            .map(|t| {
                let mut k = Vec::new();
                cmp.memkey_of(*t, true, &mut k);
                (k, *t)
            })
            .collect();
        keyed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for (k, (_, t)) in keyed.iter().enumerate() {
            let tid = t.heap_tid();
            let values = [
                Datum::from(k as i64),
                Datum::from(btree::block_number(tid) as i64),
                Datum::from(tid.ip_posid as i32),
            ];
            call.put_values(&values, &[false; 3]);
        }
    });
    Datum::from(0usize)
}

/// `memkey.check_order(table, index_name)`: VERIFY_INDEX_ORDER's check of
/// the index's second leaf entry followed by its first, which must raise.
pub fn memkey_check_order(call: Call) -> Datum {
    let table: Oid = call.arg(0).expect("STRICT");
    let wanted: String = call.arg(1).expect("STRICT");
    leaf_entries(table, |index, entries| {
        if btree::relation_name(index) == wanted {
            let cmp = KeyCompare::new(index);
            let mut prev = Vec::new();
            crate::merge::check_order(&cmp, index, &mut prev, Some(entries[1]), None, None);
            crate::merge::check_order(&cmp, index, &mut prev, Some(entries[0]), None, None);
        }
    });
    Datum::from(true)
}

/// `sample.boundaries(table, path, nranges, seed, range_bytes)`: the range
/// pivots of the table's B-tree indexes, sampled from the CSV file at `path`
/// with pg_bulkload's CSV defaults, `nranges` ranges at least and more when
/// `range_bytes` (0: no limit) cuts the largest index finer; one row per
/// pivot (index name, k from 1, the pivot's bytes), and whether the pivot
/// came back unchanged through a shared area of the size `sample::estimate`
/// gives.
pub fn sample_boundaries(call: Call) -> Datum {
    let table: Oid = call.arg(0).expect("STRICT");
    let path: String = call.arg(1).expect("STRICT");
    let nranges: i32 = call.arg(2).expect("STRICT");
    let seed: i64 = call.arg(3).expect("STRICT");
    let range_bytes: i64 = call.arg(4).expect("STRICT");
    let nranges = nranges as usize;
    // 0: the ranges asked for, no capacity cuts them further
    let range_bytes = if range_bytes > 0 {
        range_bytes as usize
    } else {
        usize::MAX
    };
    call.init_materialized();
    let rel = Rel::open_table(table, ACCESS_SHARE_LOCK);
    let csv = CsvFormat::defaults();
    let fmt = Format {
        delim: csv.delim,
        quote: csv.quote,
        escape: csv.escape,
        null: csv.null,
        tbl: csv.tbl,
    };
    let force_not_null = vec![false; rel.descr().natts()];
    let input = sample::Input {
        csv: &fmt,
        force_not_null: &force_not_null,
        null_string: c"",
        encoding: -1,
        check_constraints: false,
    };
    let (pivots, nranges) = sample::boundaries(
        &rel,
        &input,
        ppbl_ring::frames::FrameReader::open(&path)
            .ok()
            .map(ppbl_ring::frames::inputs::InputReader::from_reader),
        nranges,
        1,
        seed as u64,
        0.0,
        range_bytes,
    );
    let mut area = vec![0u8; sample::estimate(pivots.len(), nranges)];
    let region = shm::Region::from_slice(&mut area);
    sample::publish(region, nranges, &pivots);
    let indexes = OpenIndexes::open(&rel);
    for (i, ps) in pivots.iter().enumerate() {
        let back = sample::read(region, nranges, i);
        let round_trip =
            back.len() == ps.len() && back.iter().zip(ps).all(|(a, b)| a.image() == b.image());
        let name = btree::relation_name(indexes.index(i).expect("an open index"));
        for (k, p) in ps.iter().enumerate() {
            let values = [
                srf::text_datum(&name),
                Datum::from(k as i32 + 1),
                srf::bytea_datum(p.image()),
                Datum::from(round_trip),
            ];
            call.put_values(&values, &[false; 4]);
        }
    }
    indexes.close();
    rel.close(NO_LOCK);
    Datum::from(0usize)
}

/// `runs.roundtrip(table, nranges, buffer_bytes, duplicate)`: the entries of
/// every B-tree index of the table, read in index order and fed shuffled
/// into a sort buffer of `buffer_bytes` with the index's own quantiles as
/// pivots (`duplicate`: the first entry twice, for the unique check), then
/// merged back from the runs; one row per range: its runs and entries, and
/// whether the merge gave the index order back.
pub fn runs_roundtrip(call: Call) -> Datum {
    use crate::pg::index::INDEX_MAX_KEYS;
    use crate::pg::tuple::TupDesc;
    use crate::runs::{LocalDir, RunFiles, RunWriter};
    use crate::sortbuf::SortBuf;
    use crate::spool::unique_of;
    let table: Oid = call.arg(0).expect("STRICT");
    let nranges: i32 = call.arg(1).expect("STRICT");
    let buffer_bytes: i32 = call.arg(2).expect("STRICT");
    let duplicate: bool = call.arg(3).expect("STRICT");
    let nranges = nranges as usize;
    call.init_materialized();
    let rel = Rel::open_table(table, ACCESS_SHARE_LOCK);
    let indexes = OpenIndexes::open(&rel);
    let dir = LocalDir::create("probe", None);
    let mut writer = RunWriter::probe(dir.path());
    let mut originals: Vec<Vec<IndexTuple>> = Vec::new();
    let mut pivots: Vec<Vec<IndexTuple>> = Vec::new();
    for i in 0..indexes.count() {
        let index = indexes.index(i).expect("an open index");
        let mut entries = Vec::new();
        if index.is_btree() {
            let (mut reader, _) = OldIndex::open(index, index.locator());
            while let Some(t) = reader.next_item() {
                entries.push(t.copy());
            }
            reader.close();
        }
        let nkeyatts = btree::key_attributes(index);
        let desc = TupDesc::from_raw(crate::pg::index::descr_raw(index));
        pivots.push(
            (1..nranges)
                .filter(|_| !entries.is_empty())
                .map(|k| {
                    btree::truncate_tuple(desc, entries[k * entries.len() / nranges], nkeyatts)
                })
                .collect(),
        );
        originals.push(entries);
    }
    let fixed = sample::Pivots::Fixed(pivots);
    let mut values = [Datum::from(0usize); INDEX_MAX_KEYS as usize];
    let mut isnull = [false; INDEX_MAX_KEYS as usize];
    for (i, entries) in originals.iter().enumerate() {
        let index = indexes.index(i).expect("an open index");
        if !index.is_btree() {
            continue;
        }
        let desc = TupDesc::from_raw(crate::pg::index::descr_raw(index));
        let unique = index.is_unique().then(|| unique_of(index));
        let mut buf = SortBuf::new(i, index, buffer_bytes as usize, unique);
        // the odd positions backwards, then the even ones
        let odd = entries.iter().skip(1).step_by(2).rev();
        let shuffled = odd.chain(entries.iter().step_by(2));
        let first = entries.first().into_iter().filter(|_| duplicate);
        for t in shuffled.chain(first) {
            t.deform(desc, &mut values, &mut isnull);
            buf.add(&values, &isnull, t.tid(), &mut writer, &fixed);
        }
        buf.close(&mut writer, &fixed, false);
    }
    let files = RunFiles::local(writer.finish().expect("the local runs"), Vec::new());
    for (i, entries) in originals.iter().enumerate() {
        let index = indexes.index(i).expect("an open index");
        if !index.is_btree() {
            continue;
        }
        let cmp = KeyCompare::new(index);
        let unique = index.is_unique().then(|| unique_of(index));
        let mut merge = files.merge(i, 0..nranges, &cmp, unique);
        let mut in_order = true;
        let mut n = 0;
        while let Some(Keyed { tuple: t, .. }) = merge.next_entry() {
            in_order &= n < entries.len() && btree::compare_tids(t.tid(), entries[n].tid()) == 0;
            n += 1;
        }
        in_order &= n == entries.len();
        let name = btree::relation_name(index);
        for range in 0..nranges {
            let (runs, _) = files.slices(i, range);
            let mut count = 0;
            let mut one = files.merge(i, range..range + 1, &cmp, None);
            while one.next_entry().is_some() {
                count += 1;
            }
            let values = [
                srf::text_datum(&name),
                Datum::from(range as i32),
                Datum::from(runs as i64),
                Datum::from(count as i64),
                Datum::from(in_order),
            ];
            call.put_values(&values, &[false; 5]);
        }
    }
    files.close();
    indexes.close();
    rel.close(NO_LOCK);
    Datum::from(0usize)
}

/// `runs.stage2(table, k)`: the costs of the index phase one at a time on
/// the same entries, for every B-tree index of the table (notes/T5.md 10,
/// step 14): its entries read (as stored: no posting lists) and put in heap
/// order, the order the rows reach the loader's sort buffers, then sorted
/// in k buffers of equal size (`sort`), written as k
/// runs (`write`; the compression in it and the files' writes alone),
/// merged back (`merge`: the k-way merge with the runs' reads, which `read`
/// gives alone, their decompression included), and merged
/// again into the index's new file (`merge_build`: that whole pass, the
/// index rebuilt in place as one range's subtree would be).  One row per
/// index with the seconds of each.
pub fn stage2(call: Call) -> Datum {
    use crate::btbuild::WriteState;
    use crate::keycmp::Entry;
    use crate::merge::{self, ExtentWriter};
    use crate::options::INDEX_EXTENT_BLOCKS;
    use crate::pg::btree::InsertKey;
    use crate::pg::index::INDEX_MAX_KEYS;
    use crate::pg::memory::{Blocks, Context};
    use crate::pg::smgr::Smgr;
    use crate::pg::tuple::TupDesc;
    use crate::runs::{LocalDir, RunFiles, RunWriter};
    use crate::sortbuf::follows_run;
    use pgrx::IntoDatum;
    use std::time::Instant;
    let table: Oid = call.arg(0).expect("STRICT");
    let k: i32 = call.arg(1).expect("STRICT");
    let k = k.max(1) as usize;
    call.init_materialized();
    let rel = Rel::open_table(table, ACCESS_SHARE_LOCK);
    let indexes = OpenIndexes::open(&rel);
    let cx = Context::create_bump(Context::current(), c"stage2 entries");
    let mut blocks = Blocks::new(Context::current());
    let mut values = [Datum::from(0usize); INDEX_MAX_KEYS as usize];
    let mut isnull = [false; INDEX_MAX_KEYS as usize];
    let mut scratch = Vec::new();
    let secs = |from: Instant| from.elapsed().as_secs_f64();
    for i in 0..indexes.count() {
        let index = indexes.index(i).expect("an open index");
        if !index.is_btree() {
            continue;
        }
        let desc = TupDesc::from_raw(crate::pg::index::descr_raw(index));
        let cmp = KeyCompare::new(index);
        // the entries in index order, with their sort keys, copied into `cx`
        // (a bump context: nothing in it is freed one by one)
        let mut entries: Vec<Entry> = Vec::new();
        let (mut reader, _) = OldIndex::open(index, index.locator());
        while let Some(t) = reader.next_item() {
            let t = IndexTuple::at(cx.copy_bytes(t.image()));
            t.deform(desc, &mut values, &mut isnull);
            let keys = cmp.entry_keys(&values, &isnull, t.tid(), &mut blocks, &mut scratch);
            entries.push(cmp.entry(t, keys));
        }
        reader.close();
        // in heap order (by TID), as the rows reached the loader's sort buffers
        entries.sort_unstable_by(|a, b| btree::compare_tids(a.tuple.tid(), b.tuple.tid()).cmp(&0));
        let chunk = entries.len().div_ceil(k).max(1);
        let began = Instant::now();
        for c in entries.chunks_mut(chunk) {
            c.sort_unstable_by(|a, b| cmp.compare_entries(a, b));
        }
        let sort_secs = secs(began);
        let began = Instant::now();
        let dir = LocalDir::create("probe", None);
        let mut writer = RunWriter::probe(dir.path());
        let mut last: Option<&Entry> = None;
        for c in entries.chunks(chunk) {
            let follows = last.is_some_and(|l| follows_run(&cmp, false, l.keyed(), c[0].keyed()));
            writer.write_run_after(i, c, &[], follows);
            last = c.last();
        }
        let (compress, pwrite) = writer.write_times();
        let local = writer.finish().expect("the local runs");
        let write_secs = secs(began);
        let files = RunFiles::local(local, Vec::new());
        let (runs, _) = files.slices(i, 0);
        let began = Instant::now();
        {
            let mut merge = files.merge(i, 0..1, &cmp, None);
            while merge.next_entry().is_some() {}
        }
        let merge_secs = secs(began);
        let read_secs = files.read_time().as_secs_f64();
        // the index's new file from a second merge, as a range's job builds its
        // subtree (merge.rs build_range), the whole tree with its metapage here
        let began = Instant::now();
        btree::switch_to_new_relfilenumber(index);
        let locator = index.locator();
        let backend = btree::backend_of(index);
        let smgr = Smgr::open(locator, backend);
        smgr.zeroextend(0, 1); // the metapage's block, written last
        smgr.close();
        let total = merge::estimate(1, 0, 1, 1);
        let mut words = vec![0u64; total.div_ceil(8)];
        let region = shm::Region::from_raw(words.as_mut_ptr() as *mut u8, total);
        merge::init(region, 1, 0, 1, INDEX_EXTENT_BLOCKS, 1, true);
        merge::start_index(
            region,
            0,
            locator,
            None,
            false,
            None,
            btree::needs_wal(index),
        );
        {
            let mut merge = files.merge(i, 0..1, &cmp, None);
            let mut wstate = WriteState {
                heap: &rel,
                index,
                sink: ExtentWriter::open(region, 0, backend),
                inskey: InsertKey::make(index),
            };
            let mut state = None;
            wstate.load_from(
                || merge.next_entry().map(|e| e.tuple),
                index.is_unique(),
                &mut state,
            );
            wstate.upper_shutdown(&mut state);
            wstate.sink.close();
        }
        let merge_build_secs = secs(began);
        files.close();
        let name = btree::relation_name(index);
        let row = [
            srf::text_datum(&name),
            Datum::from(entries.len() as i64),
            Datum::from(runs as i32),
            sort_secs.into_datum().expect("a float8"),
            write_secs.into_datum().expect("a float8"),
            compress.as_secs_f64().into_datum().expect("a float8"),
            pwrite.as_secs_f64().into_datum().expect("a float8"),
            merge_secs.into_datum().expect("a float8"),
            read_secs.into_datum().expect("a float8"),
            merge_build_secs.into_datum().expect("a float8"),
        ];
        call.put_values(&row, &[false; 10]);
        blocks.reset();
        cx.reset();
    }
    blocks.free();
    cx.delete();
    indexes.close();
    rel.close(NO_LOCK);
    Datum::from(0usize)
}

/// `runs.extent_boundary(table)`: 32 pages written through an
/// `ExtentWriter` across the 1 GB segment boundary of a new file for the
/// table's first B-tree index (the file is sparse up to there; roll the
/// transaction back to keep the index).  smgrwritev takes a batch within
/// one segment only, so the writer must split there.  Returns the file's
/// blocks after the writes.
pub fn extent_boundary(call: Call) -> Datum {
    use crate::merge::{self, ExtentWriter};
    use crate::options::INDEX_EXTENT_BLOCKS;
    use crate::pg::smgr::Smgr;
    use std::sync::atomic::Ordering;
    let table: Oid = call.arg(0).expect("STRICT");
    let rel = Rel::open_table(table, ACCESS_SHARE_LOCK);
    let indexes = OpenIndexes::open(&rel);
    let index = (0..indexes.count())
        .map(|i| indexes.index(i).expect("an open index"))
        .find(|x| x.is_btree())
        .expect("a B-tree index");
    btree::switch_to_new_relfilenumber(index);
    let locator = index.locator();
    let backend = btree::backend_of(index);
    // the file up to 16 blocks before the boundary: a batch of 32 crosses it
    let before = pgrx::pg_sys::RELSEG_SIZE - 16;
    let smgr = Smgr::open(locator, backend);
    smgr.zeroextend(0, before as usize);
    smgr.close();
    let total = merge::estimate(1, 0, 1, 1);
    let mut words = vec![0u64; total.div_ceil(8)];
    let region = shm::Region::from_raw(words.as_mut_ptr() as *mut u8, total);
    merge::init(region, 1, 0, 1, INDEX_EXTENT_BLOCKS, 1, true);
    merge::start_index(
        region,
        0,
        locator,
        None,
        false,
        None,
        btree::needs_wal(index),
    );
    merge::build(region, 0)
        .next_block
        .store(before, Ordering::Relaxed);
    {
        let mut writer = ExtentWriter::open(region, 0, backend);
        for _ in 0..32 {
            let page = writer.get_buf();
            let blkno = writer.alloc_block();
            writer.write(blkno, page);
        }
        writer.close();
    }
    let blocks = btree::index_blocks(index);
    indexes.close();
    rel.close(NO_LOCK);
    Datum::from(blocks as i64)
}

/// `sample.below(table, index_name, pivot)`: of the index's leaf entries
/// (read from the data file: the caller checkpoints first), how many sort
/// below the pivot by `KeyCompare::compare_keys`, and how many there are.
pub fn fraction_below(call: Call) -> Datum {
    let table: Oid = call.arg(0).expect("STRICT");
    let name: String = call.arg(1).expect("STRICT");
    let image: Vec<u8> = call.arg(2).expect("STRICT");
    call.init_materialized();
    let rel = Rel::open_table(table, ACCESS_SHARE_LOCK);
    let indexes = OpenIndexes::open(&rel);
    let pivot = IndexTuple::from_image(&image);
    for i in 0..indexes.count() {
        let index = indexes.index(i).expect("an open index");
        if btree::relation_name(index) != name {
            continue;
        }
        let cmp = KeyCompare::new(index);
        let (mut reader, _) = OldIndex::open(index, index.locator());
        let (mut below, mut total) = (0i64, 0i64);
        while let Some(t) = reader.next_item() {
            total += 1;
            if cmp.compare_keys(t, pivot) == Ordering::Less {
                below += 1;
            }
        }
        reader.close();
        call.put_values(&[Datum::from(below), Datum::from(total)], &[false; 2]);
    }
    indexes.close();
    rel.close(NO_LOCK);
    Datum::from(0usize)
}

/// The ids of the OID ring the loads in this backend start with swept.
static SWEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `probe.leave_chunk_ids(n)`: the loads after it in this backend start with
/// the OID ring swept but for its last `n` free chunk_ids (`0`: out of free
/// chunk_ids at their first TOAST value).
pub fn leave_chunk_ids(call: Call) -> Datum {
    let n: i32 = call.arg(0).expect("STRICT");
    SWEPT.store(RING_IDS - n as u64, std::sync::atomic::Ordering::Relaxed);
    Datum::from(0usize)
}

/// `pool` swept already as `probe.leave_chunk_ids(n)` asked (toast_writer.rs
/// `ChunkIdSource::open`).
pub fn sweep_if_asked(mut pool: IdPool) -> IdPool {
    pool.swept = SWEPT.load(std::sync::atomic::Ordering::Relaxed);
    pool
}
