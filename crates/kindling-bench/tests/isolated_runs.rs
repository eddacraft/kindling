//! `--runs N` with isolated measurement (GH-506): every repetition must run in
//! its own child process, so a sample labelled `isolated-child` really was
//! measured in a fresh process.

use std::collections::HashSet;
use std::process::{Command, Stdio};

use kindling_bench::profile::Profile;

/// A profile small enough for the keyed-durable group to finish quickly.
fn tiny_profile_json() -> String {
    let profile = Profile {
        name: "smoke".to_string(),
        cold_starts: 1,
        warmup_operations: 1,
        write_operations: 2,
        seed_observations: 1,
        read_repetitions: 1,
        page_limit: 10,
        concurrent_writers: 1,
        writes_per_task: 1,
        spool_operations: 1,
        keyed_window_ms: 100,
        keyed_replays: 3,
        keyed_saturated_operations: 2,
    };
    serde_json::to_string(&profile).expect("serialize profile")
}

/// Run the keyed gate with `extra` arguments and return the harness pid and
/// the report's runs.
fn keyed_runs(extra: &[&str]) -> (u32, Vec<serde_json::Value>) {
    // These tests check which process measured each run, not durability, so
    // the system temp directory will do. Durable writes on a busy shared disk
    // can fail with `store_busy`, which says nothing about isolation.
    let dir = tempfile::tempdir().unwrap();
    let json = tiny_profile_json();
    let child = Command::new(env!("CARGO_BIN_EXE_kindling-bench"))
        .args([
            "--profile-json",
            &json,
            "--only-group",
            "keyed-durable",
            "--runs",
            "2",
            "--data-dir",
            dir.path().to_str().unwrap(),
        ])
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run kindling-bench");
    let harness_pid = child.id();
    let output = child.wait_with_output().expect("wait for kindling-bench");
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The gate's verdict depends on the disk; 0 and 2 both mean a report.
    assert!(
        matches!(output.status.code(), Some(0 | 2)),
        "status {:?}, stderr: {stderr}",
        output.status
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("report is JSON ({e}); stderr: {stderr}"));
    let runs = report["runs"].as_array().expect("runs array").clone();
    assert_eq!(runs.len(), 2, "{report}");
    (harness_pid, runs)
}

fn process_id(run: &serde_json::Value) -> u64 {
    run["resources"]["processId"]
        .as_u64()
        .unwrap_or_else(|| panic!("run has no resources.processId: {run}"))
}

#[test]
fn isolated_repetitions_each_run_in_their_own_child_process() {
    for flags in [
        &["--isolated-process"][..],
        &["--measurement-scope", "isolated-child"][..],
    ] {
        let (harness_pid, runs) = keyed_runs(flags);
        let mut pids = HashSet::new();
        for run in &runs {
            assert_eq!(run["resources"]["measurementScope"], "isolated-child");
            let pid = process_id(run);
            assert_ne!(
                pid,
                u64::from(harness_pid),
                "{flags:?}: an isolated repetition ran in the harness process"
            );
            pids.insert(pid);
        }
        assert_eq!(
            pids.len(),
            runs.len(),
            "{flags:?}: isolated repetitions shared a process: {pids:?}"
        );
    }
}

#[test]
fn in_process_repetitions_share_the_harness_process() {
    let (harness_pid, runs) = keyed_runs(&[]);
    for run in &runs {
        assert_eq!(run["resources"]["measurementScope"], "in-process");
        assert_eq!(process_id(run), u64::from(harness_pid));
    }
}
