use std::fs;
use std::path::{Path, PathBuf};

use ppbl_ring::tempfiles::{dir_name, logged, remove_file, remove_tree, Usage, PREFIX};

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
fn usage_refuses_what_passes_the_limit_and_counts_nothing_of_it() {
    let mut u = Usage::default();
    assert!(u.grow(1024, 2));
    assert!(u.grow(1024, 2));
    assert!(!u.grow(1, 2));
    assert_eq!(u.bytes(), 2048);
    u.shrink(1024);
    assert!(u.grow(1, 2));
    assert_eq!(u.bytes(), 1025);
}

#[test]
fn no_limit_counts_everything() {
    let mut u = Usage::default();
    assert!(u.grow(u64::MAX / 2, -1));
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
