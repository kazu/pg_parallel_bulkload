//! Restore worker input order within a group already ordered by physical TID.

pub fn input_order<T: Copy>(group: &mut [(usize, T)], output: &mut Vec<T>) {
    group.sort_by_key(|(worker, _)| *worker);
    output.clear();
    output.extend(group.iter().map(|(_, tid)| *tid));
}
