//! The keyed-durable release gate: filesystem detection, durability
//! classification and the median-of-runs verdict (KINTEG-015e).
use std::path::Path;

use kindling_bench::filesystem::{
    durability_measured, filesystem_of, fs_from_bsd_mount, fs_from_mountinfo, DurabilityInfo,
};
use kindling_bench::gate::{evaluate, median, GateOutcome, P95_BUDGET_US};
use kindling_bench::resources::ResourceSummary;
use kindling_bench::statistics::LatencySummary;
use kindling_bench::workloads::{WorkloadGroup, WorkloadMetric};

const MOUNTINFO: &str = "\
22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
25 22 0:21 / /tmp rw,nosuid,nodev shared:5 - tmpfs tmpfs rw,size=1g
26 22 0:22 / /dev/shm rw,nosuid,nodev shared:6 - tmpfs tmpfs rw
30 22 8:17 /herdr /srv/media01 rw,relatime shared:9 - ext4 /dev/sdb1 rw
31 22 8:18 / /srv/with\\040space rw - xfs /dev/sdb2 rw
32 30 0:40 / /srv/media01/ram rw - ramfs ramfs rw
";

#[test]
fn mountinfo_picks_the_longest_matching_mount_point() {
    let fs = |p: &str| fs_from_mountinfo(MOUNTINFO, Path::new(p));
    assert_eq!(fs("/srv/media01/kindling/bench").as_deref(), Some("ext4"));
    assert_eq!(fs("/srv/media01/ram/x").as_deref(), Some("ramfs"));
    assert_eq!(fs("/tmp/bench").as_deref(), Some("tmpfs"));
    assert_eq!(fs("/home/agents").as_deref(), Some("ext4"));
    assert_eq!(fs("/srv/with space/a").as_deref(), Some("xfs"));
}

#[test]
fn mountinfo_matches_whole_path_components_only() {
    // "/tmpfoo" is under "/", not under "/tmp".
    assert_eq!(
        fs_from_mountinfo(MOUNTINFO, Path::new("/tmpfoo")).as_deref(),
        Some("ext4")
    );
}

#[test]
fn mountinfo_without_a_matching_line_is_unknown() {
    assert_eq!(fs_from_mountinfo("garbage\n", Path::new("/x")), None);
}

#[test]
fn mountinfo_skips_a_mount_covered_by_a_later_mount_on_its_parent_dir() {
    // ext4 on /a/b, then tmpfs mounted over /a: /a/b's ext4 is hidden and
    // the directory is on the tmpfs, although "/a/b" is the deeper match.
    let table = "\
22 1 8:1 / / rw - ext4 /dev/sda1 rw
30 22 8:17 / /a/b rw - ext4 /dev/sdb1 rw
40 22 0:50 / /a rw - tmpfs tmpfs rw
";
    let fs = |p: &str| fs_from_mountinfo(table, Path::new(p));
    assert_eq!(fs("/a/b/bench").as_deref(), Some("tmpfs"));
    assert_eq!(fs("/a/b").as_deref(), Some("tmpfs"));
    assert_eq!(fs("/a/x").as_deref(), Some("tmpfs"));
    assert_eq!(fs("/elsewhere").as_deref(), Some("ext4"));
}

#[test]
fn mountinfo_keeps_a_mount_made_on_top_of_the_covering_mount() {
    // ext4 mounted on /a/b after the tmpfs on /a sits on the tmpfs (its
    // parent is the tmpfs), so it is visible.
    let table = "\
22 1 8:1 / / rw - ext4 /dev/sda1 rw
40 22 0:50 / /a rw - tmpfs tmpfs rw
41 40 8:17 / /a/b rw - xfs /dev/sdb1 rw
";
    let fs = |p: &str| fs_from_mountinfo(table, Path::new(p));
    assert_eq!(fs("/a/b/bench").as_deref(), Some("xfs"));
    assert_eq!(fs("/a/c").as_deref(), Some("tmpfs"));
}

