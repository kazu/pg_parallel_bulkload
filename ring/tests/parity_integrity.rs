//! parity/integrity-run.nu and its callers, with
//! `docker` faked by this binary: called through a symlink named `docker`, it
//! plays the T4 container (the server function a load calls, and for an
//! INCLUDE index load with WRITER=BUFFERED, pg_bulkload's server crash and
//! ppbl's ERROR).

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

const CONTAINER: &str = "fake-db";
const PPBL_LOADER: &str = "/parity/ppbl-loader.nu";
const SIGNAL_11: &str =
    "LOG:  client backend (PID 1) was terminated by signal 11: Segmentation fault";
const HEADER: &str = "kind,writer,warm,role,exit,classification";
/// ppbl's ERROR for the include load with WRITER=BUFFERED, as the client
/// writes it to the load's stderr.
const REFUSED: &str = "ERROR: query failed: ERROR:  WRITER = BUFFERED cannot load table \"actual\": \
pg_bulkload's index build merges into its INCLUDE index \"actual_include\" (the index has a root page), \
which can crash the server\nHINT:  WRITER = DIRECT loads the table.\n";

/// The 16 runs of integrity-run.nu in its order: kind, writer, warm, role.
fn runs() -> Vec<[&'static str; 4]> {
    let mut runs = Vec::new();
    for kind in ["ordinary", "include"] {
        for writer in ["DIRECT", "BUFFERED"] {
            for warm in ["cold", "warm"] {
                for role in ["baseline", "candidate"] {
                    runs.push([kind, writer, warm, role]);
                }
            }
        }
    }
    runs
}

fn get(state: &Path, name: &str) -> String {
    fs::read_to_string(state.join(name)).unwrap()
}

fn set(state: &Path, name: &str, value: &str) {
    fs::write(state.join(name), value).unwrap();
}

fn record(state: &Path, line: &str) {
    let mut calls = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join("calls"))
        .unwrap();
    writeln!(calls, "{line}").unwrap();
}

/// `docker` as parallel/integrity.nu, parity/integrity-run.nu and
/// parity/restart.sh call it; the container lives in files under
/// $FAKE_DOCKER_STATE.
fn run_fake_docker(args: &[String]) -> i32 {
    let state = PathBuf::from(std::env::var("FAKE_DOCKER_STATE").unwrap());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (compose, call) = match args.as_slice() {
        ["compose", "-p", _, "-f", _, call @ ..] => (true, call),
        call => (false, call),
    };
    match (compose, call) {
        (true, ["up", "-d", "--wait", "db"]) => set(&state, "running", "true"),
        (true, ["ps", "-aq", "db"]) => println!("{CONTAINER}"),
        (true, ["run", ..]) => {}
        // the files a load left in the container (`exec`'s `container/`)
        (false, ["cp", source, destination]) => {
            let path = source.strip_prefix(&format!("{CONTAINER}:/")).unwrap();
            if let Ok(files) = fs::read_dir(state.join("container").join(path)) {
                for file in files {
                    let file = file.unwrap().path();
                    fs::copy(
                        &file,
                        Path::new(destination).join(file.file_name().unwrap()),
                    )
                    .unwrap();
                }
            }
        }
        (true, ["exec", "-T", "-u", "postgres", call @ ..]) => return exec(&state, call),
        (false, ["inspect", "-f", "{{.State.Running}}", CONTAINER]) => {
            println!("{}", get(&state, "running"))
        }
        (false, ["logs", "--since", _, CONTAINER]) => {
            if get(&state, "running") == "false" {
                println!("{SIGNAL_11}");
            }
        }
        _ => {
            eprintln!("fake docker: unexpected call {args:?}");
            return 2;
        }
    }
    0
}

