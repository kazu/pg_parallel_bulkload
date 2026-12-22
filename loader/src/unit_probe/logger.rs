//! Product Logger and LSF probes with the oracle's fixed input and timing scope.

use std::fmt::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::time::Instant;

use pgrx::datum::IntoDatum;

use crate::bl;
use crate::pg::os;
use crate::pg::srf::{text_datum, Call, Datum};

fn bytes_hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(output, "{byte:02x}").expect("writing into String");
    }
    output
}

/// Measure one LoggerLog call, including its file lock,
/// seek, formatted write, flush, unlock, and optional client message.
pub fn unit_logger(call: Call) -> Datum {
    let path: String = call.arg(0).expect("path required");
    let verbose: bool = call.arg(1).expect("verbose required");
    let writer: bool = call.arg(2).expect("writer required");
    let elevel: i32 = call.arg(3).expect("elevel required");
    let message: String = call.arg(4).expect("message required");
    let iterations: i32 = call.arg(5).expect("iterations required");
    assert!(iterations > 0);
    if std::path::Path::new(&path).is_absolute() {
        assert!(
            !std::path::Path::new(&path).exists(),
            "use a fresh logfile per trial"
        );
    }
    call.init_materialized();

    bl::logger::create(&path, verbose, writer);
    let lines: Vec<String> = (0..iterations)
        .map(|i| format!("{message}{i:04}\n"))
        .collect();
    let cpu_start = os::cgroup_cpu_secs();
    let wall_start = Instant::now();
    for line in &lines {
        bl::logger::log_bytes(elevel, line.as_bytes());
    }
    let seconds = wall_start.elapsed().as_secs_f64();
    let cpu_seconds = os::cgroup_cpu_secs() - cpu_start;
    bl::logger::close();

    let output_hex = bytes_hex(&std::fs::read(&path).expect("read oracle log"));
    call.put_values(
        &[
            text_datum(&output_hex),
            seconds.into_datum().expect("seconds"),
            cpu_seconds.into_datum().expect("cpu_seconds"),
            text_datum("ok"),
        ],
        &[false; 4],
    );
    Datum::from(0usize)
}

/// Measure the Rust LSF directory validator over a caller-owned path.
pub fn unit_lsf_directory(call: Call) -> Datum {
    const ITERATIONS: usize = 5000;
    let path: String = call.arg(0).expect("path required");
    let exists: bool = call.arg(1).expect("exists required");
    let paths: Vec<String> = (0..ITERATIONS).map(|i| format!("{path}-{i:04}")).collect();
    for path in &paths {
        assert!(
            !std::path::Path::new(path).exists(),
            "use a fresh LSF path per trial"
        );
        if exists {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(path)
                .expect("prepare existing LSF directory");
        }
    }
    call.init_materialized();

    let cpu_start = os::cgroup_cpu_secs();
    let wall_start = Instant::now();
    for path in &paths {
        bl::logger::validate_lsf_directory_at(path);
    }
    let seconds = wall_start.elapsed().as_secs_f64();
    let cpu_seconds = os::cgroup_cpu_secs() - cpu_start;

    let metadata = std::fs::metadata(paths.last().expect("nonempty paths"))
        .expect("read LSF directory metadata");
    let output_hex = bytes_hex(
        format!(
            "directory={} mode={:o}",
            metadata.is_dir(),
            metadata.permissions().mode() & 0o777
        )
        .as_bytes(),
    );
    for path in &paths {
        std::fs::remove_dir(path).expect("remove LSF benchmark directory");
    }
    call.put_values(
        &[
            text_datum(&output_hex),
            seconds.into_datum().expect("seconds"),
            cpu_seconds.into_datum().expect("cpu_seconds"),
            text_datum("ok"),
        ],
        &[false; 4],
    );
    Datum::from(0usize)
}

/// Write numbered lines to a shared LOGFILE from one backend. Two SQL sessions
/// invoke this at once; the caller checks every resulting line exactly once.
pub fn unit_logger_concurrent(call: Call) -> Datum {
    let path: String = call.arg(0).expect("path required");
    let message: String = call.arg(1).expect("message required");
    let iterations: i32 = call.arg(2).expect("iterations required");
    assert!(iterations > 0);
    let lines: Vec<String> = (0..iterations)
        .map(|i| format!("{message}{i:06}\n"))
        .collect();
    call.init_materialized();

    bl::logger::create(&path, false, false);
    let cpu_start = os::cgroup_cpu_secs();
    let wall_start = Instant::now();
    for line in &lines {
        bl::logger::log_bytes(17, line.as_bytes());
    }
    let seconds = wall_start.elapsed().as_secs_f64();
    let cpu_seconds = os::cgroup_cpu_secs() - cpu_start;
    bl::logger::close();
    call.put_values(
        &[
            text_datum(""),
            seconds.into_datum().expect("seconds"),
            cpu_seconds.into_datum().expect("cpu_seconds"),
            text_datum("ok"),
        ],
        &[false; 4],
    );
    Datum::from(0usize)
}
