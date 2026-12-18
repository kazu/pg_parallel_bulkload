//! Links libpgbulkload and generates the Rust declarations of its public
//! headers (src/bulkload.rs).  PostgreSQL's own types come from pgrx's
//! `pg_sys`, so everything declared under the server include directory is
//! left out of the generated file and resolved by name there.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn pg_config(pg_config: &str, flag: &str) -> String {
    let out = Command::new(pg_config)
        .arg(flag)
        .output()
        .unwrap_or_else(|e| panic!("could not run {pg_config} {flag}: {e}"));
    assert!(out.status.success(), "{pg_config} {flag} failed");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn main() {
    let pg_config_path = env::var("PGRX_PG_CONFIG_PATH").unwrap_or_else(|_| "pg_config".into());
    let server = pg_config(&pg_config_path, "--includedir-server");
    let include = pg_config(&pg_config_path, "--includedir");
    let stage = env::var("PPBL_PG_BULKLOAD_STAGE").unwrap_or_default();
    let pkglib = format!("{stage}{}", pg_config(&pg_config_path, "--pkglibdir"));
    let bulkload = format!("{stage}{server}/extension/libpgbulkload");

    println!("cargo:rerun-if-env-changed=PGRX_PG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=PPBL_PG_BULKLOAD_STAGE");
    println!("cargo:rerun-if-changed={bulkload}");
    println!("cargo:rerun-if-changed={pkglib}/libpgbulkload.so");
    println!("cargo:rustc-link-search=native={pkglib}");
    println!("cargo:rustc-link-lib=dylib=pgbulkload");
    // ppbl.so and libpgbulkload.so share $libdir, as pg_bulkload.so does
    println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN");
    // the tests stand for the postgres binary: ppbl.so and libpgbulkload.so,
    // loaded with dlopen, take PostgreSQL's symbols from the test executable,
    // which exports its own (tests/pg_mock), not those of the crates it links
    println!("cargo:rustc-link-arg-tests=-Wl,--export-dynamic,--exclude-libs,ALL");

    // libpgbulkload's headers are installed under the server include directory;
    // bindgen tells the two apart by path, so they are included through a
    // link of their own (a blocklisted file is never generated, whatever the
    // allowlist says).
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let link = out_dir.join("libpgbulkload");
    if link.symlink_metadata().is_ok() {
        std::fs::remove_file(&link).unwrap();
    }
    std::os::unix::fs::symlink(&bulkload, &link)
        .unwrap_or_else(|e| panic!("could not link {bulkload}: {e}"));
    let link = link.to_str().unwrap();

    let out = out_dir.join("bulkload.rs");
    bindgen::Builder::default()
        // the two public headers of libpgbulkload, on top of postgres.h
        .header_contents(
            "bulkload.h",
            "#include \"postgres.h\"\n#include \"libpgbulkload.h\"\n#include \"logger.h\"\n",
        )
        .clang_args([
            format!("-I{link}"),
            format!("-I{server}"),
            format!("-I{include}"),
        ])
        .allowlist_file(format!("{link}/.*"))
        .blocklist_file(format!("{server}/.*"))
        .blocklist_file(format!("{include}/[^/]*\\.h"))
        .blocklist_file("/usr/include/.*")
        // libpq's connection (writer.h's parallel writer) is opaque to us
        .raw_line("use pgrx::pg_sys::*;")
        .raw_line("pub type PGconn = ::core::ffi::c_void;")
        .layout_tests(false)
        .derive_debug(false)
        .generate()
        .expect("bindgen over libpgbulkload's headers")
        .write_to_file(&out)
        .unwrap_or_else(|e| panic!("could not write {}: {e}", out.display()));
}
