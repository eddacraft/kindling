//! Connect-budget and launcher-lifecycle regressions for GH-182.
//!
//! The documented `connect_timeout` covers connect, spawn, and retry. Both
//! transports must start that deadline before spawn, cap each connect attempt
//! and poll sleep by the remaining time, and still fail cleanly on a short
//! budget.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use kindling_client::{Client, ClientConfig, ClientError, Spawner, Transport};

fn schema_version_u32() -> u32 {
    kindling_store::wire_version()
}

const PROJECT: &str = "/tmp/kindling-client-test/connect-budget";

#[cfg(unix)]
fn unreachable_uds_client(
    socket_path: PathBuf,
    connect_timeout: Duration,
    poll_interval: Duration,
    spawn: Spawner,
) -> Client {
    Client::with_config(ClientConfig {
        port_path: socket_path.with_extension("port"),
        socket_path,
        project_root: PROJECT.to_string(),
        expected_schema_version: schema_version_u32(),
        connect_timeout,
        poll_interval,
        spawn,
        transport: Transport::Uds,
        spawn_log_path: None,
    })
}

fn unreachable_tcp_client(
    port_path: PathBuf,
    connect_timeout: Duration,
    poll_interval: Duration,
    spawn: Spawner,
) -> Client {
    Client::with_config(ClientConfig {
        socket_path: port_path.with_extension("sock"),
        port_path,
        project_root: PROJECT.to_string(),
        expected_schema_version: schema_version_u32(),
        connect_timeout,
        poll_interval,
        spawn,
        transport: Transport::Tcp,
        spawn_log_path: None,
    })
}

fn assert_unavailable_within(
    elapsed: Duration,
    ceiling: Duration,
    outcome: Result<impl std::fmt::Debug, ClientError>,
) {
    assert!(
        elapsed < ceiling,
        "connect budget overran: elapsed {elapsed:?} (ceiling {ceiling:?})"
    );
    match outcome {
        Err(ClientError::Unavailable(_)) => {}
        other => panic!("expected Unavailable, got {other:?}"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn uds_short_budget_does_not_sleep_full_poll_interval() {
    let dir = tempfile::tempdir().unwrap();
    let client = unreachable_uds_client(
        dir.path().join("missing.sock"),
        Duration::from_millis(25),
        Duration::from_millis(200),
        Spawner::custom(|| Ok(())),
    );

    let start = Instant::now();
    let outcome = client.health().await;
    assert_unavailable_within(start.elapsed(), Duration::from_millis(150), outcome);
}

#[tokio::test]
async fn tcp_short_budget_does_not_sleep_full_poll_interval() {
    let dir = tempfile::tempdir().unwrap();
    let client = unreachable_tcp_client(
        dir.path().join("missing.port"),
        Duration::from_millis(25),
        Duration::from_millis(200),
        Spawner::custom(|| Ok(())),
    );

    let start = Instant::now();
    let outcome = client.health().await;
    assert_unavailable_within(start.elapsed(), Duration::from_millis(150), outcome);
}

/// Slow-spawn timing. `health()` runs the spawner inline, so with one
/// deadline started before spawn the call fails right after the spawn returns
/// (about `SLOW_SPAWN`); a connect budget restarted after spawn would poll for
/// the whole `SPAWN_BUDGET` again (about `SLOW_SPAWN + SPAWN_BUDGET`). Both
/// gaps are large enough that scheduler noise can't hide a restart (#409).
const SLOW_SPAWN: Duration = Duration::from_millis(300);
const SPAWN_BUDGET: Duration = Duration::from_millis(250);

fn slow_spawner() -> Spawner {
    Spawner::custom(|| {
        std::thread::sleep(SLOW_SPAWN);
        Ok(())
    })
}

/// The spawn ran in full, and the call failed before a restarted budget
/// could have run out: the ceiling sits halfway between the two outcomes.
fn assert_spawn_counted_once(
    elapsed: Duration,
    outcome: Result<impl std::fmt::Debug, ClientError>,
) {
    assert!(elapsed >= SLOW_SPAWN, "spawn should have run: {elapsed:?}");
    assert_unavailable_within(elapsed, SLOW_SPAWN + SPAWN_BUDGET / 2, outcome);
}

#[cfg(unix)]
#[tokio::test]
async fn uds_slow_spawn_counts_against_connect_budget() {
    let dir = tempfile::tempdir().unwrap();
    let client = unreachable_uds_client(
        dir.path().join("missing.sock"),
        SPAWN_BUDGET,
        Duration::from_millis(300),
        slow_spawner(),
    );

    let start = Instant::now();
    let outcome = client.health().await;
    assert_spawn_counted_once(start.elapsed(), outcome);
}

#[tokio::test]
async fn tcp_slow_spawn_counts_against_connect_budget() {
    let dir = tempfile::tempdir().unwrap();
    let client = unreachable_tcp_client(
        dir.path().join("missing.port"),
        SPAWN_BUDGET,
        Duration::from_millis(300),
        slow_spawner(),
    );

    let start = Instant::now();
    let outcome = client.health().await;
    assert_spawn_counted_once(start.elapsed(), outcome);
}
