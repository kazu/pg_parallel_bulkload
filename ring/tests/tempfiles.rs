use std::fs;
use std::path::{Path, PathBuf};

use ppbl_ring::tempfiles::{dir_name, logged, remove_file, remove_tree, RunRemove, Usage, PREFIX};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ppbl-tempfiles-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    dir
}

#[test]
fn a_dir_name_starts_as_a_restart_removes_it() {
    assert_eq!(
        dir_name(4321, 815_000_000_123, 2, "table"),
        "pgsql_tmp4321.ppbl815000000123-2.table"
    );
    assert!(dir_name(1, 0, 0, "toast").starts_with(PREFIX));
}

#[test]
fn a_reused_pid_names_another_dir() {
    assert_ne!(dir_name(77, 100, 0, "table"), dir_name(77, 101, 0, "table"));
    assert_ne!(dir_name(77, 100, 0, "table"), dir_name(77, 100, 1, "table"));
}

#[test]
fn log_temp_files_logs_files_of_its_kilobytes_and_more() {
    assert!(!logged(1 << 30, -1));
    assert!(logged(0, 0));
    assert!(logged(10 * 1024, 10));
    assert!(!logged(10 * 1024 - 1, 10));
}

#[test]
fn usage_is_past_the_limit_once_the_total_is() {
    let mut u = Usage::default();
    assert!(u.resize(0, 1024, 2));
    assert!(u.resize(0, 1024, 2));
    assert!(!u.resize(0, 1, 2));
    assert_eq!(u.bytes(), 2049);
    u.shrink(1024);
    assert!(u.resize(0, 1, 2));
    assert_eq!(u.bytes(), 1026);
}

#[test]
fn a_resize_follows_the_file_shrinking_and_counts_a_growth_past_the_limit() {
    let mut u = Usage::default();
    assert!(u.resize(0, 1000, 1));
    // a file shrinks: an append cuts its seek table off, then writes a first
    // frame that may be smaller
    assert!(u.resize(1000, 975, 1));
    assert_eq!(u.bytes(), 975);
    // past the limit: refused, yet counted, as the bytes are on the file
    assert!(!u.resize(975, 1100, 1));
    assert_eq!(u.bytes(), 1100);
    u.shrink(1100);
    assert_eq!(u.bytes(), 0);
}

#[test]
fn no_limit_counts_everything() {
    let mut u = Usage::default();
    assert!(u.resize(0, u64::MAX / 2, -1));
    assert_eq!(u.bytes(), u64::MAX / 2);
}

#[test]
fn removing_a_file_reports_its_size() {
    let dir = scratch("file");
    let path = dir.join("f");
    fs::write(&path, [7u8; 100]).unwrap();
    let mut seen = Vec::new();
    remove_file(&path, &mut |p: &Path, size| {
        seen.push((p.to_path_buf(), size))
    })
    .unwrap();
    assert_eq!(seen, vec![(path.clone(), 100)]);
    assert!(!path.exists());
    fs::remove_dir(&dir).unwrap();
}

#[test]
fn removing_a_tree_reports_every_file_and_leaves_nothing() {
    let dir = scratch("tree");
    fs::write(dir.join("a"), [0u8; 3]).unwrap();
    fs::create_dir(dir.join("sub")).unwrap();
    fs::write(dir.join("sub").join("b"), [0u8; 5]).unwrap();
    let mut sizes = Vec::new();
    remove_tree(&dir, &mut |_: &Path, size| sizes.push(size)).unwrap();
    sizes.sort();
    assert_eq!(sizes, vec![3, 5]);
    assert!(!dir.exists());
}

#[test]
fn a_missing_tree_is_nothing_to_remove() {
    let dir = std::env::temp_dir().join(format!("ppbl-tempfiles-{}-none", std::process::id()));
    let mut calls = 0;
    remove_tree(&dir, &mut |_: &Path, _| calls += 1).unwrap();
    assert_eq!(calls, 0);
}

#[test]
fn run_remove_takes_its_two_values_in_any_case() {
    assert_eq!(RunRemove::parse("MERGED"), Some(RunRemove::Merged));
    assert_eq!(RunRemove::parse("merged"), Some(RunRemove::Merged));
    assert_eq!(RunRemove::parse("End"), Some(RunRemove::End));
    assert_eq!(RunRemove::parse("MERGE"), None);
    assert_eq!(RunRemove::parse(""), None);
}
