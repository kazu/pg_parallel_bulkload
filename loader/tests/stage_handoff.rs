//! The stage line's times of the hand-off between the workers and the
//! leader (load.rs `report_stages`): what the leader spent serving the
//! workers' requests and sleeping for want of one, its own CPU time, what
//! the workers spent converting, putting their requests in the exchange and
//! waiting for the responses, and the container's throttled time.  The
//! workers' sums reach the leader's LOG through the shared area, a request
//! a frame at least; a single process hands nothing off.  The throttle read
//! here is the test host's cgroup's: its parsing is ring's
//! (ring/tests/stage.rs).  The line also carries the leader's opening of
//! the input, a time either way.

mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;

/// The items the hand-off adds to the stage line, and the numbers of each:
/// a time, and a count in parentheses.
const HANDOFF: [(&str, usize); 7] = [
    ("leader serve ", 2),
    ("leader wait ", 2),
    ("leader cpu ", 1),
    ("workers convert ", 1),
    ("request copy ", 1),
    ("response wait ", 2),
    ("throttled ", 2),
];

/// The stage line of a BUFFERED load of the numbers with `workers`, and the
/// rows the workers formed once pg_mock::steps is enabled.
fn stage_line(workers: &str) -> (String, usize) {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(table(0));
    let input = format!(
        "INPUT={}/tests/data/numbers.csv.seek.zst",
        env!("CARGO_MANIFEST_DIR")
    );
    let options = [
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "WRITER=BUFFERED",
        workers,
    ];
    pg_mock::elog::take_reports();
    if let Err(error) = pg_mock::call::ppbl_load(&options) {
        panic!("the load failed: {}", error.message);
    }
    pg_mock::parallel::remove_segments();
    let all: Vec<i32> = (1..=1000).collect();
    assert_eq!(pg_mock::heap::inserted_values(), all, "{workers}");
    let formed = pg_mock::steps::of_workers()
        .iter()
        .flatten()
        .filter(|&&step| step == pg_mock::steps::Step::Formed)
        .count();
    (pg_mock::elog::stage_line(), formed)
}

/// The numbers of `line` from `label` up to the next `,` or `;`.
fn numbers(line: &str, label: &str) -> Vec<f64> {
    let at = line
        .find(label)
        .unwrap_or_else(|| panic!("no {label:?} in {line}"));
    line[at + label.len()..]
        .split([',', ';'])
        .next()
        .unwrap()
        .split([' ', '(', ')'])
        .filter_map(|w| w.parse().ok())
        .collect()
}

#[test]
fn the_workers_requests_and_the_leaders_serving_reach_the_stage_line() {
    // the leader's first insert waits FIRST_INSERT_DELAY: its serving takes
    // that long, and a worker waits for that response; each row a worker
    // forms waits FORM_DELAY while the worker converts
    pg_mock::steps::enable();
    let (line, formed) = stage_line("PARALLEL_WORKERS=2");
    let input = numbers(&line, "input ");
    assert!(input.len() == 1 && input[0] >= 0.0, "{line}");
    for (label, n) in HANDOFF {
        let got = numbers(&line, label);
        assert_eq!(got.len(), n, "{label}: {line}");
        assert!(got.iter().all(|&x| x >= 0.0), "{label}: {line}");
    }
    let frames = numbers(&line, "frames ")[0];
    let served = numbers(&line, "leader serve ")[1];
    let sent = numbers(&line, "response wait ")[1];
    assert_eq!(
        served, sent,
        "the requests served are the ones sent: {line}"
    );
    assert!(sent >= frames, "a request a frame at least: {line}");
    let delay = pg_mock::steps::FIRST_INSERT_DELAY.as_secs_f64();
    assert!(numbers(&line, "leader serve ")[0] >= delay, "{line}");
    assert!(numbers(&line, "response wait ")[0] > 0.0, "{line}");
    // in milliseconds: the line rounds to them, the floor truncated to them
    let converting = (numbers(&line, "workers convert ")[0] * 1e3).round() as u128;
    let forming = pg_mock::steps::FORM_DELAY * formed as u32;
    assert!(formed > 0, "the workers formed no row: {line}");
    assert!(
        converting >= forming.as_millis(),
        "{formed} rows formed: {line}"
    );

    // one process: no requests, no waits
    let (line, _) = stage_line("PARALLEL_WORKERS=1");
    let input = numbers(&line, "input ");
    assert!(input.len() == 1 && input[0] >= 0.0, "{line}");
    for label in ["leader serve ", "leader wait ", "response wait "] {
        assert_eq!(numbers(&line, label), [0.0, 0.0], "{label}: {line}");
    }
    assert_eq!(numbers(&line, "request copy "), [0.0], "{line}");
}
