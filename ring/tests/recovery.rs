use std::fs;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use ppbl_ring::recovery::{recover, BLCKSZ, RELSEG_SIZE};

const DB_SHUTDOWNED: i32 = 1;
const DB_IN_PRODUCTION: i32 = 4;
const CATVERSION: u32 = 202506291;

/// An empty data directory: PG_VERSION, and pg_control in `state`.
fn data_dir(name: &str, state: i32) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ppbl-recovery-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("global")).unwrap();
    fs::write(dir.join("PG_VERSION"), "18\n").unwrap();
    let mut control = vec![0u8; 8192];
    control[12..16].copy_from_slice(&CATVERSION.to_ne_bytes());
    control[16..20].copy_from_slice(&state.to_ne_bytes());
    fs::write(dir.join("global/pg_control"), control).unwrap();
    dir
}

/// pg_bulkload's loadstatus record for relation `relid` at (spc, db, rel).
fn loadstatus(dir: &Path, relid: u32, locator: [u32; 3], exist: u32, create: u32) -> PathBuf {
    fs::create_dir_all(dir.join("pg_bulkload")).unwrap();
    let mut record = vec![0u8; 512];
    for (i, v) in [relid, locator[0], locator[1], locator[2], exist, create]
        .iter()
        .enumerate()
    {
        record[i * 4..i * 4 + 4].copy_from_slice(&v.to_ne_bytes());
    }
    let path = dir.join(format!("pg_bulkload/{}.{relid}.loadstatus", locator[1]));
    fs::write(&path, record).unwrap();
    path
}

/// An initialised heap page (PageInit) with `lsn`.
fn page(lsn: u64) -> Vec<u8> {
    let mut p = vec![0u8; BLCKSZ];
    p[0..4].copy_from_slice(&((lsn >> 32) as u32).to_ne_bytes());
    p[4..8].copy_from_slice(&(lsn as u32).to_ne_bytes());
    p[12..14].copy_from_slice(&24u16.to_ne_bytes()); // pd_lower
    p[14..16].copy_from_slice(&(BLCKSZ as u16).to_ne_bytes()); // pd_upper
    p[16..18].copy_from_slice(&(BLCKSZ as u16).to_ne_bytes()); // pd_special
    p[18..20].copy_from_slice(&(BLCKSZ as u16 | 4).to_ne_bytes()); // pd_pagesize_version
    p[100] = 0xab; // a tuple's byte
    p
}

/// A torn page: no valid header.
fn garbage() -> Vec<u8> {
    vec![0x5a; BLCKSZ]
}

fn write_block(path: &Path, block: u64, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .unwrap();
    file.write_all_at(bytes, block * BLCKSZ as u64).unwrap();
}

fn read_block(path: &Path, block: u64) -> Vec<u8> {
    let mut bytes = vec![0u8; BLCKSZ];
    fs::File::open(path)
        .unwrap()
        .read_exact_at(&mut bytes, block * BLCKSZ as u64)
        .unwrap();
    bytes
}

fn run(dir: &Path) -> (anyhow::Result<()>, Vec<String>) {
    let mut notices = Vec::new();
    let result = recover(dir, |notice| notices.push(notice.to_string()));
    (result, notices)
}

