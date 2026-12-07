use kindling_bench::profile::Profile;

#[tokio::test]
async fn smoke_profile_exercises_every_workload_group() {
    let report =
        kindling_bench::workloads::run(Profile::from_name("smoke").expect("smoke profile exists"))
            .await
            .expect("smoke workload completes");

    let names = report
        .groups
        .iter()
        .map(|group| group.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "cold-start",
            "direct-service",
            "daemon",
            "outage-recovery",
            "keyed-durable"
        ]
    );
    for group in &report.groups[..4] {
        assert!(group.durability.is_none(), "{}", group.name);
    }
    assert!(report.system.logical_cpus > 0);
    for group in &report.groups {
        assert!(!group.metrics.is_empty());
        assert!(group
            .metrics
            .iter()
            .all(|metric| metric.operation_count > 0));
    }
    let replay = report.groups[3]
        .metrics
        .iter()
        .find(|metric| metric.name == "spool-replay")
        .expect("replay metric");
    assert_eq!(replay.operation_count, report.profile.spool_operations);

    let keyed = &report.groups[4];
    let metrics = keyed
        .metrics
        .iter()
        .map(|metric| metric.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        metrics,
        [
            "ordinary-append-mixed",
            "keyed-append-mixed",
            "keyed-append-replay",
            "keyed-append-durable-1ps",
            "keyed-append-durable-5ps",
            "keyed-append-durable-20ps",
            "keyed-append-durable-50ps",
            "keyed-append-durable-saturated",
            "keyed-append-durable-open-loop-50ps",
        ]
    );
    let replays = &keyed.metrics[2];
    assert_eq!(replays.operation_count, report.profile.keyed_replays);
    let saturated = &keyed.metrics[7];
    assert_eq!(
        saturated.operation_count,
        report.profile.keyed_saturated_operations
    );
    let durability = keyed.durability.as_ref().expect("durability record");
    assert!(!durability.filesystem.is_empty());
    assert!(durability.synchronous.contains("FULL"));
    assert_eq!(durability.fullfsync, cfg!(target_os = "macos"));
    assert_eq!(durability.checkpoint_fullfsync, cfg!(target_os = "macos"));
}

/// Paced workloads hit their rate: a 5/s step over the smoke window sends the
/// expected number of writes, and never fewer than one.
#[tokio::test]
async fn keyed_rate_steps_send_rate_times_window_writes() {
    let profile = Profile::from_name("smoke").expect("smoke profile exists");
    let group = kindling_bench::workloads::run_group(
        profile.clone(),
        "keyed-durable",
        kindling_bench::workloads::MeasurementMode::InProcess,
    )
    .await
    .expect("keyed-durable group completes");
    for (name, rate) in [
        ("keyed-append-durable-1ps", 1),
        ("keyed-append-durable-5ps", 5),
        ("keyed-append-durable-20ps", 20),
        ("keyed-append-durable-50ps", 50),
        ("keyed-append-durable-open-loop-50ps", 50),
    ] {
        let metric = group
            .metrics
            .iter()
            .find(|metric| metric.name == name)
            .unwrap_or_else(|| panic!("{name}"));
        let expected = (rate * profile.keyed_window_ms / 1000).max(1) as usize;
        assert_eq!(metric.operation_count, expected, "{name}");
    }
}