#[test]
fn mountinfo_takes_the_top_of_a_stack_on_one_mount_point() {
    // tmpfs stacked on top of ext4 at /data hides the ext4.
    let tmpfs_on_top = "\
22 1 8:1 / / rw - ext4 /dev/sda1 rw
40 22 8:17 / /data rw - ext4 /dev/sdb1 rw
41 40 0:50 / /data rw - tmpfs tmpfs rw
";
    assert_eq!(
        fs_from_mountinfo(tmpfs_on_top, Path::new("/data/bench")).as_deref(),
        Some("tmpfs")
    );

    // A mount propagated under an existing one is listed later but is its
    // parent ("tucked"): the parent links, not the line order, decide.
    let tucked = "\
22 1 8:1 / / rw - ext4 /dev/sda1 rw
40 41 8:17 / /data rw - ext4 /dev/sdb1 rw
41 22 0:50 / /data rw - tmpfs tmpfs rw
";
    assert_eq!(
        fs_from_mountinfo(tucked, Path::new("/data/bench")).as_deref(),
        Some("ext4")
    );
}

#[test]
fn mountinfo_resolves_from_the_process_root_not_a_mount_stacked_on_it() {
    // A path lookup starts at the process root and does not climb a mount
    // stacked on it, so the ext4 bound over a tmpfs root is not where
    // /bench lives (a chroot into the tmpfs, then `mount --bind /usr /`).
    let table = "\
22 1 0:50 / / rw - tmpfs tmpfs rw
30 22 0:51 / /srv rw - xfs /dev/sdb1 rw
50 22 8:1 /usr / rw - ext4 /dev/sda1 rw
51 50 0:52 / /home rw - btrfs /dev/sdc1 rw
";
    let fs = |p: &str| fs_from_mountinfo(table, Path::new(p));
    assert_eq!(fs("/bench").as_deref(), Some("tmpfs"));
    assert_eq!(fs("/srv/bench").as_deref(), Some("xfs"));
    // /home hangs off the stacked mount, which the lookup never enters.
    assert_eq!(fs("/home/me").as_deref(), Some("tmpfs"));
}

#[test]
fn mountinfo_with_a_line_that_does_not_parse_is_unknown() {
    // The tmpfs covering /a has lost its "-" separator. Skipping it would
    // expose the ext4 below, so the whole table is refused instead.
    let table = "\
22 1 8:1 / / rw - ext4 /dev/sda1 rw
40 22 0:50 / /a rw tmpfs tmpfs rw
";
    assert_eq!(fs_from_mountinfo(table, Path::new("/a/x")), None);
    // Blank lines are not malformed.
    let blank = "\n22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\n";
    assert_eq!(
        fs_from_mountinfo(blank, Path::new("/x")).as_deref(),
        Some("ext4")
    );
}

#[test]
fn mountinfo_matches_escaped_mount_points_through_the_tree() {
    // Space (\040), tab (\011) and backslash (\134) are octal-escaped.
    let table = "\
22 1 8:1 / / rw - ext4 /dev/sda1 rw
30 22 0:50 / /a\\040b rw - tmpfs tmpfs rw
31 30 8:17 / /a\\040b/c\\011d\\134e rw - xfs /dev/sdb1 rw
32 22 8:18 / /a rw - ext4 /dev/sdc1 rw
";
    let fs = |p: &str| fs_from_mountinfo(table, Path::new(p));
    assert_eq!(fs("/a b/c\td\\e/bench").as_deref(), Some("xfs"));
    assert_eq!(fs("/a b/other").as_deref(), Some("tmpfs"));
    assert_eq!(fs("/a/b").as_deref(), Some("ext4"));
}

#[test]
fn mountinfo_without_a_root_or_for_a_relative_path_is_unknown() {
    let no_root = "25 22 0:21 / /tmp rw - tmpfs tmpfs rw\n";
    assert_eq!(fs_from_mountinfo(no_root, Path::new("/tmp/x")), None);
    assert_eq!(fs_from_mountinfo(MOUNTINFO, Path::new("tmp/x")), None);
}