#[test]
fn the_pages_a_crashed_load_created_become_empty_and_its_loadstatus_goes() {
    let dir = data_dir("crashed", DB_IN_PRODUCTION);
    let lsf = loadstatus(&dir, 16390, [1663, 5, 16384], 2, 3);
    let rel = dir.join("base/5/16384");
    for (block, bytes) in [
        page(0),
        page(0),
        page(0),
        garbage(),
        page(0x1_0000_0028),
        page(0),
    ]
    .iter()
    .enumerate()
    {
        write_block(&rel, block as u64, bytes);
    }
    let (result, notices) = run(&dir);
    result.unwrap();
    // before the range, and after it, as they were; in it, the loader's pages
    // (LSN 0 or no valid header) are zero, the logged one is kept
    assert_eq!(read_block(&rel, 0), page(0));
    assert_eq!(read_block(&rel, 1), page(0));
    assert_eq!(read_block(&rel, 2), vec![0u8; BLCKSZ]);
    assert_eq!(read_block(&rel, 3), vec![0u8; BLCKSZ]);
    assert_eq!(read_block(&rel, 4), page(0x1_0000_0028));
    assert_eq!(read_block(&rel, 5), page(0));
    assert!(!lsf.exists());
    assert!(!dir.join("postmaster.pid").exists());
    assert_eq!(
        notices,
        vec![
            "Starting ppbl recovery for file \"5.16390.loadstatus\"",
            "Ended ppbl recovery for file \"5.16390.loadstatus\"",
            "delete loadstatus file \"5.16390.loadstatus\"",
            "recovered all relations",
        ]
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn after_a_clean_shutdown_the_loadstatus_only_goes() {
    let dir = data_dir("clean", DB_SHUTDOWNED);
    let lsf = loadstatus(&dir, 16390, [1663, 5, 16384], 0, 1);
    let rel = dir.join("base/5/16384");
    write_block(&rel, 0, &garbage());
    let (result, notices) = run(&dir);
    result.unwrap();
    assert_eq!(read_block(&rel, 0), garbage());
    assert!(!lsf.exists());
    assert_eq!(
        notices,
        vec![
            "delete loadstatus file \"5.16390.loadstatus\"",
            "recovered all relations"
        ]
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn no_loadstatus_file_leaves_everything_alone() {
    let dir = data_dir("none", DB_IN_PRODUCTION);
    let (result, notices) = run(&dir);
    result.unwrap();
    assert!(notices.is_empty());
    assert!(!dir.join("postmaster.pid").exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_running_servers_lock_file_stops_the_recovery() {
    let dir = data_dir("locked", DB_IN_PRODUCTION);
    let lsf = loadstatus(&dir, 16390, [1663, 5, 16384], 0, 1);
    let rel = dir.join("base/5/16384");
    write_block(&rel, 0, &garbage());
    let mut server = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    fs::write(
        dir.join("postmaster.pid"),
        format!("{}\n{}\n", server.id(), dir.display()),
    )
    .unwrap();
    let (result, _) = run(&dir);
    server.kill().unwrap();
    server.wait().unwrap();
    let error = result.unwrap_err().to_string();
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(read_block(&rel, 0), garbage());
    assert!(lsf.exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_dead_servers_lock_file_is_replaced_and_removed() {
    let dir = data_dir("stale", DB_IN_PRODUCTION);
    loadstatus(&dir, 16390, [1663, 5, 16384], 0, 1);
    let rel = dir.join("base/5/16384");
    write_block(&rel, 0, &garbage());
    let mut gone = std::process::Command::new("true").spawn().unwrap();
    gone.wait().unwrap();
    fs::write(
        dir.join("postmaster.pid"),
        format!("{}\n{}\n", gone.id(), dir.display()),
    )
    .unwrap();
    let (result, _) = run(&dir);
    result.unwrap();
    assert_eq!(read_block(&rel, 0), vec![0u8; BLCKSZ]);
    assert!(!dir.join("postmaster.pid").exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_range_goes_on_into_the_next_segment_file() {
    let dir = data_dir("segments", DB_IN_PRODUCTION);
    loadstatus(&dir, 16390, [1663, 5, 16384], RELSEG_SIZE - 1, 3);
    let first = dir.join("base/5/16384");
    let second = dir.join("base/5/16384.1");
    write_block(&first, u64::from(RELSEG_SIZE - 1), &garbage());
    write_block(&second, 0, &garbage());
    write_block(&second, 1, &page(0));
    write_block(&second, 2, &garbage());
    let (result, _) = run(&dir);
    result.unwrap();
    assert_eq!(
        read_block(&first, u64::from(RELSEG_SIZE - 1)),
        vec![0u8; BLCKSZ]
    );
    assert_eq!(read_block(&second, 0), vec![0u8; BLCKSZ]);
    assert_eq!(read_block(&second, 1), vec![0u8; BLCKSZ]);
    assert_eq!(read_block(&second, 2), garbage());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_tablespaces_relation_is_under_its_version_directory() {
    let dir = data_dir("tablespace", DB_IN_PRODUCTION);
    loadstatus(&dir, 16390, [16500, 5, 16384], 0, 1);
    let rel = dir.join(format!("pg_tblspc/16500/PG_18_{CATVERSION}/5/16384"));
    write_block(&rel, 0, &garbage());
    let (result, _) = run(&dir);
    result.unwrap();
    assert_eq!(read_block(&rel, 0), vec![0u8; BLCKSZ]);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_executable_recovers_the_data_directory_it_is_given() {
    let dir = data_dir("executable", DB_IN_PRODUCTION);
    let lsf = loadstatus(&dir, 16390, [1663, 5, 16384], 0, 1);
    let rel = dir.join("base/5/16384");
    write_block(&rel, 0, &garbage());
    let ppbl = || std::process::Command::new(env!("CARGO_BIN_EXE_ppbl"));
    let out = ppbl()
        .args(["-r", "-D"])
        .arg(&dir)
        .env_remove("PGDATA")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("NOTICE: recovered all relations"));
    assert_eq!(read_block(&rel, 0), vec![0u8; BLCKSZ]);
    assert!(!lsf.exists());
    // the data directory from PGDATA; without -r nothing runs
    assert!(ppbl()
        .arg("-r")
        .env("PGDATA", &dir)
        .output()
        .unwrap()
        .status
        .success());
    let out = ppbl().arg("-D").arg(&dir).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: ppbl -r [-D DATADIR]"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_relation_without_a_file_is_passed_over() {
    let dir = data_dir("dropped", DB_IN_PRODUCTION);
    let lsf = loadstatus(&dir, 16390, [1663, 5, 16384], 0, 1);
    let (result, _) = run(&dir);
    result.unwrap();
    assert!(!lsf.exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_temporary_relations_file_of_the_relfilenumber_leaves_the_recovery_as_it_is() {
    // the loader's loadstatus file of a load into a temporary relation covers
    // no block (the next test), so one covering blocks is a relation's
    let dir = data_dir("namesake", DB_IN_PRODUCTION);
    let lsf = loadstatus(&dir, 16390, [1663, 5, 16384], 1, 2);
    let rel = dir.join("base/5/16384");
    let temp = dir.join("base/5/t3_16384");
    for block in 0..3 {
        write_block(&rel, block, &page(0));
        write_block(&temp, block, &page(0));
    }
    let (result, _) = run(&dir);
    result.unwrap();
    assert_eq!(read_block(&rel, 0), page(0));
    for block in 1..3 {
        assert_eq!(read_block(&rel, block), vec![0u8; BLCKSZ], "block {block}");
    }
    for block in 0..3 {
        assert_eq!(read_block(&temp, block), page(0), "block {block}");
    }
    assert!(!lsf.exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_loadstatus_file_covering_no_block_only_goes() {
    // a load into a temporary relation, whose files PostgreSQL removes, left
    // it: the pages of a relation of the same relfilenumber stay
    let dir = data_dir("covering-none", DB_IN_PRODUCTION);
    let lsf = loadstatus(&dir, 16384, [1663, 5, 16384], 0, 0);
    let rel = dir.join("base/5/16384");
    for block in 0..3 {
        write_block(&rel, block, &page(0));
    }
    let (result, _) = run(&dir);
    result.unwrap();
    for block in 0..3 {
        assert_eq!(read_block(&rel, block), page(0), "block {block}");
    }
    assert!(!lsf.exists());
    fs::remove_dir_all(&dir).unwrap();
}
