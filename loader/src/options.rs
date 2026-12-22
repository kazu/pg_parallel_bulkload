//! The SQL entry point: `ppbl_load(text[])` takes pg_bulkload's option array
//! and returns the same row as `pgbulkload.pg_bulkload()`.  The Rust
//! Reader and Writer parse and validate every option (ReaderParam,
//! WriterParam, ReaderInit), the target is checked and truncated the same
//! way (VerifyTarget, TruncateTable), and the load runs on the parallel path
//! of load.rs.  Our own options: PARALLEL_WORKERS (default: the CPUs online;
//! fewer run when max_worker_processes has no room for them, worker_pool.rs),
//! BATCH_BYTES (1 MiB), QUEUE_DEPTH (4 x workers), EXTENT_BLOCKS (128: the
//! least pages a worker claims at a time; its extents are its share of the
//! input in EXTENT_CLAIMS pieces (64), at most EXTENT_BLOCKS_MAX pages, so
//! that the loadstatus writes and the last extent's empty pages are both
//! bounded by 1/64 of the share; ring's frames::extent_blocks),
//! WORKER_AFFINITY (NO: YES pins every worker and the leader to a CPU of its
//! own, round-robin over the allowed CPUs),
//! MERGE_WORKERS (PARALLEL_WORKERS: the processes of the index build's merge;
//! above PARALLEL_WORKERS, merge-only processes of the pool; notes/T5.md 9),
//! SAMPLE_SEED (1: the seed of the range sample) and
//! SORT_BUFFER_BYTES (a sort buffer per index and worker; unset, a worker's
//! buffers share maintenance_work_mem, at least 1 MiB each: spool.rs) and
//! INDEX_EXTENT_BLOCKS (64: index pages a range's builder claims at a time).
//! RUN_RECORDS fixes a table-index run at that many input rows (rounded up to
//! whole input frames); unset, a run is SORT_BUFFER_BYTES / the largest
//! frame's decoded size frames, at least one. TOAST runs retain their byte limit.
//! RUN_DIR puts a load's run directory in that directory (made when it is
//! missing); unset, in the temporary directory fd.c would use
//! (`temp_tablespaces`), where a restart removes what a crash leaves.  A
//! RUN_DIR elsewhere is not cleaned by a restart.
//! RUN_REMOVE (MERGED) removes the run directory once the merge is done
//! (MERGED) or at the load's end (END).
//! RUN_COMPRESSION_LEVEL is the zstd level the runs are compressed at, given
//! to seekzstdsep as it is (unset, seekzstdsep's: zstd's default).
//! INDEX_STATS (NO: YES logs, after the stage line, what the workers spent
//! sorting and writing the runs of each of the table's indexes).
//!
//! TYPE = FUNCTION and TUPLE use the sequential path, since their
//! rows are made by a function in this backend (notes/T4.md 5).  WRITER =
//! BUFFERED inserts through the Rust BufferedWriter in this backend while
//! the workers parse (notes/T4.md 9).

use std::path::PathBuf;

use pgrx::PgSqlErrorCode;
use ppbl_ring::frames::inputs::{
    glob_inputs, glob_matches, input_file, is_glob, tbl_suffix, GlobError,
};

use ppbl_ring::runfile;
use ppbl_ring::tempfiles::RunRemove;

use crate::bl;
use crate::load::{self, CsvFormat, Options};

/// INDEX_EXTENT_BLOCKS's default: index pages a range's builder claims at a time.
pub const INDEX_EXTENT_BLOCKS: u32 = 64;
/// EXTENT_CLAIMS's default: the pieces a worker's share of the input is claimed in.
pub const EXTENT_CLAIMS: u32 = 64;
/// The most heap pages an extent holds: pg_bulkload's write unit (BLOCK_BUF_NUM, 8 MiB).
pub const EXTENT_BLOCKS_MAX: u32 = 1024;

