//! The recovery `pg_bulkload -r` runs on a stopped cluster before it starts
//! (pg_bulkload's bin/recovery.c), without its faults: with the data
//! directory locked by its postmaster.pid, each loadstatus file a crashed
//! load left has the pages the loader created in its block range emptied,
//! then goes; after a clean shutdown the files only go.
//!
//! Where it differs from pg_bulkload's:
//!  - it empties the range, where pg_bulkload's ClearLoadedPage returns at
//!    once (`if (blkbeg <= blkend) return;`);
//!  - an emptied page is all zeros, which PostgreSQL reads as a new page with
//!    or without data checksums; pg_bulkload's PageInit image has no checksum.
//!    Blocks past the end of a file are not written;
//!  - a relation in a tablespace is found under its version directory.

use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use rustix::io::Errno;
use rustix::process::{test_kill_process, Pid};

use crate::sync::segment_name;

/// PostgreSQL's block size and blocks per segment file, the defaults the
/// loader is built with.
pub const BLCKSZ: usize = 8192;
pub const RELSEG_SIZE: u32 = 131072;

/// pg_control's state after a clean shutdown (`DB_SHUTDOWNED`).
const DB_SHUTDOWNED: u32 = 1;
const GLOBALTABLESPACE_OID: u32 = 1664;
const DEFAULTTABLESPACE_OID: u32 = 1663;

/// Recover the cluster in `data_dir`, telling each step to `notice`.
pub fn recover(data_dir: &Path, mut notice: impl FnMut(&str)) -> Result<()> {
    let _lock = LockFile::create(data_dir)?;
    let mut names = Vec::new();
    let entries = match fs::read_dir(data_dir.join("pg_bulkload")) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        entries => entries.context("could not open LSF Directory \"pg_bulkload\"")?,
    };
    for entry in entries {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.len() > ".loadstatus".len() && name.ends_with(".loadstatus") {
            names.push(name);
        }
    }
    if names.is_empty() {
        return Ok(());
    }
    // ControlFileData: system_identifier, pg_control_version, catalog_version_no, state
    let control = read_words(&data_dir.join("global/pg_control"), 5, "control file")?;
    for name in &names {
        let path = data_dir.join("pg_bulkload").join(name);
        if control[4] != DB_SHUTDOWNED {
            // LoadStatus: relid, rLocator (spcOid, dbOid, relNumber), exist_cnt, create_cnt
            let ls = read_words(&path, 512 / 4, "LoadStatusFile")?;
            notice(&format!("Starting ppbl recovery for file \"{name}\""));
            let relation = match ls[1] {
                GLOBALTABLESPACE_OID => data_dir.join(format!("global/{}", ls[3])),
                DEFAULTTABLESPACE_OID => data_dir.join(format!("base/{}/{}", ls[2], ls[3])),
                spc => {
                    let major = fs::read_to_string(data_dir.join("PG_VERSION"))
                        .context("could not read PG_VERSION")?;
                    let version = format!("PG_{}_{}", major.trim(), control[3]);
                    data_dir.join(format!("pg_tblspc/{spc}/{version}/{}/{}", ls[2], ls[3]))
                }
            };
            clear_loaded_pages(&relation, ls[4], ls[4].saturating_add(ls[5]))?;
            notice(&format!("Ended ppbl recovery for file \"{name}\""));
        }
        fs::remove_file(&path)
            .with_context(|| format!("could not delete loadstatus file \"{}\"", path.display()))?;
        notice(&format!("delete loadstatus file \"{name}\""));
    }
    notice("recovered all relations");
    Ok(())
}

/// The first `n` native-endian 32-bit words of the file at `path`, which
/// must be `n * 4` bytes long at least (a LoadStatus is 512 bytes).
fn read_words(path: &Path, n: usize, what: &str) -> Result<Vec<u32>> {
    let mut bytes = vec![0u8; n * 4];
    fs::File::open(path)
        .and_then(|file| file.read_exact_at(&mut bytes, 0))
        .with_context(|| format!("could not read {what} \"{}\"", path.display()))?;
    let (words, _) = bytes.as_chunks::<4>();
    Ok(words.iter().map(|w| u32::from_ne_bytes(*w)).collect())
}

