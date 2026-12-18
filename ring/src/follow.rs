//! The merge phase's index builds: the order the processes take their jobs
//! in, and the leader of a pool following the builds as the workers finish
//! their jobs.  Nothing here calls into PostgreSQL.

/// For each build of `order` in turn: `wait` until `is_done` says its jobs
/// are done, then `after_build`.  Meanwhile `built` for each of the
/// `nbuilds` builds, once, as soon as it is seen done, in or out of `order`;
/// returns once every build is done.
pub fn follow_builds(
    nbuilds: usize,
    order: impl IntoIterator<Item = usize>,
    is_done: impl Fn(usize) -> bool,
    mut wait: impl FnMut(),
    mut after_build: impl FnMut(usize),
    mut built: impl FnMut(usize),
) {
    let mut seen = vec![false; nbuilds];
    let mut wait_for = |build: Option<usize>| loop {
        for (b, s) in seen.iter_mut().enumerate() {
            if !*s && is_done(b) {
                *s = true;
                built(b);
            }
        }
        if build.map_or(seen.iter().all(|&s| s), |b| seen[b]) {
            break;
        }
        wait();
    };
    for i in order {
        wait_for(Some(i));
        after_build(i);
    }
    wait_for(None);
}

/// The builds in the order their jobs are taken, place by place: a build of
/// `None` keeps its place; those of `Some(n)`, `n` ranges, fill the other
/// places, fewest ranges first, then by number.
pub fn order_builds(ranges: &[Option<usize>]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..ranges.len()).collect();
    let movable = || (0..ranges.len()).filter(|&b| ranges[b].is_some());
    let mut sorted: Vec<usize> = movable().collect();
    sorted.sort_by_key(|&b| ranges[b]);
    for (place, b) in movable().zip(sorted) {
        order[place] = b;
    }
    order
}
