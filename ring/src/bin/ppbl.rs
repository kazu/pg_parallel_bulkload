//! `ppbl -r [-D DATADIR]`: before a crashed cluster starts, the recovery
//! `pg_bulkload -r` runs, without its faults (`ppbl_ring::recovery`).  The
//! data directory is `-D`'s, else `$PGDATA`.

use std::path::PathBuf;

use anyhow::{bail, ensure, Context, Result};

fn main() {
    if let Err(e) = run() {
        eprintln!("ERROR: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut recovery = false;
    let mut data_dir = std::env::var_os("PGDATA").map(PathBuf::from);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-r" => recovery = true,
            "-D" => data_dir = args.next().map(PathBuf::from),
            _ => bail!("invalid argument \"{arg}\"; usage: ppbl -r [-D DATADIR]"),
        }
    }
    ensure!(recovery, "usage: ppbl -r [-D DATADIR]");
    let data_dir = data_dir.context("no data directory: give -D or set PGDATA")?;
    ppbl_ring::recovery::recover(&data_dir, |notice| eprintln!("NOTICE: {notice}"))
}