/// A directory that cannot be canonicalized is `unknown`, not the filesystem
/// of the path as written: the mount lookup would compare `..` textually, so
/// `<disk>/missing/../src` would read as under `<disk>` and could pass the
/// gate (#614).
#[test]
fn a_directory_that_cannot_be_resolved_is_unknown() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for dir in [
        crate_dir.join("no-such-dir"),
        crate_dir.join("no-such-dir").join("..").join("src"),
    ] {
        assert_eq!(filesystem_of(&dir), "unknown", "{}", dir.display());
        assert!(!DurabilityInfo::for_dir(&dir).durability_measured);
    }
}

const BSD_MOUNT: &str = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
devfs on /dev (devfs, local, nobrowse)
/dev/disk3s5 on /System/Volumes/Data (apfs, local, journaled, nobrowse)
/dev/disk4s1 on /Volumes/Scratch Disk (hfs, local, nodev, nosuid, journaled)
";

#[test]
fn bsd_mount_output_gives_the_filesystem_type() {
    let fs = |p: &str| fs_from_bsd_mount(BSD_MOUNT, Path::new(p));
    assert_eq!(fs("/System/Volumes/Data/Users/me").as_deref(), Some("apfs"));
    assert_eq!(fs("/Volumes/Scratch Disk/bench").as_deref(), Some("hfs"));
    assert_eq!(fs("/usr").as_deref(), Some("apfs"));
    assert_eq!(fs("/dev/null").as_deref(), Some("devfs"));
}

// BSD `mount` output has no parent links but lists mounts in mount order
// (getfsstat walks the kernel's mount list, which appends each new mount),
// so a later line on the same point or an ancestor hides an earlier mount.

#[test]
fn bsd_mount_skips_a_mount_covered_by_a_later_mount_on_its_parent_dir() {
    // hfs on /Volumes/a/b, then msdos mounted over /Volumes/a: the hfs is
    // hidden although "/Volumes/a/b" is the deeper match.
    let output = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
/dev/disk4s1 on /Volumes/a/b (hfs, local, journaled)
/dev/disk5s1 on /Volumes/a (msdos, local, nodev, nosuid)
";
    let fs = |p: &str| fs_from_bsd_mount(output, Path::new(p));
    assert_eq!(fs("/Volumes/a/b/bench").as_deref(), Some("msdos"));
    assert_eq!(fs("/Volumes/a/b").as_deref(), Some("msdos"));
    assert_eq!(fs("/Volumes/a/x").as_deref(), Some("msdos"));
    assert_eq!(fs("/Volumes/ab").as_deref(), Some("apfs"));
    assert_eq!(fs("/elsewhere").as_deref(), Some("apfs"));
}

#[test]
fn bsd_mount_takes_the_last_of_a_stack_on_one_mount_point() {
    let output = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
/dev/disk4s1 on /data (hfs, local, journaled)
/dev/disk5s1 on /data (msdos, local, nodev, nosuid)
";
    assert_eq!(
        fs_from_bsd_mount(output, Path::new("/data/bench")).as_deref(),
        Some("msdos")
    );
}

#[test]
fn bsd_mount_keeps_a_mount_made_on_top_of_the_covering_mount() {
    // hfs on /a/b is covered by msdos on /a; the exfat mounted on /a/b after
    // that sits on the msdos, so it is visible.
    let output = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
/dev/disk4s1 on /a/b (hfs, local, journaled)
/dev/disk5s1 on /a (msdos, local, nodev, nosuid)
/dev/disk6s1 on /a/b (exfat, local, nodev, nosuid)
";
    let fs = |p: &str| fs_from_bsd_mount(output, Path::new(p));
    assert_eq!(fs("/a/b/bench").as_deref(), Some("exfat"));
    assert_eq!(fs("/a/c").as_deref(), Some("msdos"));
}

#[test]
fn bsd_mount_keeps_nested_mounts_that_nothing_covers() {
    // A deeper mount made later, and a deeper mount followed only by
    // unrelated mounts, are both visible.
    let output = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
/dev/disk4s1 on /a/b (hfs, local, journaled)
/dev/disk5s1 on /Volumes/x (msdos, local, nodev, nosuid)
/dev/disk6s1 on /Volumes/x/y (exfat, local, nodev, nosuid)
/dev/disk7s1 on /c (apfs, local, journaled)
";
    let fs = |p: &str| fs_from_bsd_mount(output, Path::new(p));
    assert_eq!(fs("/a/b/bench").as_deref(), Some("hfs"));
    assert_eq!(fs("/Volumes/x/y/bench").as_deref(), Some("exfat"));
    assert_eq!(fs("/Volumes/x/z").as_deref(), Some("msdos"));
    assert_eq!(fs("/c/bench").as_deref(), Some("apfs"));
}