use crate::pg::btree::{self, OldIndex};
use crate::pg::error;
use crate::pg::fmgr::{self, RUsage};
use crate::pg::index::OpenIndexes;
use crate::pg::memory;
use crate::pg::os;
use crate::pg::pgtry::try_pg;
use crate::pg::relation::{Oid, Rel, ACCESS_EXCLUSIVE_LOCK, NO_LOCK};
use crate::pg::srf::{Call, Datum};
use crate::pg::tuple::{TupDesc, Tuple};

pub(crate) const MAXPGPATH: usize = 1024;
const INFO: i32 = pgrx::pg_sys::INFO as i32;

/// pg_bulkload's CompareKeyword (lib/pg_strutil.c, not exported): case does
/// not matter and '-', '_' and ' ' are the same character.
pub(crate) fn keyword_is(keyword: &str, name: &str) -> bool {
    let sep = |c: u8| c == b'-' || c == b'_' || c == b' ';
    let (k, n) = (keyword.as_bytes(), name.as_bytes());
    k.len() == n.len()
        && k.iter().zip(n).all(|(&a, &b)| {
            if sep(a) {
                sep(b)
            } else {
                a.eq_ignore_ascii_case(&b)
            }
        })
}

/// pg_bulkload's ParseInt64 (not exported): INFINITE and a lower bound.
pub(crate) fn parse_int64(value: &str, min_value: i64) -> i64 {
    if value.eq_ignore_ascii_case("INFINITE") {
        return i64::MAX;
    }
    let i = fmgr::strtoint64(value);
    if i < min_value {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            format!("value \"{value}\" is out of range"),
        );
    }
    i
}

/// SAMPLE_FRACTION: a share of the input, above 0 and up to 1.
fn parse_fraction(value: &str) -> f64 {
    let f = value.trim().parse::<f64>().unwrap_or(0.0);
    if !(f > 0.0 && f <= 1.0) {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            format!("value \"{value}\" is not a fraction above 0 and up to 1"),
        );
    }
    f
}

/// RUN_COMPRESSION_LEVEL: seekzstdsep's zstd level, as it is given.
fn parse_level(value: &str) -> i32 {
    i32::try_from(fmgr::strtoint64(value)).unwrap_or_else(|_| {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            format!("value \"{value}\" is out of range"),
        )
    })
}

/// `ASSERT_ONCE`.
pub(crate) fn assert_once(unset: bool, keyword: &str) {
    if !unset {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            format!("duplicate {keyword} specified"),
        );
    }
}

fn same_file(a: &Option<String>, b: &Option<String>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a == b)
}

fn seconds_between(from: (i64, i64), to: (i64, i64)) -> f64 {
    (to.0 - from.0) as f64 + (to.1 - from.1) as f64 / 1_000_000.0
}

/// pg_bulkload's timeval_to_cstring (lib/bulkload.c), which the library keeps static.
pub(crate) fn timeval_to_cstring(tv: (i64, i64)) -> String {
    // (POSTGRES_EPOCH_JDATE - UNIX_EPOCH_JDATE) * SECS_PER_DAY
    const EPOCH_DIFF: i64 = 946_684_800;
    let tz = (tv.0 - EPOCH_DIFF) * 1_000_000 + tv.1;
    fmgr::timestamptz_out(tz)
}

/// The default LOGFILE, PARSE_BADFILE and DUPLICATE_BADFILE of pg_bulkload's
/// ParseOptions (lib/bulkload.c, static there):
/// $PGDATA/pg_bulkload/YYYYMMDDHHMISS_{db}_{nsp}_{tbl}.{log|prs.{ext}|dup.csv}
pub(crate) fn default_file_base(relid: Oid, tm: i64) -> String {
    let cwd = match std::env::current_dir() {
        Ok(d) => d.to_string_lossy().into_owned(),
        Err(e) => error::internal(format!(
            "could not get current working directory: {}",
            error::strerror(e.raw_os_error().unwrap_or(0))
        )),
    };
    let mut path = format!("{cwd}/{}/{}", bl::LSF_DIR, os::local_timestamp(tm));
    if relid != Oid::INVALID {
        path.push_str(&format!(
            "{}_{}_{}.",
            fmgr::current_database_name(),
            fmgr::rel_namespace_name(relid),
            fmgr::rel_name(relid)
        ));
    }
    if path.len() >= MAXPGPATH {
        error::internal("default loader output file name is too long");
    }
    fmgr::canonicalize_path(&path)
}

