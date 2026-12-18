//! What each process did, in order: the rows it formed (heap_form_tuple),
//! the latches of others it set (SetLatch) and its sleeps (WaitLatch), for
//! the order of a worker's hand-off (handoff_overlap.rs).  Once `enable` is
//! called, a process appends its steps to a file of its own in the data
//! directory, its working directory, and the leader's first heap_insert
//! waits FIRST_INSERT_DELAY: a worker's first request is then still
//! unanswered when the worker goes on.  Every row formed waits FORM_DELAY:
//! the rows a worker formed set a floor to its time converting
//! (stage_handoff.rs).

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// What a process did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// heap_form_tuple: a row formed
    Formed,
    /// SetLatch: another process woken
    Woke,
    /// WaitLatch: a sleep
    Waited,
}

/// How long the first heap_insert after `enable` waits.
pub const FIRST_INSERT_DELAY: Duration = Duration::from_millis(200);

static ENABLED: AtomicBool = AtomicBool::new(false);
static FIRST_INSERT: AtomicBool = AtomicBool::new(false);

/// Record the steps from now on, in this process and the workers it forks,
/// delay the next heap_insert and every heap_form_tuple.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
    FIRST_INSERT.store(true, Ordering::Relaxed);
}

/// heap_insert: the first after `enable` waits FIRST_INSERT_DELAY.
pub fn delay_first_insert() {
    if FIRST_INSERT.swap(false, Ordering::Relaxed) {
        std::thread::sleep(FIRST_INSERT_DELAY);
    }
}

/// How long each heap_form_tuple after `enable` waits.
pub const FORM_DELAY: Duration = Duration::from_micros(100);

/// heap_form_tuple: each after `enable` waits FORM_DELAY.
pub fn delay_form() {
    if ENABLED.load(Ordering::Relaxed) {
        std::thread::sleep(FORM_DELAY);
    }
}

/// Append `step` to this process's file, once `enable` is called.
pub fn record(step: Step) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("steps.{}", std::process::id()))
        .unwrap();
    writeln!(file, "{step:?}").unwrap();
}

/// The steps of every process but this one, each in its order.
pub fn of_workers() -> Vec<Vec<Step>> {
    let mine = format!("steps.{}", std::process::id());
    let mut steps = Vec::new();
    for entry in std::fs::read_dir(".").unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if !name.starts_with("steps.") || name == mine {
            continue;
        }
        let text = std::fs::read_to_string(&name).unwrap();
        let of_one = text.lines().map(|l| match l {
            "Formed" => Step::Formed,
            "Woke" => Step::Woke,
            "Waited" => Step::Waited,
            _ => panic!("a step {l:?} in {name}"),
        });
        steps.push(of_one.collect());
    }
    steps
}
