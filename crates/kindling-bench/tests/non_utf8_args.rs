//! A non-UTF-8 command-line argument is reported as an ordinary error by every
//! benchmark CLI, never a panic (#388). `std::env::args` panics on one before
//! the CLI can report anything; the CLIs read `std::env::args_os` instead.
//! Path arguments stay raw OS strings, so the code that opens the path decides
//! whether it can use it.
#![cfg(unix)]

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Output};

/// An argument that is not valid UTF-8.
fn non_utf8(prefix: &str) -> std::ffi::OsString {
    let mut bytes = prefix.as_bytes().to_vec();
    bytes.extend_from_slice(b"\xff\xfe");
    OsStr::from_bytes(&bytes).to_os_string()
}

fn run(bin: &str, args: &[&OsStr]) -> Output {
    Command::new(bin)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("run {bin}: {e}"))
}

/// The process returned an error from `main` (exit 1), rather than panicking
/// (exit 101), and said `expected` on stderr.
fn assert_reported(output: &Output, expected: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("panicked"),
        "expected an error, not a panic: {stderr}"
    );
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains(expected),
        "stderr should contain {expected:?}: {stderr}"
    );
}

#[test]
fn kindling_bench_reports_a_non_utf8_flag() {
    let arg = non_utf8("--profile");
    let output = run(env!("CARGO_BIN_EXE_kindling-bench"), &[&arg]);
    assert_reported(&output, "not valid UTF-8");
}

#[test]
fn kindling_bench_reports_a_non_utf8_value() {
    let value = non_utf8("smoke");
    let output = run(
        env!("CARGO_BIN_EXE_kindling-bench"),
        &[OsStr::new("--profile"), &value],
    );
    assert_reported(&output, "not valid UTF-8");
}

#[test]
fn retrieve_corpus_passes_a_non_utf8_db_path_to_the_store() {
    // The store refuses a non-UTF-8 database path itself (validate_db_path);
    // the CLI must get as far as asking it, and report its answer.
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join(non_utf8("corpus-"));
    let output = run(
        env!("CARGO_BIN_EXE_retrieve_corpus"),
        &[
            db.as_os_str(),
            OsStr::new("0"),
            OsStr::new("-"),
            OsStr::new("10"),
            OsStr::new("1"),
            OsStr::new("query"),
        ],
    );
    assert_reported(&output, "InvalidDbPath");
}

#[test]
fn retrieve_corpus_reports_a_non_utf8_query() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("corpus.db");
    let query = non_utf8("query");
    let output = run(
        env!("CARGO_BIN_EXE_retrieve_corpus"),
        &[
            db.as_os_str(),
            OsStr::new("0"),
            OsStr::new("-"),
            OsStr::new("10"),
            OsStr::new("1"),
            &query,
        ],
    );
    assert_reported(&output, "not valid UTF-8");
}

#[test]
fn daemon_contention_passes_a_non_utf8_kindling_bin_through() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join(non_utf8("kindling-"));
    let output = run(
        env!("CARGO_BIN_EXE_daemon_contention"),
        &[OsStr::new("--kindling-bin"), bin.as_os_str()],
    );
    assert_reported(&output, "kindling binary not found at");
}

#[test]
fn daemon_contention_reports_a_non_utf8_number() {
    let rows = non_utf8("12");
    let output = run(
        env!("CARGO_BIN_EXE_daemon_contention"),
        &[OsStr::new("--rows"), &rows],
    );
    assert_reported(&output, "not valid UTF-8");
}