fn default_file_names(rd: &bl::Reader, wt: &bl::Writer, tm: i64) {
    if rd.logfile().is_some() && rd.parse_badfile().is_some() && wt.dup_badfile().is_some() {
        return;
    }
    let path = default_file_base(wt.relid(), tm);
    let too_long = |name: &str, what: &str| {
        if name.len() >= MAXPGPATH {
            error::internal(format!("default {what} file name is too long"));
        }
    };
    if rd.logfile().is_none() {
        let name = format!("{path}log");
        too_long(&name, "loader log");
        rd.set_logfile(&name);
    }
    if rd.parse_badfile().is_none() {
        let infile = rd.infile().unwrap_or_default();
        let filename = infile.rfind('/');
        let extension = infile.rfind('.');
        let ext = match (filename, extension) {
            (Some(f), Some(e)) if f < e => &infile[e..],
            (None, Some(e)) => &infile[e..],
            _ => "",
        };
        let name = format!("{path}prs{ext}");
        too_long(&name, "parse bad");
        rd.set_parse_badfile(&name);
    }
    if wt.dup_badfile().is_none() {
        let name = format!("{path}dup.csv");
        too_long(&name, "duplicate bad");
        wt.set_dup_badfile(&name);
    }
    bl::validate_lsf_directory();
}

/// A load through the Rust writer (`load`, its options as the ERROR names
/// them): an ERROR, before a row is read, when its index build at
/// the writer's close would merge into an INCLUDE index (lib/pg_btree.c
/// `_bt_mergebuild`, for a valid B-tree index with a leaf to read, or a unique
/// one with DUPLICATE_ERRORS above 0).  That merge compares the INCLUDE
/// columns with comparators made for the key columns only, and can crash the
/// server.  `truncate`: TRUNCATE is still to empty the indexes before the
/// writer opens them.  `hint`: the HINT for an index not unique, and for a
/// unique one.
fn refuse_include_merge(rel: &Rel, max_dup_errors: i64, truncate: bool, load: &str, hint: &[&str]) {
    let indexes = OpenIndexes::open(rel);
    for index in (0..indexes.count()).filter_map(|i| indexes.index(i)) {
        if !(index.is_valid() && index.is_btree() && index.has_include_columns()) {
            continue;
        }
        let why = if index.is_unique() && max_dup_errors > 0 {
            "a unique index with DUPLICATE_ERRORS above 0"
        } else if truncate {
            continue;
        } else {
            // BTReaderInit's walk down to the leftmost leaf
            let (old, has_items) = OldIndex::open_at(index, None, |_| false);
            old.close();
            if !has_items {
                continue;
            }
            "the index has a root page"
        };
        let (table, name) = (fmgr::rel_name(rel.oid()), btree::relation_name(index));
        error::raise_with_hint(
            PgSqlErrorCode::ERRCODE_FEATURE_NOT_SUPPORTED,
            format!(
                "{load} cannot load table \"{table}\": pg_bulkload's index build \
                 merges into its INCLUDE index \"{name}\" ({why}), which can crash the server"
            ),
            hint[usize::from(index.is_unique())],
        );
    }
    indexes.close();
}

