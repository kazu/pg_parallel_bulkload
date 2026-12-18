use ppbl_ring::stage::{
    add_index_time, index_secs, index_times_line, offsets_line, CpuStat, IndexNs, TrailerLayout,
};

#[test]
fn offsets_are_seconds_from_the_start_in_the_order_given() {
    let from = 1_000_000_000_000;
    let at = [from + 473_000_000, from + 481_600_000, from];
    assert_eq!(offsets_line(from, &at), "+0.473 +0.482 +0.000");
}

#[test]
fn a_stamp_before_the_start_is_negative_and_a_missing_one_is_a_dash() {
    let from = 2_000_000_000;
    assert_eq!(offsets_line(from, &[from - 250_000_000, 0]), "-0.250 -");
    assert_eq!(offsets_line(from, &[]), "");
}

fn ns(sort_ns: u64, run_write_ns: u64) -> IndexNs {
    IndexNs {
        sort_ns,
        run_write_ns,
    }
}

#[test]
fn every_index_is_summed_over_the_processes_past_the_thirty_second() {
    let a: Vec<IndexNs> = (0..40).map(|i| ns(i * 1_000_000, 500_000_000)).collect();
    let b: Vec<IndexNs> = (0..40).map(|_| ns(250_000_000, 0)).collect();
    let secs = index_secs(40, [a.as_slice(), b.as_slice()]);
    assert_eq!(secs.len(), 40);
    assert_eq!(secs[0], (0.25, 0.5));
    assert_eq!(secs[39], (0.039 + 0.25, 0.5));
}

#[test]
fn without_index_stats_no_index_is_timed() {
    assert!(index_secs(0, [&[][..], &[][..]]).is_empty());
    assert_eq!(index_times_line(&[], |i| i.to_string()), "");
}

#[test]
fn the_line_names_every_index_in_index_order() {
    let names = ["pk", "ts"];
    assert_eq!(
        index_times_line(&[(0.12, 0.34), (0.2, 0.41)], |i| names[i].to_string()),
        "pk 0.120/0.340, ts 0.200/0.410"
    );
    let secs = vec![(0.0, 0.0); 40];
    let line = index_times_line(&secs, |i| format!("i{i}"));
    assert_eq!(line.split(", ").count(), 40);
    assert!(line.ends_with("i39 0.000/0.000"));
}

#[test]
fn the_trailers_lie_one_after_another_their_index_times_after_their_totals() {
    let layout = TrailerLayout {
        head: 56,
        stat_indexes: 40,
    };
    assert_eq!(layout.bytes(), 56 + 40 * 16);
    assert_eq!(layout.trailer(0), 0..696);
    for w in 0..16 {
        assert_eq!(layout.trailer(w).end, layout.trailer(w + 1).start);
        assert_eq!(layout.trailer(w).len(), layout.bytes());
    }
    assert_eq!(layout.index_times(), 56..696);
}

#[test]
fn without_index_stats_a_trailer_is_its_totals_alone() {
    let layout = TrailerLayout {
        head: 56,
        stat_indexes: 0,
    };
    assert_eq!(layout.bytes(), 56);
    assert_eq!(layout.trailer(3), 168..224);
    assert!(layout.index_times().is_empty());
}

#[test]
fn each_index_gathers_its_own_times_and_one_not_kept_apart_is_dropped() {
    let mut times = vec![IndexNs::default(); 3];
    add_index_time(&mut times, 0, 5, 0);
    add_index_time(&mut times, 0, 7, 0);
    add_index_time(&mut times, 2, 0, 11);
    add_index_time(&mut times, 3, 100, 0);
    add_index_time(&mut times, 40, 0, 100);
    let got: Vec<(u64, u64)> = times.iter().map(|x| (x.sort_ns, x.run_write_ns)).collect();
    assert_eq!(got, vec![(12, 0), (0, 0), (0, 11)]);
    // without INDEX_STATS no index is kept apart
    add_index_time(&mut [], 0, 1, 1);
}

fn cpu_stat(usage_usec: u64, nr_throttled: u64, throttled_usec: u64) -> CpuStat {
    CpuStat {
        usage_usec,
        nr_throttled,
        throttled_usec,
    }
}

#[test]
fn a_cpu_stat_under_a_cpu_limit_has_the_usage_and_the_throttle() {
    let text = "usage_usec 51000000\nuser_usec 40000000\nsystem_usec 11000000\n\
                nr_periods 300\nnr_throttled 20\nthrottled_usec 670000\n\
                nr_bursts 0\nburst_usec 0\n";
    assert_eq!(CpuStat::parse(text), cpu_stat(51_000_000, 20, 670_000));
}

#[test]
fn a_cpu_stat_without_the_cpu_controller_has_the_usage_and_no_throttle() {
    let text = "usage_usec 1234\nuser_usec 1000\nsystem_usec 234\n";
    assert_eq!(CpuStat::parse(text), cpu_stat(1234, 0, 0));
}

#[test]
fn an_empty_cpu_stat_or_one_of_no_numbers_is_zero() {
    assert_eq!(CpuStat::parse(""), CpuStat::default());
    let text = "usage_usec x\nnr_throttled -1\nthrottled_usec \n";
    assert_eq!(CpuStat::parse(text), CpuStat::default());
}
