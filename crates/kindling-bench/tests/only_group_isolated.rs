//! `--only-group` with isolated measurement run by hand (GH-608): the group
//! must be measured in a fresh child process, not in the harness process that
//! was started by hand, so an `isolated-child` label is true. The harness's
//! own child entry still measures in-process.

use std::process::{Command, Stdio};

use kindling_bench::profile::Profile;
use kindling_bench::workloads::HARNESS_CHILD_FLAG;

/// A cheap group: one service, a couple of writes, no daemon.
const GROUP: &str = "direct-service";

/// A profile small enough for `direct-service` to finish quickly.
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

/// Run `kindling-bench --only-group direct-service` with `extra` arguments and
/// return its pid, exit success, stdout and stderr.
fn only_group(extra: &[&str]) -> (u32, bool, Vec<u8>, String) {
    let dir = tempfile::tempdir().unwrap();
    let json = tiny_profile_json();
    let child = Command::new(env!("CARGO_BIN_EXE_kindling-bench"))
        .args(["--profile-json", &json, "--only-group", GROUP, "--data-dir"])
        .arg(dir.path())
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run kindling-bench");
    let pid = child.id();
    let output = child.wait_with_output().expect("wait for kindling-bench");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (pid, output.status.success(), output.stdout, stderr)
}

/// The group report's `resources.processId` and `measurementScope`.
fn measured_by(stdout: &[u8], stderr: &str) -> (u64, String) {
    let group: serde_json::Value = serde_json::from_slice(stdout)
        .unwrap_or_else(|e| panic!("group report is JSON ({e}); stderr: {stderr}"));
    assert_eq!(group["name"], GROUP, "{group}");
    let pid = group["resources"]["processId"]
        .as_u64()
        .unwrap_or_else(|| panic!("group has no resources.processId: {group}"));
    let scope = group["resources"]["measurementScope"]
        .as_str()
        .unwrap_or_else(|| panic!("group has no resources.measurementScope: {group}"))
        .to_string();
    (pid, scope)
}

#[test]
fn a_hand_run_isolated_group_is_measured_in_a_child_process() {
    for flags in [
        &["--isolated-process"][..],
        &["--measurement-scope", "isolated-child"][..],
    ] {
        let (harness_pid, ok, stdout, stderr) = only_group(flags);
        assert!(ok, "{flags:?} failed: {stderr}");
        let (pid, scope) = measured_by(&stdout, &stderr);
        assert_eq!(scope, "isolated-child", "{flags:?}");
        assert_ne!(
            pid,
            u64::from(harness_pid),
            "{flags:?}: a sample labelled isolated-child was measured in the harness process"
        );
    }
}

#[test]
fn the_harness_child_entry_measures_in_its_own_process() {
    // This is what `run_group_isolated` spawns: it must not spawn again.
    let (child_pid, ok, stdout, stderr) =
        only_group(&["--measurement-scope", "isolated-child", HARNESS_CHILD_FLAG]);
    assert!(ok, "harness child entry failed: {stderr}");
    let (pid, scope) = measured_by(&stdout, &stderr);
    assert_eq!(scope, "isolated-child");
    assert_eq!(pid, u64::from(child_pid));
}

#[test]
fn an_in_process_group_is_measured_in_the_harness_process() {
    let (harness_pid, ok, stdout, stderr) = only_group(&[]);
    assert!(ok, "in-process group failed: {stderr}");
    let (pid, scope) = measured_by(&stdout, &stderr);
    assert_eq!(scope, "in-process");
    assert_eq!(pid, u64::from(harness_pid));
}

#[test]
fn the_harness_child_marker_is_refused_outside_the_child_entry() {
    for flags in [
        // Not isolated: the marker would label nothing.
        &[HARNESS_CHILD_FLAG][..],
        // Isolated, but `--runs` is a harness, not a child entry.
        &["--isolated-process", "--runs", "1", HARNESS_CHILD_FLAG][..],
    ] {
        let (_, ok, _, stderr) = only_group(flags);
        assert!(!ok, "{flags:?} must be refused");
        assert!(
            stderr.contains(&format!("{HARNESS_CHILD_FLAG} is internal")),
            "{flags:?}: error does not explain the marker: {stderr}"
        );
    }
}