/// `docker compose exec` into the container: parity/ppbl-prepare.sh, or one
/// load of parity/integrity-case.nu, whose loader calls the server function then set.
fn exec(state: &Path, mut call: &[&str]) -> i32 {
    let mut env = HashMap::new();
    while let ["-e", var, rest @ ..] = call {
        let (name, value) = match var.split_once('=') {
            Some((name, value)) => (name, value.to_string()),
            None => (*var, std::env::var(var).unwrap_or_default()),
        };
        env.insert(name, value);
        call = rest;
    }
    match call {
        ["db", "/parity/ppbl-prepare.sh", role] => {
            let function = if *role == "baseline" {
                "pg_bulkload"
            } else {
                "ppbl"
            };
            set(state, "function", function);
            record(state, &format!("prepare {role}"));
            0
        }
        ["db", "timeout", "45s", "nu", "/parity/integrity-case.nu", kind, writer, warm, role] => {
            let swapped = *role == "candidate"
                && env.get("PARITY_LOADER").map(String::as_str) == Some(PPBL_LOADER)
                && env
                    .get("PPBL_LIBRARY_PREPARED")
                    .is_none_or(String::is_empty);
            if swapped {
                set(state, "function", "ppbl");
            }
            let function = get(state, "function");
            record(
                state,
                &format!("load {kind}-{writer}-{warm}-{role} {function}"),
            );
            if *kind == "include" && *writer == "BUFFERED" {
                if function == "pg_bulkload" {
                    set(state, "running", "false");
                    return 137;
                }
                let loaded = format!("container/parity-data/integrity/{kind}-{writer}-{warm}");
                fs::create_dir_all(state.join(&loaded)).unwrap();
                set(state, &format!("{loaded}/{role}.stderr"), REFUSED);
            }
            if swapped {
                set(state, "function", "pg_bulkload");
            }
            i32::from(*kind == "include" && *writer == "BUFFERED")
        }
        _ => {
            eprintln!("fake docker: unexpected exec {call:?}");
            2
        }
    }
}

