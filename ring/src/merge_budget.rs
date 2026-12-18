//! What a merge job merges first when its inputs' buffers outgrow the bytes
//! it may hold to read its runs (MERGE_RANGE_BYTES).

/// The most bytes of a run's record: a merge holds an input's current
/// record, as tuplesort's merge reads a tape through a buffer (256 KiB
/// there, a quarter here: MERGE_RANGE_BYTES of 32 MB holds 512 inputs').
pub const RECORD_BYTES: usize = 64 << 10;

/// One round of a job's merges ahead of its own, over its inputs `(writer,
/// buffer bytes, bytes)`: groups of one writer's inputs, each to be merged
/// into one input of a record's buffer before the caller asks again.  None
/// once the buffers fit `budget`, or when each writer is down to one input.
/// A writer's group is its inputs of the fewest bytes whose buffers fit
/// `budget`, two at least; the groups stop once the rest fit.
pub fn choose_premerge(inputs: &[(usize, u64, u64)], budget: u64) -> Vec<Vec<usize>> {
    let mut total: u64 = inputs.iter().map(|i| i.1).sum();
    let mut order: Vec<usize> = (0..inputs.len()).collect();
    order.sort_by_key(|&i| (inputs[i].0, inputs[i].2));
    let mut groups = Vec::new();
    for own in order.chunk_by(|&a, &b| inputs[a].0 == inputs[b].0) {
        if total <= budget {
            break;
        }
        let group: Vec<usize> = own
            .iter()
            .scan(0, |held, &i| {
                *held += inputs[i].1;
                (*held <= budget).then_some(i)
            })
            .collect();
        if group.len() >= 2 {
            total = total - group.iter().map(|&i| inputs[i].1).sum::<u64>() + RECORD_BYTES as u64;
            groups.push(group);
        }
    }
    groups
}
