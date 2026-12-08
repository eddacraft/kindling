//! Connect-budget and launcher-lifecycle regressions for GH-182.
//!
//! The documented `connect_timeout` covers connect, spawn, and retry. Both
//! transports must start that deadline before spawn, cap each connect attempt
//! and poll sleep by the remaining time, and still fail cleanly on a short
//! budget.

use std::path::PathBuf;
use std::sync::{mpsc, Mutex};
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

/// A spawner that blocks until released. The watchdog bounds a regression
/// that cannot abandon it, so the test fails instead of hanging.
fn stuck_spawner() -> (Spawner, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let spawner = Spawner::custom(move || {
        let _ = started_tx.send(());
        let _ = release_rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .recv_timeout(Duration::from_secs(5));
        Ok(())
    });
    (spawner, started_rx, release_tx)
}

/// Release the stuck spawner, asserting that the call actually reached it.
fn release_spawner(started: &mpsc::Receiver<()>, release: &mpsc::Sender<()>) {
    let started = started.recv_timeout(Duration::from_secs(1));
    let _ = release.send(());
    assert_eq!(started, Ok(()), "the spawner was never invoked");
}

/// A non-keyed call runs setup on the runtime thread, so a caller's timer
/// cannot fire while the spawner is blocked. Once setup is offloaded, the
/// caller can abandon the call at its own deadline.
#[cfg(unix)]
#[tokio::test]
async fn non_keyed_spawn_is_interrupted_by_caller_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let (spawner, started, release) = stuck_spawner();
    let client = unreachable_uds_client(
        dir.path().join("missing.sock"),
        Duration::from_secs(5),
        Duration::from_millis(10),
        spawner,
    );

    let start = Instant::now();
    let outcome = tokio::time::timeout(Duration::from_millis(100), client.health()).await;
    let elapsed = start.elapsed();
    release_spawner(&started, &release);

    assert!(
        outcome.is_err(),
        "the caller's 100ms timeout did not fire during the spawn: {outcome:?}"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "the caller waited for the stuck spawner: {elapsed:?}"
    );
}

/// The connect budget includes spawn. A spawner that never returns must not
/// hold the call past that budget.
#[cfg(unix)]
#[tokio::test]
async fn uds_stuck_spawn_is_abandoned_at_connect_budget() {
    let dir = tempfile::tempdir().unwrap();
    let (spawner, started, release) = stuck_spawner();
    let client = unreachable_uds_client(
        dir.path().join("missing.sock"),
        Duration::from_millis(500),
        Duration::from_millis(10),
        spawner,
    );

    let start = Instant::now();
    let outcome = client.health().await;
    let elapsed = start.elapsed();
    release_spawner(&started, &release);

    assert!(
        elapsed < Duration::from_secs(2),
        "the call waited for the stuck spawner: {elapsed:?}"
    );
    assert_unavailable_within(elapsed, Duration::from_secs(2), outcome);
}

#[tokio::test]
async fn tcp_stuck_spawn_is_abandoned_at_connect_budget() {
    let dir = tempfile::tempdir().unwrap();
    let (spawner, started, release) = stuck_spawner();
    let client = unreachable_tcp_client(
        dir.path().join("missing.port"),
        Duration::from_millis(500),
        Duration::from_millis(10),
        spawner,
    );

    let start = Instant::now();
    let outcome = client.health().await;
    let elapsed = start.elapsed();
    release_spawner(&started, &release);

    assert!(
        elapsed < Duration::from_secs(2),
        "the call waited for the stuck spawner: {elapsed:?}"
    );
    assert_unavailable_within(elapsed, Duration::from_secs(2), outcome);
}