#[test]
fn bsd_mount_with_a_stack_on_the_root_takes_the_later_root() {
    // A mount over `/` covers every earlier mount: XNU moves the root (and
    // process roots on the covered vnode) to the new mount. Mounts made
    // after it stay visible.
    let output = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
/dev/disk4s1 on /Volumes/x (hfs, local, journaled)
/dev/disk5s1 on / (msdos, local, nodev, nosuid)
/dev/disk6s1 on /Volumes/y (exfat, local, nodev, nosuid)
";
    let fs = |p: &str| fs_from_bsd_mount(output, Path::new(p));
    assert_eq!(fs("/Volumes/x/bench").as_deref(), Some("msdos"));
    assert_eq!(fs("/usr").as_deref(), Some("msdos"));
    assert_eq!(fs("/Volumes/y/bench").as_deref(), Some("exfat"));
}

#[test]
fn bsd_mount_with_a_line_that_does_not_parse_is_unknown() {
    // The msdos covering /a has lost its "(type, ...)" part. Skipping it
    // would expose the hfs below, so the whole output is refused instead.
    let output = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
/dev/disk4s1 on /a/b (hfs, local, journaled)
/dev/disk5s1 on /a
";
    assert_eq!(fs_from_bsd_mount(output, Path::new("/a/b/x")), None);
    // Blank lines are not malformed.
    let blank = "\n/dev/disk3s1s1 on / (apfs, local)\n\n";
    assert_eq!(
        fs_from_bsd_mount(blank, Path::new("/x")).as_deref(),
        Some("apfs")
    );
}

#[test]
fn only_disk_filesystems_measure_durability() {
    for fs in ["ext4", "xfs", "btrfs", "zfs", "apfs", "hfs"] {
        assert!(durability_measured(fs), "{fs}");
    }
    for fs in ["tmpfs", "ramfs", "devfs", "overlay", "unknown", ""] {
        assert!(!durability_measured(fs), "{fs}");
    }
}

#[test]
fn median_of_odd_and_even_counts() {
    assert_eq!(median(&[5.0, 1.0, 3.0]), 3.0);
    assert_eq!(median(&[4.0, 1.0, 3.0, 2.0]), 2.5);
    assert_eq!(median(&[7.0]), 7.0);
}

fn latency(p95_us: f64) -> LatencySummary {
    LatencySummary {
        samples: 10,
        min_us: 1.0,
        mean_us: p95_us / 2.0,
        p50_us: p95_us / 2.0,
        p95_us,
        p99_us: p95_us,
        max_us: p95_us,
        operations_per_second: 1.0,
    }
}

fn resources() -> ResourceSummary {
    serde_json::from_value(serde_json::json!({
        "platform": "test",
        "available": false,
        "measurementScope": "in-process",
    }))
    .unwrap()
}

fn run(filesystem: &str, ordinary_p95: f64, replay_p95: f64) -> WorkloadGroup {
    let metric = |name: &str, p95: f64| WorkloadMetric {
        name: name.into(),
        operation_count: 10,
        rows_processed: None,
        latency: latency(p95),
        spooled: 0,
    };
    WorkloadGroup {
        name: "keyed-durable".into(),
        description: String::new(),
        metrics: vec![
            metric("ordinary-append-mixed", ordinary_p95),
            metric("keyed-append-replay", replay_p95),
            metric("keyed-append-durable-5ps", 9_000.0),
        ],
        resources: resources(),
        storage_bytes: 0,
        spool_bytes: 0,
        durability: Some(DurabilityInfo::for_filesystem(filesystem)),
    }
}

