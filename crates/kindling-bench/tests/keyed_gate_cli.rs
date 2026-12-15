//! `kindling-bench --only-group keyed-durable --runs N --data-dir PATH`: the
//! release gate's command line (KINTEG-015e).
use std::process::{Command, Output};

fn bench(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kindling-bench"))
        .args(args)
        .output()
        .expect("run kindling-bench")
}

/// The process returned an error from `main` (exit 1, not a panic) and said
/// `expected` on stderr.
fn assert_refused(output: &Output, expected: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(stderr.contains(expected), "stderr: {stderr}");
}

#[test]
fn runs_needs_the_keyed_durable_group() {
    assert_refused(&bench(&["--runs", "2"]), "--runs");
    assert_refused(&bench(&["--runs", "2", "--only-group", "daemon"]), "--runs");
}

#[test]
fn runs_must_be_a_positive_count() {
    for bad in ["0", "-1", "five"] {
        assert_refused(
            &bench(&["--only-group", "keyed-durable", "--runs", bad]),
            "--runs",
        );
    }
}

#[test]
fn a_missing_data_dir_is_refused() {
    let missing = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-such-dir/x");
    assert_refused(
        &bench(&[
            "--only-group",
            "daemon",
            "--data-dir",
            missing.to_str().unwrap(),
        ]),
        "--data-dir",
    );
}

fn gate_outcome(output: &Output) -> String {
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "gate report is JSON ({e}); stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert_eq!(report["runs"].as_array().map(Vec::len), Some(1), "{report}");
    assert_eq!(report["runs"][0]["name"], "keyed-durable");
    assert_eq!(report["gate"]["budgetP95Us"], 1000.0);
    report["gate"]["outcome"].as_str().unwrap().to_string()
}

/// A run on the build's own target directory (a disk) emits a gate report
/// whose exit status follows its outcome.
#[test]
fn a_disk_run_reports_a_gate_and_exits_by_its_outcome() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let output = bench(&[
        "--profile",
        "smoke",
        "--only-group",
        "keyed-durable",
        "--runs",
        "1",
        "--data-dir",
        dir.path().to_str().unwrap(),
    ]);
    let outcome = gate_outcome(&output);
    let expect_ok = matches!(outcome.as_str(), "pass" | "not-applicable");
    assert_eq!(output.status.success(), expect_ok, "outcome {outcome}");
    if !expect_ok {
        assert_ne!(output.status.code(), Some(101), "never a panic");
    }
}

/// tmpfs never measures durability, so the gate cannot pass there.
#[cfg(target_os = "linux")]
#[test]
fn a_tmpfs_run_is_not_measured_and_exits_non_zero() {
    let mounts = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    if !mounts
        .lines()
        .any(|line| line.split(' ').nth(1) == Some("/dev/shm") && line.contains(" tmpfs "))
    {
        eprintln!("skipped: /dev/shm is not tmpfs here");
        return;
    }
    let dir = tempfile::tempdir_in("/dev/shm").unwrap();
    let output = bench(&[
        "--profile",
        "smoke",
        "--only-group",
        "keyed-durable",
        "--runs",
        "1",
        "--data-dir",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(gate_outcome(&output), "not-measured");
    assert_eq!(output.status.code(), Some(2), "a gate failure exits 2");
}

/// Two valid repetitions (GH-535): the report holds one run per repetition,
/// each with its own samples, and the gate reads every run's p95, in run
/// order. A tiny profile keeps the two runs to a few seconds.
#[test]
fn two_runs_report_both_repetitions_and_gate_on_each() {
    let replays = 3;
    let profile = kindling_bench::profile::Profile {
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
        keyed_replays: replays,
        keyed_saturated_operations: 2,
    };
    let json = serde_json::to_string(&profile).unwrap();
    // The samples, not durability, are under test, so the system temp
    // directory will do: a busy shared disk can fail durable writes with
    // `store_busy`.
    let dir = tempfile::tempdir().unwrap();
    let output = bench(&[
        "--profile-json",
        &json,
        "--only-group",
        "keyed-durable",
        "--runs",
        "2",
        "--data-dir",
        dir.path().to_str().unwrap(),
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("gate report is JSON ({e}); stderr: {stderr}"));

    let runs = report["runs"].as_array().expect("runs array");
    assert_eq!(runs.len(), 2, "one report per repetition: {report}");
    for run in runs {
        assert_eq!(run["name"], "keyed-durable");
    }
    let gate = &report["gate"];
    assert_eq!(gate["runs"], 2, "the gate counts both runs: {gate}");

    let p95 = |run: &serde_json::Value, metric: &str| {
        let found = run["metrics"]
            .as_array()
            .expect("metrics array")
            .iter()
            .find(|m| m["name"] == metric)
            .unwrap_or_else(|| panic!("run has no '{metric}' metric: {run}"));
        let samples = found["latency"]["samples"].as_u64().unwrap();
        assert!(samples > 0, "'{metric}' has no samples: {found}");
        if metric == "keyed-append-replay" {
            assert_eq!(samples, replays as u64, "one sample per replay: {found}");
        }
        found["latency"]["p95Us"].as_f64().unwrap()
    };
    let checks = gate["checks"].as_array().expect("gate checks");
    let metrics: Vec<&str> = checks
        .iter()
        .map(|c| c["metric"].as_str().unwrap())
        .collect();
    assert_eq!(metrics, ["ordinary-append-mixed", "keyed-append-replay"]);
    for check in checks {
        let metric = check["metric"].as_str().unwrap();
        let per_run: Vec<f64> = runs.iter().map(|run| p95(run, metric)).collect();
        let reported: Vec<f64> = check["runP95Us"]
            .as_array()
            .expect("runP95Us array")
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        assert_eq!(reported, per_run, "{metric}: one p95 per run, in run order");
    }

    // Whatever the disk, the exit status follows the gate's outcome.
    let outcome = gate["outcome"].as_str().unwrap();
    let expected = if matches!(outcome, "pass" | "not-applicable") {
        0
    } else {
        2
    };
    assert_eq!(
        output.status.code(),
        Some(expected),
        "outcome {outcome}, stderr: {stderr}"
    );
}
