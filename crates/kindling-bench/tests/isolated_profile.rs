//! Isolated-mode profile propagation: a customized `Profile` must reach each
//! child process in full, not be reconstructed from its name as a preset.

use std::process::Command;

use kindling_bench::profile::Profile;

#[test]
fn isolated_run_honours_a_customized_profile() {
    // A customized profile that keeps the "smoke" name but shrinks the write
    // workload. Before the fix, each child reconstructed the preset from the
    // name (write_operations = 200), silently discarding the customization.
    let profile = Profile {
        name: "smoke".to_string(),
        cold_starts: 1,
        warmup_operations: 1,
        write_operations: 7,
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
    let json = serde_json::to_string(&profile).expect("serialize profile");

    let output = Command::new(env!("CARGO_BIN_EXE_kindling-bench"))
        .args(["--profile-json", &json, "--isolated-process"])
        .output()
        .expect("run isolated benchmark");

    assert!(
        output.status.success(),
        "isolated benchmark failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("parse report JSON");

    // The report keeps the customized profile...
    assert_eq!(report["profile"]["writeOperations"].as_u64(), Some(7));

    // ...and every isolated child that sizes its work from `write_operations`
    // ran the customized count (7), not the "smoke" preset it would otherwise
    // reconstruct from the name (200). Only `direct-service` (append) and
    // `daemon` (spooled-append-warm) drive writes from `write_operations`; the
    // remaining groups size their work from other profile fields.
    for (group, metric) in [
        ("direct-service", "append"),
        ("daemon", "spooled-append-warm"),
    ] {
        assert_eq!(
            metric_operation_count(&report, group, metric),
            7,
            "group '{group}' metric '{metric}' did not run the customized write count"
        );
    }
}

#[test]
fn profile_and_profile_json_together_are_rejected() {
    // `--profile-json` replaces the whole profile, so combining it with
    // `--profile` would silently drop the named preset. Refuse instead.
    let json = serde_json::to_string(&Profile::from_name("smoke").expect("smoke preset"))
        .expect("serialize profile");
    let output = Command::new(env!("CARGO_BIN_EXE_kindling-bench"))
        .args(["--profile", "stress", "--profile-json", &json])
        .output()
        .expect("run benchmark");

    assert!(!output.status.success(), "combination must be rejected");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--profile and --profile-json cannot be used together"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn help_lists_profile_json() {
    let output = Command::new(env!("CARGO_BIN_EXE_kindling-bench"))
        .arg("--help")
        .output()
        .expect("run --help");
    assert!(
        output.status.success(),
        "--help must exit successfully, got: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8_lossy(&output.stderr);
    assert!(help.contains("--profile-json JSON"), "help: {help}");
}

/// The `operationCount` of a named metric in a named group of a report.
fn metric_operation_count(report: &serde_json::Value, group_name: &str, metric_name: &str) -> u64 {
    let group = report["groups"]
        .as_array()
        .unwrap_or_else(|| panic!("report has no groups array"))
        .iter()
        .find(|group| group["name"] == group_name)
        .unwrap_or_else(|| panic!("no group named '{group_name}'"));
    let metric = group["metrics"]
        .as_array()
        .unwrap_or_else(|| panic!("group '{group_name}' has no metrics array"))
        .iter()
        .find(|metric| metric["name"] == metric_name)
        .unwrap_or_else(|| panic!("group '{group_name}' has no metric '{metric_name}'"));
    metric["operationCount"]
        .as_u64()
        .unwrap_or_else(|| panic!("metric '{group_name}/{metric_name}' has no operationCount"))
}

/// The child entrypoint accepts a custom profile with no spool operations
/// (#510): the outage group reports empty windows instead of panicking.
#[test]
fn outage_group_accepts_a_zero_spool_profile() {
    let mut profile = Profile::from_name("smoke").expect("smoke profile");
    profile.spool_operations = 0;
    let json = serde_json::to_string(&profile).expect("serialize profile");

    let output = Command::new(env!("CARGO_BIN_EXE_kindling-bench"))
        .args(["--profile-json", &json, "--only-group", "outage-recovery"])
        .output()
        .expect("run outage group");

    assert!(
        output.status.success(),
        "outage group failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let group: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("outage group JSON");
    for metric in group["metrics"].as_array().expect("metrics") {
        assert_eq!(metric["operationCount"], 0, "{metric}");
    }
}