#[test]
fn ext4_passes_when_both_medians_are_under_budget() {
    let runs = [
        run("ext4", 400.0, 300.0),
        run("ext4", 2_000.0, 300.0), // one slow run does not move the median
        run("ext4", 500.0, 250.0),
        run("ext4", 450.0, 5_000.0),
        run("ext4", 420.0, 260.0),
    ];
    let gate = evaluate(&runs).unwrap();
    assert_eq!(gate.outcome, GateOutcome::Pass, "{gate:?}");
    assert_eq!(gate.filesystem, "ext4");
    assert_eq!(gate.budget_p95_us, P95_BUDGET_US);
    let medians: Vec<(&str, f64)> = gate
        .checks
        .iter()
        .map(|c| (c.metric.as_str(), c.median_p95_us))
        .collect();
    assert_eq!(
        medians,
        [
            ("ordinary-append-mixed", 450.0),
            ("keyed-append-replay", 300.0)
        ]
    );
    assert!(gate.checks.iter().all(|c| c.passed));
}

#[test]
fn ext4_fails_when_either_median_reaches_the_budget() {
    let runs = [
        run("ext4", 400.0, 1_000.0),
        run("ext4", 400.0, 1_200.0),
        run("ext4", 400.0, 900.0),
    ];
    let gate = evaluate(&runs).unwrap();
    assert_eq!(gate.outcome, GateOutcome::Fail, "{gate:?}");
    assert!(gate.checks[0].passed);
    assert!(!gate.checks[1].passed, "p95 must be strictly below 1 ms");
    assert!(!gate.outcome.exit_ok());
}

/// The swapped case (GH-534): ordinary append over budget while keyed
/// replay passes, so a gate that ignored the ordinary metric would pass.
#[test]
fn ext4_fails_when_only_the_ordinary_median_reaches_the_budget() {
    let runs = [
        run("ext4", 1_000.0, 400.0),
        run("ext4", 1_200.0, 400.0),
        run("ext4", 900.0, 400.0),
    ];
    let gate = evaluate(&runs).unwrap();
    assert_eq!(gate.outcome, GateOutcome::Fail, "{gate:?}");
    assert_eq!(gate.checks[0].metric, "ordinary-append-mixed");
    assert_eq!(gate.checks[0].median_p95_us, 1_000.0);
    assert!(!gate.checks[0].passed, "p95 must be strictly below 1 ms");
    assert_eq!(gate.checks[1].metric, "keyed-append-replay");
    assert!(gate.checks[1].passed);
    assert!(gate.reason.contains("ordinary-append-mixed"), "{gate:?}");
    assert!(!gate.reason.contains("keyed-append-replay"), "{gate:?}");
    assert!(!gate.outcome.exit_ok());
}

#[test]
fn another_disk_filesystem_is_reported_only() {
    let gate = evaluate(&[run("apfs", 9_000.0, 9_000.0)]).unwrap();
    assert_eq!(gate.outcome, GateOutcome::NotApplicable, "{gate:?}");
    assert!(gate.outcome.exit_ok());
    assert_eq!(gate.checks.len(), 2, "medians are still reported");
}

#[test]
fn tmpfs_cannot_pass() {
    let gate = evaluate(&[run("tmpfs", 10.0, 10.0)]).unwrap();
    assert_eq!(gate.outcome, GateOutcome::NotMeasured, "{gate:?}");
    assert!(!gate.outcome.exit_ok());
}

#[test]
fn runs_on_different_filesystems_are_refused() {
    let err = evaluate(&[run("ext4", 1.0, 1.0), run("tmpfs", 1.0, 1.0)]).unwrap_err();
    assert!(err.contains("filesystem"), "{err}");
}

#[test]
fn a_run_missing_a_gated_metric_or_record_is_refused() {
    assert!(evaluate(&[]).is_err());
    let mut missing = run("ext4", 1.0, 1.0);
    missing.metrics.retain(|m| m.name != "keyed-append-replay");
    assert!(evaluate(&[missing])
        .unwrap_err()
        .contains("keyed-append-replay"));
    let mut unrecorded = run("ext4", 1.0, 1.0);
    unrecorded.durability = None;
    assert!(evaluate(&[unrecorded]).is_err());
}