/// TYPE = FUNCTION: the Rust RunBulkLoad writes through its own DIRECT
/// or BUFFERED writer (MULTI_PROCESS: in a second backend, TYPE = TUPLE), and
/// both build the indexes at the close the same way (lib/writer_direct.c and
/// writer_buffered.c, SpoolerOpen): `refuse_include_merge`, before RunBulkLoad,
/// on the writer's OUTPUT, DUPLICATE_ERRORS and TRUNCATE.  The table is
/// locked as the writer locks it.
fn refuse_function_include_merge(defs: &[(String, String)], writer: Option<&str>) {
    // WriterCreate's names, PARALLEL the DIRECT writer in a second backend;
    // BINARY writes a file, and another name is RunBulkLoad's ERROR
    let name = match writer {
        None => "DIRECT",
        Some(w) if w.eq_ignore_ascii_case("DIRECT") || w.eq_ignore_ascii_case("PARALLEL") => {
            "DIRECT"
        }
        Some(w) if w.eq_ignore_ascii_case("BUFFERED") => "BUFFERED",
        Some(_) => return,
    };
    let wt = bl::Writer::create(Some(name));
    for (keyword, value) in defs {
        if ["OUTPUT", "TABLE", "DUPLICATE_ERRORS", "TRUNCATE"]
            .iter()
            .any(|k| keyword_is(keyword, k))
        {
            wt.param(keyword, value);
        }
    }
    if wt.relid() == Oid::INVALID {
        return; // RunBulkLoad's "OUTPUT option required"
    }
    if wt.max_dup_errors() < -1 {
        // unset: as pg_bulkload's DirectWriterInit
        wt.set_max_dup_errors(bl::DEFAULT_MAX_DUP_ERRORS);
    }
    let rel = Rel::open_table(wt.relid(), ACCESS_EXCLUSIVE_LOCK);
    bl::verify_target(&rel, wt.max_dup_errors());
    refuse_include_merge(
        &rel,
        wt.max_dup_errors(),
        wt.truncate(),
        "TYPE = FUNCTION",
        &[
            "Drop the INCLUDE index before the load and create it again after it.",
            // a unique one dropped would let in the duplicates it rejects or removes
            "Replace the index with a unique one without INCLUDE columns for the load, \
             and create it again after it.",
        ],
    );
    rel.close(NO_LOCK);
}

/// The files INPUT `infile` matches as a glob (frames::inputs::glob_inputs),
/// an ERROR of none; None when INPUT is no glob (`is_glob`), read alone as
/// it always was: a file, one with no `*`, `?` or `[`, there or not, or a
/// relative one (`stdin` too), left to pg_bulkload.  The leader's, and each
/// worker's again (load.rs `worker_run`).
pub fn input_list(infile: &str) -> Option<Vec<PathBuf>> {
    if !is_glob(infile) {
        return None;
    }
    let paths = glob_inputs(infile).unwrap_or_else(|e| match e {
        GlobError::Pattern(why) => error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            format!("INPUT \"{infile}\" is not a valid glob: {why}"),
        ),
        GlobError::Dir(dir, errno) => error::raise_file(
            errno,
            format!("could not read directory \"{}\"", dir.display()),
        ),
    });
    if paths.is_empty() {
        error::raise(
            PgSqlErrorCode::ERRCODE_UNDEFINED_FILE,
            format!("INPUT \"{infile}\" matches no file"),
        );
    }
    if paths.iter().any(|p| p.as_os_str().len() >= MAXPGPATH) {
        error::raise(
            PgSqlErrorCode::ERRCODE_NAME_TOO_LONG,
            "input file name is too long",
        );
    }
    Some(paths)
}

