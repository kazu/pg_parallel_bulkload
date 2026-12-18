use ppbl_ring::merge_budget::{choose_premerge, room, share_left, RECORD_BYTES};

const C: u64 = RECORD_BYTES as u64;

/// Writer `w`'s inputs of a record's buffer each, with these bytes.
fn inputs_of(w: usize, bytes: &[u64]) -> Vec<(usize, u64, u64)> {
    bytes.iter().map(|&b| (w, C, b)).collect()
}

/// Each round's groups replaced by the input they merge into, until none
/// is left: the inputs left and the rounds taken.
fn premerge_all(
    mut inputs: Vec<(usize, u64, u64)>,
    budget: u64,
) -> (Vec<(usize, u64, u64)>, usize) {
    let mut rounds = 0;
    loop {
        let groups = choose_premerge(&inputs, budget);
        if groups.is_empty() {
            return (inputs, rounds);
        }
        rounds += 1;
        let merged: Vec<_> = groups
            .iter()
            .map(|g| (inputs[g[0]].0, C, g.iter().map(|&i| inputs[i].2).sum()))
            .collect();
        let mut gone: Vec<usize> = groups.concat();
        gone.sort_unstable();
        for i in gone.into_iter().rev() {
            inputs.remove(i);
        }
        inputs.extend(merged);
    }
}

#[test]
fn inputs_within_the_budget_merge_as_they_are() {
    let inputs = [inputs_of(0, &[10, 20]), inputs_of(1, &[30, 40])].concat();
    assert!(choose_premerge(&inputs, 4 * C).is_empty());
}

#[test]
fn a_writers_512_inputs_of_full_records_merge_as_they_are_in_32_mib() {
    // a range of a process's 512 runs at maintenance_work_mem's 32 MB
    let inputs = inputs_of(0, &[1; 512]);
    assert!(choose_premerge(&inputs, 32 << 20).is_empty());
}

#[test]
fn a_writer_merges_its_smallest_inputs_that_fit_the_budget() {
    // 8 buffers over a budget of 4: writer 0's four smallest, then writer 1's two
    let inputs = [
        inputs_of(0, &[60, 10, 50, 20, 40, 30]),
        inputs_of(1, &[5, 7]),
    ]
    .concat();
    assert_eq!(
        choose_premerge(&inputs, 4 * C),
        vec![vec![1, 3, 5, 4], vec![6, 7]]
    );
}

#[test]
fn the_groups_stop_once_the_rest_fits() {
    // writer 0's group leaves 3 buffers: writer 1's two inputs stay
    let inputs = [inputs_of(0, &[1, 2, 3, 4]), inputs_of(1, &[5, 6])].concat();
    assert_eq!(choose_premerge(&inputs, 4 * C), vec![vec![0, 1, 2, 3]]);
}

#[test]
fn writers_down_to_one_input_each_merge_no_further() {
    let inputs = [inputs_of(0, &[1]), inputs_of(1, &[2]), inputs_of(2, &[3])].concat();
    assert!(choose_premerge(&inputs, 2 * C).is_empty());
}

#[test]
fn rounds_replacing_the_groups_end_within_the_budget() {
    let bytes: Vec<u64> = (1..=20).map(|b| b * 7 % 23).collect();
    let inputs = [
        inputs_of(0, &bytes),
        inputs_of(1, &bytes),
        inputs_of(2, &bytes),
    ]
    .concat();
    let (left, rounds) = premerge_all(inputs, 4 * C);
    assert!(rounds > 0);
    assert!(left.iter().map(|i| i.1).sum::<u64>() <= 4 * C);
    assert_eq!(
        left.iter().map(|i| i.2).sum::<u64>(),
        3 * bytes.iter().sum::<u64>()
    );
}

#[test]
fn rounds_past_the_budget_at_one_input_a_writer_end_there() {
    // 5 writers' records outgrow a budget of 4: each ends with one input
    let inputs: Vec<_> = (0..5).flat_map(|w| inputs_of(w, &[3, 1, 2])).collect();
    let (left, _) = premerge_all(inputs, 4 * C);
    let mut writers: Vec<usize> = left.iter().map(|i| i.0).collect();
    writers.sort_unstable();
    assert_eq!(writers, vec![0, 1, 2, 3, 4]);
}

/// The rooms of a range's inputs of these `largest` records within
/// `budget`, as `Merge::open_inputs` gives them.
fn rooms_of(largest: &[usize], budget: usize) -> Vec<usize> {
    let share = share_left(largest.iter().copied(), budget);
    largest.iter().map(|&l| room(l, share)).collect()
}

#[test]
fn a_streamed_inputs_room_is_its_record_and_a_share_of_what_they_leave() {
    // 32 inputs of a record in 32 MiB: 960 KiB left each, a room of 1 MiB
    assert_eq!(rooms_of(&[RECORD_BYTES; 32], 32 << 20), [1 << 20; 32]);
    // 1,000 inputs of a record pass it: nothing left
    assert_eq!(share_left([RECORD_BYTES; 1000].into_iter(), 32 << 20), 0);
    // records 8-byte aligned up (3 of 104), what they leave aligned down
    assert_eq!(rooms_of(&[100, 100, 100], 1000), [328; 3]);
}

#[test]
fn unequal_records_take_rooms_within_the_budget_or_their_records() {
    // a record of 64 KiB and 15 of 1 KiB within 128 KiB: a sixteenth of the
    // budget for each 1 KiB would take 184 KiB
    let mut largest = vec![1 << 10; 15];
    largest.push(RECORD_BYTES);
    let budget = 128 << 10;
    let rooms = rooms_of(&largest, budget);
    let held: usize = largest.iter().sum();
    assert!(rooms.iter().sum::<usize>() <= budget.max(held), "{rooms:?}");
    assert!(rooms.iter().zip(&largest).all(|(r, l)| r >= l), "{rooms:?}");
    // records past the budget: each room its record alone
    assert_eq!(rooms_of(&[RECORD_BYTES; 3], budget), [RECORD_BYTES; 3]);
}