/// A copy of the scripts under test, with bin/docker and the fake's state.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Scratch {
        let root = std::env::temp_dir().join(format!("ppbl-parity-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let scratch = Scratch { root };
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        for file in [
            "parallel/integrity.nu",
            "parity/integrity-run.nu",
            "parity/classify-integrity.nu",
            "parity/restart.sh",
            "parity/allowlist.tsv",
        ] {
            scratch.write(file, &fs::read_to_string(repo.join(file)).unwrap());
        }
        scratch.write("state/function", "pg_bulkload");
        scratch.write("state/running", "true");
        fs::create_dir_all(scratch.root.join("bin")).unwrap();
        let docker = scratch.root.join("bin/docker");
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), docker).unwrap();
        scratch
    }

    fn make_command(&self, script: &str, env: &[(&str, &str)]) -> Command {
        let interpreter = if script.ends_with(".nu") {
            "nu"
        } else {
            "bash"
        };
        let mut command = Command::new(interpreter);
        command.arg(script).current_dir(&self.root);
        for (name, _) in std::env::vars() {
            if name.starts_with("PARITY_") || name.starts_with("PPBL_") {
                command.env_remove(name);
            }
        }
        let path = format!(
            "{}:{}",
            self.root.join("bin").display(),
            std::env::var("PATH").unwrap()
        );
        command
            .env("PATH", path)
            .env("FAKE_DOCKER_STATE", self.root.join("state"))
            .envs(env.iter().copied());
        command
    }

    fn run(&self, script: &str, env: &[(&str, &str)]) -> ExitStatus {
        self.make_command(script, env).status().unwrap()
    }

    fn classify(&self, args: [&str; 5], env: &[(&str, &str)]) -> (String, i32) {
        let output = self
            .make_command("parity/classify-integrity.nu", env)
            .args(args)
            .output()
            .unwrap();
        let classification = String::from_utf8(output.stdout).unwrap();
        (
            classification.trim_end().to_string(),
            output.status.code().unwrap(),
        )
    }

    fn write(&self, path: &str, contents: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn read_lines(&self, path: &str) -> Vec<String> {
        get(&self.root, path).lines().map(String::from).collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn check_baselines_load_pg_bulkload() {
    let scratch = Scratch::new("prepare");
    scratch.run("parallel/integrity.nu", &[]);
    let mut expected = Vec::new();
    for [kind, writer, warm, role] in runs() {
        let function = if role == "baseline" {
            "pg_bulkload"
        } else {
            "ppbl"
        };
        expected.push(format!("prepare {role}"));
        expected.push(format!("load {kind}-{writer}-{warm}-{role} {function}"));
    }
    assert_eq!(scratch.read_lines("state/calls"), expected);
}

fn check_no_prepare_without_hook() {
    let scratch = Scratch::new("no-hook");
    scratch.run("parity/integrity-run.nu", &[]);
    let expected: Vec<String> = runs()
        .into_iter()
        .map(|[kind, writer, warm, role]| format!("load {kind}-{writer}-{warm}-{role} pg_bulkload"))
        .collect();
    assert_eq!(scratch.read_lines("state/calls"), expected);
}

fn check_baseline_include_crash() {
    let scratch = Scratch::new("baseline-crash");
    scratch.write(
        "tmp/t2-results/integrity/include-BUFFERED-cold-baseline-server.log",
        SIGNAL_11,
    );
    let args = ["include", "BUFFERED", "cold", "baseline", "137"];
    let expected = ("KNOWN_BASELINE_INCLUDE_CRASH".to_string(), 0);
    assert_eq!(scratch.classify(args, &[]), expected);
}

fn check_baseline_index_failure() {
    let scratch = Scratch::new("baseline-index");
    let prefix = "tmp/t2-results/integrity/ordinary-DIRECT-cold/baseline";
    for (file, contents) in [
        ("vacuum.wal", ""),
        ("contents.csv", ""),
        ("load.exit", "3"),
        ("check.exit", "0"),
        ("physical.exit", "3"),
        (
            "physical.log",
            "ERROR:  physical integrity: parity.actual_partial: down-link lower bound invariant violated for index \"actual_partial\"\n",
        ),
    ] {
        scratch.write(&format!("{prefix}-{file}"), contents);
    }
    let args = ["ordinary", "DIRECT", "cold", "baseline", "1"];
    let expected = ("KNOWN_BASELINE_INDEX_FAILURE".to_string(), 0);
    assert_eq!(scratch.classify(args, &[]), expected);
}

/// A cold include load of ppbl as classify-integrity.nu sees it: what it
/// exited with, its stderr, and its server log if the server stopped.
struct Candidate<'a> {
    writer: &'a str,
    status: &'a str,
    stderr: &'a str,
    server: Option<&'a str>,
}

/// The ERROR of the refused load, the server up.
const REFUSED_LOAD: Candidate = Candidate {
    writer: "BUFFERED",
    status: "1",
    stderr: REFUSED,
    server: None,
};

/// classify-integrity.nu on `candidate`, after a baseline whose results.csv
/// row ends in `baseline`.
fn classify_candidate(name: &str, baseline: &str, candidate: Candidate) -> (String, i32) {
    let scratch = Scratch::new(name);
    let results = "tmp/t2-results/integrity";
    let writer = candidate.writer;
    let row = format!("include,{writer},cold,baseline,{baseline}");
    scratch.write(
        &format!("{results}/results.csv"),
        &format!("{HEADER}\n{row}\n"),
    );
    let stderr = format!("{results}/include-{writer}-cold/candidate.stderr");
    scratch.write(&stderr, candidate.stderr);
    if let Some(server) = candidate.server {
        let log = format!("{results}/include-{writer}-cold-candidate-server.log");
        scratch.write(&log, server);
    }
    let args = ["include", writer, "cold", "candidate", candidate.status];
    scratch.classify(args, &[("PARITY_LOADER", PPBL_LOADER)])
}

const BASELINE_CRASH: &str = "137,KNOWN_BASELINE_INCLUDE_CRASH";

fn check_candidate_include_refused() {
    let classified = classify_candidate("refused", BASELINE_CRASH, REFUSED_LOAD);
    let expected = ("KNOWN_CANDIDATE_INCLUDE_REFUSED".to_string(), 0);
    assert_eq!(classified, expected);
}

fn check_candidate_needs_baseline_crash() {
    let classified = classify_candidate("baseline", "1,FAIL", REFUSED_LOAD);
    assert_eq!(classified, ("FAIL".to_string(), 1));
}

fn check_candidate_needs_the_error() {
    let candidate = Candidate {
        stderr: "ERROR: query failed: ERROR:  out of memory\n",
        ..REFUSED_LOAD
    };
    assert_eq!(
        classify_candidate("error", BASELINE_CRASH, candidate),
        ("FAIL".to_string(), 1)
    );
}

fn check_candidate_crash_fails() {
    let crashed = Candidate {
        status: "137",
        stderr: "",
        server: Some(SIGNAL_11),
        ..REFUSED_LOAD
    };
    let classified = classify_candidate("crash", BASELINE_CRASH, crashed);
    assert_eq!(classified, ("FAIL".to_string(), 1));
    let stopped = Candidate {
        server: Some(SIGNAL_11),
        ..REFUSED_LOAD
    };
    assert_eq!(
        classify_candidate("stopped", BASELINE_CRASH, stopped),
        ("FAIL".to_string(), 1)
    );
}

fn check_candidate_needs_buffered() {
    let candidate = Candidate {
        writer: "DIRECT",
        ..REFUSED_LOAD
    };
    assert_eq!(
        classify_candidate("buffered", BASELINE_CRASH, candidate),
        ("FAIL".to_string(), 1)
    );
}

fn check_include_buffered_rows() {
    let scratch = Scratch::new("rows");
    let status = scratch.run("parallel/integrity.nu", &[]);
    let mut expected = vec![HEADER.to_string()];
    for [kind, writer, warm, role] in runs() {
        let outcome = match (kind, writer, role) {
            ("include", "BUFFERED", "baseline") => BASELINE_CRASH,
            ("include", "BUFFERED", _) => "1,KNOWN_CANDIDATE_INCLUDE_REFUSED",
            _ => "0,PASS",
        };
        expected.push(format!("{kind},{writer},{warm},{role},{outcome}"));
    }
    assert_eq!(
        scratch.read_lines("tmp/t4-results/integrity/results.csv"),
        expected
    );
    assert!(status.success());
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if Path::new(&args[0])
        .file_name()
        .is_some_and(|name| name == "docker")
    {
        std::process::exit(run_fake_docker(&args[1..]));
    }
    let tests: [(&str, fn()); 10] = [
        (
            "check_baselines_load_pg_bulkload",
            check_baselines_load_pg_bulkload,
        ),
        (
            "check_no_prepare_without_hook",
            check_no_prepare_without_hook,
        ),
        ("check_baseline_include_crash", check_baseline_include_crash),
        ("check_baseline_index_failure", check_baseline_index_failure),
        (
            "check_candidate_include_refused",
            check_candidate_include_refused,
        ),
        (
            "check_candidate_needs_baseline_crash",
            check_candidate_needs_baseline_crash,
        ),
        (
            "check_candidate_needs_the_error",
            check_candidate_needs_the_error,
        ),
        ("check_candidate_crash_fails", check_candidate_crash_fails),
        (
            "check_candidate_needs_buffered",
            check_candidate_needs_buffered,
        ),
        ("check_include_buffered_rows", check_include_buffered_rows),
    ];
    let mut failed = Vec::new();
    for (name, test) in tests {
        println!("test {name} ...");
        if std::panic::catch_unwind(test).is_err() {
            failed.push(name);
        }
    }
    println!(
        "{} passed; {} failed: {failed:?}",
        tests.len() - failed.len(),
        failed.len()
    );
    if !failed.is_empty() {
        std::process::exit(1);
    }
}