/// `ppbl_load(text[])`.
pub fn ppbl_load(call: Call) -> Datum {
    let Some(tupdesc) = fmgr::call_result_rowtype(call) else {
        error::internal("return type must be a row type")
    };
    let ru0 = RUsage::now();
    if !fmgr::superuser() {
        error::raise(
            PgSqlErrorCode::ERRCODE_INSUFFICIENT_PRIVILEGE,
            "must be superuser to use ppbl",
        );
    }
    let defs: Vec<(String, String)> = fmgr::untransform_rel_options(call.arg_datum(0))
        .into_iter()
        .map(|(keyword, value)| match value {
            Some(v) => (keyword, v),
            None => error::raise(
                PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                format!("option \"{keyword}\" has no value"),
            ),
        })
        .collect();
    // what pg_bulkload's ParseOptions reads before creating Reader and Writer
    let mut type_: Option<&str> = None;
    let mut writer: Option<&str> = None;
    for (keyword, value) in &defs {
        if keyword_is(keyword, "TYPE") {
            assert_once(type_.is_none(), keyword);
            type_ = Some(value);
        } else if keyword_is(keyword, "WRITER") || keyword_is(keyword, "LOADER") {
            assert_once(writer.is_none(), keyword);
            writer = Some(value);
        }
    }
    // rows made in this backend, or a file written instead of a table: pg_bulkload's job
    if type_.is_some_and(|t| t.eq_ignore_ascii_case("FUNCTION") || t.eq_ignore_ascii_case("TUPLE"))
        || writer.is_some_and(|w| w.eq_ignore_ascii_case("BINARY"))
    {
        // TYPE = TUPLE is MULTI_PROCESS's second backend, whose first one
        // checked: locking the table here, before it joins the first one's
        // lock group, would wait for the first one's lock
        if type_.is_some_and(|t| t.eq_ignore_ascii_case("FUNCTION")) {
            refuse_function_include_merge(&defs, writer);
        }
        return bl::special::run(call, &defs, tupdesc, ru0);
    }
    let wt = bl::Writer::create(writer);
    let rd = bl::Reader::create(type_);
    let binary =
        type_.is_some_and(|t| t.eq_ignore_ascii_case("BINARY") || t.eq_ignore_ascii_case("FIXED"));
    let mut opts = Options {
        path: String::new(),
        inputs: Vec::new(),
        filter: None,
        nworkers: os::cpus_online(),
        merge_workers: 0, // PARALLEL_WORKERS, once that is known
        sample_seed: 1,
        sample_fraction: 0.0,
        merge_range_bytes: 0, // maintenance_work_mem, once the options are read
        sort_buffer_bytes: 0,
        run_records: 0,
        run_dir: None,
        run_remove: RunRemove::Merged,
        run_compression_level: runfile::default_level(),
        index_extent_blocks: INDEX_EXTENT_BLOCKS,
        verify_index_order: true,
        index_stats: false,
        affinity: false,
        extent_blocks: 128,
        extent_claims: EXTENT_CLAIMS,
        nslots: 0,
        slot_bytes: 1024 * 1024,
        max_parse_errors: 0,
        limit: 0,
        parse_badfile: None,
        csv: CsvFormat::defaults(),
        force_not_null: None,
        offset: 0,
        encoding: -1,
        check_constraints: false,
        binary,
        stride: 0,
        parser_params: Vec::new(),
        max_dup_errors: 0,
        on_duplicate: bl::OnDuplicate::KeepNew,
        dup_badfile: None,
        writer: None,
    };
    let mut parser_params: Vec<u8> = Vec::new();
    let mut force_not_null: Vec<&str> = Vec::new();
    let mut stride: Option<&str> = None;
    for (keyword, value) in &defs {
        if keyword_is(keyword, "TYPE")
            || keyword_is(keyword, "WRITER")
            || keyword_is(keyword, "LOADER")
        {
            continue; // consumed above, as pg_bulkload's ParseOptions does
        }
        if keyword_is(keyword, "MULTI_PROCESS") {
            // for the LOGFILE's WriterDumpParams
            wt.set_multi_process(fmgr::boolin(value));
        } else if keyword_is(keyword, "PARALLEL_WORKERS") {
            opts.nworkers = parse_int64(value, 1) as usize;
        } else if keyword_is(keyword, "BATCH_BYTES") {
            opts.slot_bytes = parse_int64(value, 1024) as u32;
        } else if keyword_is(keyword, "QUEUE_DEPTH") {
            opts.nslots = parse_int64(value, 1) as u32;
        } else if keyword_is(keyword, "EXTENT_BLOCKS") {
            opts.extent_blocks = parse_int64(value, 1) as u32;
        } else if keyword_is(keyword, "EXTENT_CLAIMS") {
            opts.extent_claims = parse_int64(value, 1) as u32;
        } else if keyword_is(keyword, "WORKER_AFFINITY") {
            opts.affinity = fmgr::boolin(value);
        } else if keyword_is(keyword, "MERGE_WORKERS") {
            opts.merge_workers = parse_int64(value, 1) as usize;
        } else if keyword_is(keyword, "SAMPLE_SEED") {
            opts.sample_seed = parse_int64(value, 0) as u64;
        } else if keyword_is(keyword, "SAMPLE_FRACTION") {
            opts.sample_fraction = parse_fraction(value);
        } else if keyword_is(keyword, "MERGE_RANGE_BYTES") {
            opts.merge_range_bytes = parse_int64(value, 1024 * 1024) as usize;
        } else if keyword_is(keyword, "SORT_BUFFER_BYTES") {
            opts.sort_buffer_bytes = parse_int64(value, 1024 * 1024) as usize;
        } else if keyword_is(keyword, "RUN_RECORDS") {
            opts.run_records = parse_int64(value, 1) as u64;
        } else if keyword_is(keyword, "RUN_COMPRESSION_LEVEL") {
            opts.run_compression_level = parse_level(value);
        } else if keyword_is(keyword, "RUN_DIR") {
            opts.run_dir = Some(value.into());
        } else if keyword_is(keyword, "RUN_REMOVE") {
            opts.run_remove = RunRemove::parse(value).unwrap_or_else(|| {
                // pg_bulkload's choice
                error::raise(
                    PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    format!("invalid {keyword} \"{value}\""),
                )
            });
        } else if keyword_is(keyword, "INDEX_EXTENT_BLOCKS") {
            opts.index_extent_blocks = parse_int64(value, 1) as u32;
        } else if keyword_is(keyword, "VERIFY_INDEX_ORDER") {
            opts.verify_index_order = fmgr::boolin(value);
        } else if keyword_is(keyword, "INDEX_STATS") {
            opts.index_stats = fmgr::boolin(value);
        } else {
            // the CSV parser keeps these for itself: take the validated values
            let first = value.as_bytes().first().copied().unwrap_or(0);
            if keyword_is(keyword, "DELIMITER") {
                opts.csv.delim = first;
            } else if keyword_is(keyword, "QUOTE") {
                opts.csv.quote = first;
            } else if keyword_is(keyword, "ESCAPE") {
                opts.csv.escape = first;
            } else if keyword_is(keyword, "NULL") {
                opts.csv.null = value.as_bytes().to_vec();
            } else if keyword_is(keyword, "FORCE_NOT_NULL") {
                force_not_null.push(value);
            } else if keyword_is(keyword, "SKIP") || keyword_is(keyword, "OFFSET") {
                opts.offset = parse_int64(value, 0);
            } else if keyword_is(keyword, "FILTER") {
                opts.filter = Some(value.clone());
                // the workers' BinaryParser checks its COL count against the FILTER's arguments
                parser_params.extend_from_slice(format!("{keyword}={value}\0").as_bytes());
            } else if keyword_is(keyword, "COL")
                || keyword_is(keyword, "PRESERVE_BLANKS")
                || keyword_is(keyword, "STRIDE")
            {
                // the BinaryParser's own options, for the workers' parsers
                parser_params.extend_from_slice(format!("{keyword}={value}\0").as_bytes());
                if keyword_is(keyword, "STRIDE") {
                    stride = Some(value);
                }
            }
            if !wt.param(keyword, value) && !rd.param(keyword, value) {
                error::raise(
                    PgSqlErrorCode::ERRCODE_UNDEFINED_OBJECT,
                    format!("invalid keyword \"{keyword}\""),
                );
            }
        }
    }
    let Some(infile) = rd.infile() else {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "INPUT option required",
        )
    };
    let from_stdin = infile.eq_ignore_ascii_case("stdin");
    if wt.relid() == Oid::INVALID {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "OUTPUT option required",
        );
    }
    rd.init();
    default_file_names(&rd, &wt, ru0.wall().0);
    let list = input_list(&infile);
    let glob = list.is_some();
    let inputs = list.unwrap_or_else(|| vec![PathBuf::from(&infile)]);
    // pg_bulkload's ParseOptions: the files it writes must not be the input
    let (lf, pb, db, inf) = (
        rd.logfile(),
        rd.parse_badfile(),
        wt.dup_badfile(),
        Some(infile.clone()),
    );
    if same_file(&inf, &lf)
        || same_file(&inf, &pb)
        || same_file(&inf, &db)
        || inputs.iter().any(|p| {
            let p = p.to_str().map(String::from);
            same_file(&p, &lf) || same_file(&p, &pb) || same_file(&p, &db)
        })
        // of a glob, also one not written yet: a worker matches the glob again
        || (glob && [&lf, &pb, &db].into_iter().flatten().any(|f| glob_matches(&infile, f)))
        || same_file(&lf, &pb)
        || same_file(&lf, &db)
        || same_file(&pb, &db)
    {
        error::raise(
            PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
            "INPUT, PARSE_BADFILE, DUPLICATE_BADFILE and LOGFILE cannot set the same file name.",
        );
    }
    // pg_bulkload's order: TRUNCATE before the relation is opened and checked
    if wt.truncate() {
        bl::truncate_table(wt.relid());
    }
    let rel = Rel::open_table(wt.relid(), ACCESS_EXCLUSIVE_LOCK);
    let desc = rel.descr();
    if wt.max_dup_errors() < -1 {
        // unset: as pg_bulkload's DirectWriterInit
        wt.set_max_dup_errors(bl::DEFAULT_MAX_DUP_ERRORS);
    }
    bl::verify_target(&rel, wt.max_dup_errors());
    // The parser validates its own options, the FILTER and FORCE_NOT_NULL.  Its
    // Source is never read here; for stdin it must not even exist, as creating
    // it starts the COPY, which the leader drives from the Source made below.
    rd.checker_init(&rel);
    // of a glob, the first file it matches: no file has the glob's name
    let source = inputs[0].to_string_lossy();
    rd.parser_init(
        if from_stdin { "/dev/null" } else { &source },
        desc,
        call.collation(),
    );

    if !force_not_null.is_empty() {
        // as pg_bulkload's CSVParserInit: a name that matches no column is ignored
        let mut flags = vec![false; desc.natts()];
        for name in &force_not_null {
            for (i, flag) in flags.iter_mut().enumerate() {
                if desc.attr_name(i) == *name {
                    *flag = true;
                }
            }
        }
        opts.force_not_null = Some(flags);
    }
    if binary {
        // the record length as BinaryParserInit decided it: STRIDE or the fields' extent
        let fields = rd.parser().binary_fields();
        let mut extent: u32 = 0;
        for f in fields {
            extent = extent.max((f.offset + f.len) as u32);
        }
        opts.stride = match stride {
            Some(s) => parse_int64(s, extent as i64) as u32,
            None => extent,
        };
        opts.parser_params = parser_params;
    }
    if opts.nslots == 0 {
        opts.nslots = 4 * opts.nworkers as u32;
    }
    if opts.merge_workers == 0 {
        opts.merge_workers = opts.nworkers;
    }
    if opts.merge_range_bytes == 0 {
        // a job is one maintenance operation: its memory is what PostgreSQL gives one
        opts.merge_range_bytes = memory::maintenance_work_mem_bytes();
    }
    opts.path = infile.clone();
    let tbl = tbl_suffix(&inputs).unwrap_or_else(|k| {
        let message = format!(
            "{} is named otherwise than \"{}\": every input file or none ends with \
             .tbl.seek.zst",
            input_file(&inputs[k], k, inputs.len()),
            inputs[0].display()
        );
        error::raise(PgSqlErrorCode::ERRCODE_DATA_EXCEPTION, message)
    });
    if tbl {
        // dbgen's .tbl, compressed with the record separator "|\n"
        opts.csv.delim = b'|';
        opts.csv.tbl = true;
    }
    opts.inputs = inputs;
    opts.max_parse_errors = rd.max_parse_errors();
    opts.limit = rd.limit();
    opts.parse_badfile = rd.parse_badfile();
    let (encoding, check_constraints) = rd.checker_settings();
    opts.encoding = encoding;
    opts.check_constraints = check_constraints;
    opts.max_dup_errors = wt.max_dup_errors();
    opts.on_duplicate = wt.on_duplicate();
    opts.dup_badfile = wt.dup_badfile();
    if from_stdin {
        error::raise(
            PgSqlErrorCode::ERRCODE_FEATURE_NOT_SUPPORTED,
            "INPUT = stdin is not supported: the input is a seekable zstd file",
        );
    }
    if writer.is_some_and(|w| w.eq_ignore_ascii_case("BUFFERED")) {
        refuse_include_merge(
            &rel,
            wt.max_dup_errors(),
            false,
            "WRITER = BUFFERED",
            &["WRITER = DIRECT loads the table."; 2],
        );
        // pg_bulkload's BufferedWriter: heap_insert and its index spooler, in this backend (notes/T4.md 9)
        wt.init();
        opts.writer = Some(wt);
    }
    // LOGFILE, as pg_bulkload's RunBulkLoad: the header and the options first
    bl::logger::create(
        &rd.logfile().unwrap_or_default(),
        wt.verbose(),
        infile.starts_with(':'),
    );
    let start = timeval_to_cstring(ru0.wall());
    bl::logger::log(
        INFO,
        &format!("\npg_bulkload {} on {start}\n\n", bl::VERSION),
    );
    rd.dump_params();
    wt.dump_params();
    bl::logger::log(INFO, "\n");
    let (res, skip) = with_logged_attempt(
        || {
            let mut res = load::load_direct(&rel, &opts);
            // the closes raise too (index build, duplicates): inside, so the LOGFILE gets the message
            if let Some(w) = &opts.writer {
                let ret = w.close(false); // builds the indexes, resolves the duplicates
                res.dup_new = ret.num_dup_new;
                res.dup_old = ret.num_dup_old;
            }
            let skip = rd.close(false);
            (res, skip)
        },
        || wt.abort(),
    );
    rel.close(NO_LOCK);

    let loaded = res.rows as i64 - res.dup_new;
    finish_report(
        tupdesc,
        ReportStart(ru0, &start),
        skip,
        loaded,
        res.parse_errors as i64,
        res.dup_new,
        res.dup_old,
    )
}

