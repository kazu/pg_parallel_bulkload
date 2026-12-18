use ppbl_ring::blocks::Cutter;

/// A source that leaks zeroed blocks and records the sizes asked for.
fn source<'a>(asked: &'a mut Vec<usize>) -> impl FnMut(usize) -> &'static mut [u8] + 'a {
    move |n| {
        asked.push(n);
        Box::leak(vec![0u8; n].into_boxed_slice())
    }
}

/// `write` filling `n` bytes with `b`.
fn fill(n: usize, b: u8) -> impl FnOnce(&mut [u8]) -> usize {
    move |out| {
        out[..n].fill(b);
        n
    }
}

#[test]
fn cuts_follow_each_other_in_one_block() {
    let mut asked = Vec::new();
    let mut take = source(&mut asked);
    let mut c = Cutter::default();
    let a = c.cut(10, 64, &mut take, fill(10, 1)).as_ptr();
    let b = c.cut(20, 64, &mut take, fill(20, 2)).as_ptr();
    let d = c.cut(34, 64, &mut take, fill(34, 3));
    assert_eq!(d, [3; 34]);
    // SAFETY: all three lie in the one block of 64.
    assert_eq!(unsafe { a.add(10) }, b);
    assert_eq!(unsafe { b.add(20) }, d.as_ptr());
    drop(take);
    assert_eq!(asked, [64]);
}

#[test]
fn a_cut_keeps_what_was_written_and_leaves_the_rest_of_its_bound() {
    let mut asked = Vec::new();
    let mut take = source(&mut asked);
    let mut c = Cutter::default();
    let a = c.cut(40, 64, &mut take, fill(5, 1));
    assert_eq!(a, [1; 5]);
    let a = a.as_ptr();
    // the next cut starts after the 5 bytes written, not the 40 bound
    let b = c.cut(59, 64, &mut take, fill(59, 2));
    // SAFETY: both lie in the one block of 64.
    assert_eq!(unsafe { a.add(5) }, b.as_ptr());
    drop(take);
    assert_eq!(asked, [64]);
}

#[test]
fn a_bound_past_the_rest_takes_a_new_block() {
    let mut asked = Vec::new();
    let mut take = source(&mut asked);
    let mut c = Cutter::default();
    c.cut(60, 64, &mut take, fill(60, 1));
    // 4 bytes left: a bound of 5 takes a new block, though only 1 is written
    c.cut(5, 64, &mut take, fill(1, 2));
    // longer than a block: a block of its own length
    assert_eq!(c.cut(100, 64, &mut take, fill(100, 3)).len(), 100);
    drop(take);
    assert_eq!(asked, [64, 64, 100]);
}

#[test]
fn clear_takes_a_new_block_at_the_next_cut() {
    let mut asked = Vec::new();
    let mut take = source(&mut asked);
    let mut c = Cutter::default();
    c.cut(8, 64, &mut take, fill(8, 1));
    c.clear();
    c.cut(8, 64, &mut take, fill(8, 1));
    // nothing left: a cut of none takes nothing
    let mut none = Cutter::default();
    assert!(none.cut(0, 64, &mut take, fill(0, 1)).is_empty());
    drop(take);
    assert_eq!(asked, [64, 64]);
}
