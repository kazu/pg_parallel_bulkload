use std::num::NonZeroUsize;

use ppbl_ring::run::{choose_run_frames, plan_runs, Run};

#[test]
fn resolves_the_existing_budget_once() {
    assert_eq!(choose_run_frames(100, 7).get(), 14);
    assert_eq!(choose_run_frames(100, 101).get(), 1);
    assert_eq!(choose_run_frames(0, 0).get(), 1);
}

#[test]
fn ends_at_the_last_record_not_the_full_frame_capacity() {
    let runs: Vec<_> = plan_runs(0..5, 10, 43, NonZeroUsize::new(2).unwrap()).collect();
    assert_eq!(
        runs,
        [
            Run {
                frames: 0..2,
                records: 0..20
            },
            Run {
                frames: 2..4,
                records: 20..40
            },
            Run {
                frames: 4..5,
                records: 40..43
            }
        ]
    );
}

#[test]
fn starts_at_the_workers_first_frame() {
    let runs: Vec<_> = plan_runs(3..8, 7, 53, NonZeroUsize::new(3).unwrap()).collect();
    assert_eq!(
        runs,
        [
            Run {
                frames: 3..6,
                records: 21..42
            },
            Run {
                frames: 6..8,
                records: 42..53
            }
        ]
    );
}

#[test]
fn empty_share_has_no_run() {
    assert_eq!(
        plan_runs(0..0, 0, 0, NonZeroUsize::new(1).unwrap()).count(),
        0
    );
    assert_eq!(
        plan_runs(7..7, 9, 63, NonZeroUsize::new(1).unwrap()).count(),
        0
    );
}

#[test]
fn every_partition_covers_its_input_exactly_once() {
    for frames in 1..12 {
        for per_frame in 1..8 {
            for tail in 1..=per_frame {
                let total = (frames as u64 - 1) * per_frame + tail;
                for workers in 1..16 {
                    for k in 1..16 {
                        let mut next_frame = 0;
                        let mut next_record = 0;
                        for w in 0..workers {
                            let share = frames * w / workers..frames * (w + 1) / workers;
                            for run in
                                plan_runs(share, per_frame, total, NonZeroUsize::new(k).unwrap())
                            {
                                assert_eq!(run.frames.start, next_frame);
                                assert_eq!(run.records.start, next_record);
                                assert!(!run.frames.is_empty());
                                assert!(run.frames.len() <= k);
                                assert!(
                                    run.records.end - run.records.start <= k as u64 * per_frame
                                );
                                next_frame = run.frames.end;
                                next_record = run.records.end;
                            }
                        }
                        assert_eq!(next_frame, frames);
                        assert_eq!(next_record, total);
                    }
                }
            }
        }
    }
}

#[test]
fn run_records_round_up_to_whole_frames() {
    use ppbl_ring::run::frames_for_records;
    assert_eq!(frames_for_records(11_500, 1_150).get(), 10);
    assert_eq!(frames_for_records(11_501, 1_150).get(), 11);
    assert_eq!(frames_for_records(1, 1_150).get(), 1);
    assert_eq!(frames_for_records(5, 0).get(), 5);
}

#[test]
fn a_run_follows_the_one_before_only_past_its_last_entry() {
    use ppbl_ring::run::follows;
    use std::cmp::Ordering::{Equal, Greater, Less};
    assert!(follows(Less, false, false));
    // equal keys, a later TID
    assert!(follows(Less, false, true));
    assert!(!follows(Equal, false, false));
    assert!(!follows(Greater, false, false));
    assert!(!follows(Greater, true, false));
}

#[test]
fn a_unique_index_run_does_not_follow_at_equal_keys() {
    use ppbl_ring::run::follows;
    use std::cmp::Ordering::Less;
    assert!(follows(Less, true, false));
    assert!(!follows(Less, true, true));
}
