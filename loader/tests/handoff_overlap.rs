//! A BUFFERED worker's hand-off (load.rs `Run::exchange`): the leader
//! inserts a request's rows and answers nothing the worker uses, so the
//! worker forms the rows of its next frame before it waits for the response
//! to its last request.  pg_mock/steps.rs records the order, and delays the
//! leader's first insert so that the first requests are still unanswered.
//!
//! The rows loaded stay those of the input order: LIMIT takes the same
//! rows, and a broken frame a worker reads past the limit before its
//! response comes does not fail the load, as the worker would not have read
//! it had it waited first.  tests/data/padded_numbers_bad_fourth.csv.seek.zst
//! is the rows 1 to 1250, padded with zeros to 40 characters, in five frames
//! (`1..1250 | each {|i| $i | into string | fill -a r -c '0' -w 40} |
//! zstdsep save --records-per-frame 250`, nushell's zstdsep plugin), with
//! the zstd magic of the fourth frame, at byte 615, zeroed: the second
//! worker's frames are the last three, and the leader reads the last one to
//! count the records.

mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;
use pg_mock::steps::{self, Step};

/// A BUFFERED load of tests/data/`input` with two workers and `more`: the
/// numbers the leader inserted, in ascending order, or the load's error,
/// and the workers' steps.
fn load(input: &str, more: &[&str]) -> (Result<Vec<i32>, String>, Vec<Vec<Step>>) {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(table(0));
    let input = format!("INPUT={}/tests/data/{input}", env!("CARGO_MANIFEST_DIR"));
    let mut options = vec![
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "WRITER=BUFFERED",
        "PARALLEL_WORKERS=2",
    ];
    options.extend_from_slice(more);
    let loaded = pg_mock::call::ppbl_load(&options);
    pg_mock::parallel::remove_segments();
    let rows = pg_mock::heap::inserted_values();
    let loaded = loaded.map(|_| rows).map_err(|e| e.message);
    (loaded, steps::of_workers())
}

fn a_limit_takes_the_same_rows_with_two_buffered_workers() {
    // both workers' first requests are in while the leader's first insert
    // waits: the leader picks the one in the input order
    steps::enable();
    let (loaded, _) = load("numbers.csv.seek.zst", &["LIMIT=300"]);
    assert_eq!(loaded, Ok((1..=300).collect::<Vec<_>>()));
}

fn a_bad_frame_past_the_limit_does_not_fail_the_load() {
    let input = "padded_numbers_bad_fourth.csv.seek.zst";
    let (loaded, _) = load(input, &[]);
    let error = loaded.expect_err("the fourth frame is broken");
    assert!(
        error.contains("could not decompress input frame 3"),
        "{error}"
    );
    // the second worker reads the fourth frame before the cut reaches it
    steps::enable();
    let (loaded, _) = load(input, &["LIMIT=300"]);
    assert_eq!(loaded, Ok((1..=300).collect::<Vec<_>>()));
}

fn a_buffered_worker_forms_its_next_rows_before_it_waits_for_a_response() {
    steps::enable();
    let (loaded, workers) = load("numbers.csv.seek.zst", &[]);
    assert_eq!(loaded, Ok((1..=1000).collect::<Vec<_>>()));
    assert_eq!(workers.len(), 2);
    for order in workers {
        let next = |step: Step, from: usize| {
            order[from..]
                .iter()
                .position(|&s| s == step)
                .map_or(order.len(), |at| from + at)
        };
        // from its first request (the latch set after rows) to its next sleep
        let sent = next(Step::Woke, next(Step::Formed, 0));
        let slept = next(Step::Waited, sent);
        assert!(
            order[sent..slept].contains(&Step::Formed),
            "no row formed between the first request and the sleep: {:?}",
            &order[sent..slept]
        );
    }
}

#[test]
fn a_buffered_worker_goes_on_while_the_leader_serves_its_request() {
    a_limit_takes_the_same_rows_with_two_buffered_workers();
    a_bad_frame_past_the_limit_does_not_fail_the_load();
    a_buffered_worker_forms_its_next_rows_before_it_waits_for_a_response();
}