pub(crate) fn with_logged_attempt<T>(f: impl FnOnce() -> T, on_error: impl FnOnce()) -> T {
    match try_pg(f) {
        Ok(v) => v,
        Err(caught) => {
            // printf's "%s" of a NULL message, as the C code's LoggerLog wrote it
            let mut line = caught.message().unwrap_or(b"(null)").to_vec();
            line.push(b'\n');
            bl::logger::log_bytes(INFO, &line);
            on_error();
            bl::logger::close(); // the abort closes the FILE; a later LoggerLog must not find it
            caught.rethrow()
        }
    }
}

pub(crate) struct ReportStart<'a>(pub RUsage, pub &'a str);

pub(crate) fn finish_report(
    tupdesc: TupDesc,
    started: ReportStart<'_>,
    skip: i64,
    loaded: i64,
    parse_errors: i64,
    dup_new: i64,
    dup_old: i64,
) -> Datum {
    let ReportStart(ru0, start) = started;
    let ru1 = RUsage::now();
    bl::logger::log(
        INFO,
        &format!(
            "\n  {skip} Rows skipped.\n  {loaded} Rows successfully loaded.\n  {} Rows not loaded due to parse errors.\n  {} Rows not loaded due to duplicate errors.\n  {} Rows replaced with new rows.\n\n",
            parse_errors, dup_new, dup_old
        ),
    );
    let system = seconds_between(ru0.system(), ru1.system());
    let user = seconds_between(ru0.user(), ru1.user());
    let elapsed = seconds_between(ru0.wall(), ru1.wall());
    bl::logger::log(
        INFO,
        &format!(
            "Run began on {start}\nRun ended on {}\n\nCPU {system:.2}s/{user:.2}u sec elapsed {elapsed:.2} sec\n",
            timeval_to_cstring(ru1.wall())
        ),
    );
    bl::logger::close();
    let values = [
        Datum::from(skip),
        Datum::from(loaded), // as pg_bulkload: loaded minus deleted again
        Datum::from(parse_errors),
        Datum::from(dup_new),
        Datum::from(dup_old),
        Datum::from(system.to_bits()), // Float8GetDatum: the bits, by value
        Datum::from(user.to_bits()),
        Datum::from(elapsed.to_bits()),
    ];
    fmgr::tuple_datum(Tuple::form(tupdesc, &values, &[false; 8]))
}