/// A gated metric with no samples has a p95 of 0, which would pass
/// vacuously; the gate refuses it instead.
#[test]
fn a_gated_metric_without_samples_is_refused() {
    let mut empty = run("ext4", 0.0, 1.0);
    empty.metrics[0].operation_count = 0;
    empty.metrics[0].latency.samples = 0;
    let runs = [run("ext4", 1.0, 1.0), empty];
    let err = evaluate(&runs).unwrap_err();
    assert!(err.contains("run 2"), "{err}");
    assert!(err.contains("ordinary-append-mixed"), "{err}");
}

/// A spooled ordinary write was buffered to a local file, not appended by
/// the daemon, and the next delivered call replays it; a run with any is
/// incomplete, so the gate refuses it however fast its samples were.
#[test]
fn a_gated_metric_with_spooled_writes_is_refused() {
    let mut incomplete = run("ext4", 1.0, 1.0);
    incomplete.metrics[0].spooled = 3;
    let runs = [run("ext4", 1.0, 1.0), incomplete, run("ext4", 1.0, 1.0)];
    let err = evaluate(&runs).unwrap_err();
    assert!(err.contains("run 2"), "{err}");
    assert!(err.contains("ordinary-append-mixed"), "{err}");
    assert!(err.contains("3"), "{err}");
    assert!(err.contains("incomplete"), "{err}");
}

/// The spooled count is reported only when non-zero, and an older report
/// without it reads as fully delivered.
#[test]
fn spooled_count_round_trips_and_defaults_to_zero() {
    let mut group = run("ext4", 1.0, 1.0);
    let clean = serde_json::to_value(&group.metrics[0]).unwrap();
    assert!(clean.get("spooled").is_none(), "{clean}");
    let parsed: WorkloadMetric = serde_json::from_value(clean).unwrap();
    assert_eq!(parsed.spooled, 0);

    group.metrics[0].spooled = 2;
    let value = serde_json::to_value(&group.metrics[0]).unwrap();
    assert_eq!(value["spooled"], 2, "{value}");
}

#[test]
fn outcomes_serialize_in_kebab_case() {
    assert_eq!(
        serde_json::to_string(&GateOutcome::NotApplicable).unwrap(),
        "\"not-applicable\""
    );
    assert_eq!(
        serde_json::to_string(&GateOutcome::NotMeasured).unwrap(),
        "\"not-measured\""
    );
}

/// Every run's `durabilityMeasured` must match its filesystem's
/// classification, not only run 1's (GH-539): a later ext4 run recorded as
/// unmeasured would otherwise be gated on run 1's flag and pass.
#[test]
fn a_later_run_recorded_as_unmeasured_is_refused() {
    let mut unmeasured = run("ext4", 1.0, 1.0);
    unmeasured.durability.as_mut().unwrap().durability_measured = false;
    let runs = [run("ext4", 1.0, 1.0), unmeasured, run("ext4", 1.0, 1.0)];
    let err = evaluate(&runs).unwrap_err();
    assert!(err.contains("run 2"), "{err}");
    assert!(err.contains("durabilityMeasured"), "{err}");
    assert!(err.contains("ext4"), "{err}");
}

/// A memory filesystem recorded as measured is refused, rather than gated as
/// another disk filesystem and reported `not-applicable` with a zero exit.
#[test]
fn a_memory_filesystem_recorded_as_measured_is_refused() {
    let mut claimed = run("tmpfs", 1.0, 1.0);
    claimed.durability.as_mut().unwrap().durability_measured = true;
    let err = evaluate(&[claimed]).unwrap_err();
    assert!(err.contains("run 1"), "{err}");
    assert!(err.contains("tmpfs"), "{err}");
}

/// An ext4 run 1 recorded as unmeasured is refused too, even when the later
/// runs agree with the classification.
#[test]
fn a_first_run_recorded_as_unmeasured_is_refused() {
    let mut unmeasured = run("ext4", 1.0, 1.0);
    unmeasured.durability.as_mut().unwrap().durability_measured = false;
    let err = evaluate(&[unmeasured, run("ext4", 1.0, 1.0)]).unwrap_err();
    assert!(err.contains("run 1"), "{err}");
}
