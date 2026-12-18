//! Local index-run benchmark, built only with the `probe` feature.

use crate::pg::memory::Context;
use crate::pg::os;
use crate::pg::relation::{Rel, ACCESS_SHARE_LOCK, NO_LOCK};
use crate::pg::srf::Call;
use crate::pg::tuple::Datum;
use crate::pg::xact::Oid;
use crate::runs;
use crate::sample::Pivots;
use crate::shm;
use crate::spool::{self, IndexSpools};
use pgrx::IntoDatum;
use ppbl_ring::runfile;
use std::num::NonZeroUsize;
use std::time::Instant;

/// Entry: resident heap tuples. Exit: sorted index runs (or the last run
/// retained in memory, as in a single-process load). Reading the fixture and
/// constructing the spools are outside the timed interval.
pub fn index_runs(call: Call) -> Datum {
    let table: Oid = call.arg(0).expect("STRICT");
    let records: i32 = call.arg(1).expect("STRICT");
    let records = NonZeroUsize::new(records.max(1) as usize).expect("positive");
    call.init_materialized();
    let rel = Rel::open_table(table, ACCESS_SHARE_LOCK);
    let cx = Context::create(Context::current(), c"index-run fixture");
    let switched = cx.switch_to();
    let tuples = rel.copy_heap_tuples();
    drop(switched);
    let mut words = vec![0u64; spool::estimate_shared(1, 0).div_ceil(8)];
    let region = shm::Region::from_raw(words.as_mut_ptr() as *mut u8, words.len() * 8);
    let dir = runs::LocalDir::create("bench", None);
    spool::init_shared(
        region,
        &rel,
        1,
        None,
        0,
        0,
        dir.path(),
        0,
        runfile::default_level(),
    );
    let mut spools = IndexSpools::open(&rel, region, None, 1, 0, Pivots::Fixed(Vec::new()));
    let cpu = os::cgroup_cpu_secs();
    let began = Instant::now();
    for run in ppbl_ring::run::plan_runs(0..tuples.len(), 1, tuples.len() as u64, records) {
        let chunk = &tuples[run.frames.clone()];
        spools.begin_run(chunk.len());
        for &tuple in chunk {
            spools.spool(tuple);
        }
        if run.frames.end < tuples.len() {
            spools.flush_run();
        }
    }
    let files = spools.close().expect("local run files");
    let seconds = began.elapsed().as_secs_f64();
    let cores = (os::cgroup_cpu_secs() - cpu) / seconds;
    let stats = spool::run_stats(region, 1);
    call.put_values(
        &[
            Datum::from(tuples.len() as i64),
            seconds.into_datum().expect("float8"),
            cores.into_datum().expect("float8"),
            stats.spool_secs.into_datum().expect("float8"),
            stats.sort_secs.into_datum().expect("float8"),
            // the runs written, their compression included
            stats.run_write_secs.into_datum().expect("float8"),
            Datum::from(stats.raw_bytes as i64),
        ],
        &[false; 7],
    );
    files.close();
    drop(dir);
    cx.delete();
    rel.close(NO_LOCK);
    Datum::from(0usize)
}