/// Write an empty (zero) page over each page of blocks `begin..end` of the
/// relation at `relation` the loader created (`IsPageCreatedByLoader`: no
/// valid header, or LSN 0), segment file by segment file, as far as the
/// files reach.  A relation without its first file is passed over.
fn clear_loaded_pages(relation: &Path, begin: u32, end: u32) -> Result<()> {
    let mut page = vec![0u8; BLCKSZ];
    let mut block = begin;
    while block < end {
        let segno = block / RELSEG_SIZE;
        let name = relation.file_name().unwrap_or_default().to_string_lossy();
        let path = relation.with_file_name(segment_name(&name, segno));
        let file = match fs::OpenOptions::new().read(true).write(true).open(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            file => {
                file.with_context(|| format!("could not open data file \"{}\"", path.display()))?
            }
        };
        let base = u64::from(segno) * u64::from(RELSEG_SIZE);
        let blocks = file.metadata()?.len() / BLCKSZ as u64;
        let stop = u64::from(end).min(base + u64::from(RELSEG_SIZE));
        for b in u64::from(block)..stop.min(base + blocks) {
            let at = (b - base) * BLCKSZ as u64;
            file.read_exact_at(&mut page, at)
                .with_context(|| format!("could not read data file \"{}\"", path.display()))?;
            if is_created_by_loader(&page) {
                file.write_all_at(&[0u8; BLCKSZ], at).with_context(|| {
                    format!("could not write correct empty page \"{}\"", path.display())
                })?;
            }
        }
        file.sync_all()
            .with_context(|| format!("could not sync data file \"{}\"", path.display()))?;
        block = stop as u32;
    }
    Ok(())
}

/// pg_bulkload's IsPageCreatedByLoader: no valid header (its copy of
/// PageHeaderIsValid, whose all-zero page has a zero LSN), or a zero LSN.
fn is_created_by_loader(page: &[u8]) -> bool {
    let half = |at: usize| usize::from(u16::from_ne_bytes([page[at], page[at + 1]]));
    let (lower, upper, special, size_version) = (half(12), half(14), half(16), half(18));
    let valid = size_version & 0xff00 == BLCKSZ
        && size_version & 0x00ff == 4 // PG_PAGE_LAYOUT_VERSION
        && lower >= 24 // SizeOfPageHeaderData
        && lower <= upper
        && upper <= special
        && special <= BLCKSZ
        && special % 8 == 0;
    !valid || page[..8].iter().all(|&byte| byte == 0)
}

/// The data directory's postmaster.pid while the recovery runs, so that no
/// server starts (pg_bulkload's LoaderCreateLockFile, after PostgreSQL's
/// CreateLockFile): a file that a live process other than this one or its
/// parent holds stops the recovery, any other is replaced.  Removed on drop.
struct LockFile(PathBuf);

impl LockFile {
    fn create(data_dir: &Path) -> Result<LockFile> {
        let path = data_dir.join("postmaster.pid");
        let shown = || path.display().to_string();
        for _ in 0..=100 {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                file => {
                    let mut file = file
                        .with_context(|| format!("could not create lock file \"{}\"", shown()))?;
                    writeln!(file, "{}\n{}", std::process::id(), data_dir.display())
                        .with_context(|| format!("could not write lock file \"{}\"", shown()))?;
                    return Ok(LockFile(path));
                }
            }
            let text = match fs::read_to_string(&path) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                text => {
                    text.with_context(|| format!("could not open lock file \"{}\"", shown()))?
                }
            };
            let pid = text
                .lines()
                .next()
                .and_then(|line| line.trim().parse::<i32>().ok())
                .unwrap_or(0);
            let Some(other) = Pid::from_raw(pid.saturating_abs()) else {
                bail!("bogus data in lock file \"{}\": {text}", shown());
            };
            let mine = [std::process::id(), std::os::unix::process::parent_id()];
            if !mine.contains(&(other.as_raw_nonzero().get() as u32))
                && !matches!(test_kill_process(other), Err(Errno::SRCH | Errno::PERM))
            {
                bail!(
                    "lock file \"{}\" already exists.\nIs another postmaster (PID {}) running in data directory \"{}\"?",
                    shown(),
                    other.as_raw_nonzero(),
                    data_dir.display()
                );
            }
            fs::remove_file(&path)
                .with_context(|| format!("could not remove old lock file \"{}\"", shown()))?;
        }
        bail!("could not create lock file \"{}\"", shown())
    }
}

impl Drop for LockFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
