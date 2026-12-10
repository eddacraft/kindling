//! Request-timeout configuration for the runtime's client (#362).
//!
//! `RuntimeConfig::with_request_timeout` sets the per-request budget of the
//! `Client` the runtime builds, so it bounds the start-up health probe, every
//! `runtime.client()` call and every `runtime.spooled_client()` delivery. The
//! default stays `DEFAULT_REQUEST_TIMEOUT` (30 s).
#![cfg(all(unix, feature = "client"))]

use std::time::{Duration, Instant};

use kindling_runtime::{
    ClientError, Runtime, RuntimeConfig, RuntimeError, SpawnStrategy, DEFAULT_REQUEST_TIMEOUT,
};

const PROJECT: &str = "/tmp/kindling-runtime-test/request-timeout";
/// Request budget used against the stalled listener.
const BUDGET: Duration = Duration::from_millis(200);
/// Upper bound on how late the deadline may fire (scheduling slack on a busy CI
/// runner). A fixed one-second timeout must miss this window, and it stays far
/// below the 30 s default it must beat.
const SLACK: Duration = Duration::from_millis(400);
/// Outer guard so a regression fails the test instead of stalling the suite.
const GUARD: Duration = Duration::from_secs(10);

/// Behaviour 1: Every constructor starts from the client's 30 s default, which the
/// runtime re-exports at its root.
#[test]
fn constructors_default_to_client_request_timeout() {
    assert_eq!(DEFAULT_REQUEST_TIMEOUT, Duration::from_secs(30));
    assert_eq!(
        DEFAULT_REQUEST_TIMEOUT,
        kindling_client::DEFAULT_REQUEST_TIMEOUT
    );

    let home = tempfile::tempdir().unwrap();
    let with_home = RuntimeConfig::with_home(home.path(), PROJECT, SpawnStrategy::AttachOnly);
    assert_eq!(with_home.request_timeout(), DEFAULT_REQUEST_TIMEOUT);

    let embedded = RuntimeConfig::embedded(PROJECT);
    assert_eq!(embedded.request_timeout(), DEFAULT_REQUEST_TIMEOUT);

    let from_default = RuntimeConfig::from_default_home(PROJECT).expect("home is set in tests");
    assert_eq!(from_default.request_timeout(), DEFAULT_REQUEST_TIMEOUT);
}

/// Behaviour 2: The builder sets the budget and leaves every other field as it was.
#[test]
fn with_request_timeout_sets_only_the_budget() {
    let home = tempfile::tempdir().unwrap();
    let mut base = RuntimeConfig::with_home(home.path(), PROJECT, SpawnStrategy::AttachOnly);
    base.spool_path = Some(home.path().join("custom-spool.ndjson"));

    let tuned = base.clone().with_request_timeout(Duration::from_secs(3));

    assert_eq!(tuned.request_timeout(), Duration::from_secs(3));
    assert_eq!(tuned.kindling_home, base.kindling_home);
    assert_eq!(tuned.project_root, base.project_root);
    assert_eq!(tuned.spool_path, base.spool_path);
    assert_eq!(tuned.spawn, base.spawn);
}

/// Behaviour 3: A started runtime's client carries the configured budget; with no
/// builder call it carries the 30 s default. The spooled client wraps a clone
/// of this same client, so spool deliveries use the same budget. Timeout
/// behaviour of a post-start request is
/// `post_start_request_fails_within_budget`.
#[cfg(feature = "embedded-daemon")]
#[tokio::test]
async fn started_runtime_client_uses_configured_budget() {
    let home = tempfile::tempdir().unwrap();
    let config = RuntimeConfig::with_home(home.path(), PROJECT, SpawnStrategy::Embedded)
        .with_request_timeout(Duration::from_secs(3));
    let runtime = Runtime::start(config).await.expect("embedded start");
    assert_eq!(runtime.client().request_timeout(), Duration::from_secs(3));
    runtime.shutdown().await.expect("shutdown");

    let home = tempfile::tempdir().unwrap();
    let config = RuntimeConfig::with_home(home.path(), PROJECT, SpawnStrategy::Embedded);
    let runtime = Runtime::start(config).await.expect("embedded start");
    assert_eq!(runtime.client().request_timeout(), DEFAULT_REQUEST_TIMEOUT);
    runtime.shutdown().await.expect("shutdown");
}

/// Behaviour 4: Against a daemon that accepts and never replies, `Runtime::start` gives
/// up on its health probe after the configured budget instead of the 30 s
/// default, with the client's timeout error.
#[tokio::test]
async fn start_against_stalled_daemon_fails_within_budget() {
    let home = tempfile::tempdir().unwrap();
    let listener =
        tokio::net::UnixListener::bind(home.path().join("kindling.sock")).expect("bind socket");
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });

    let config = RuntimeConfig::with_home(home.path(), PROJECT, SpawnStrategy::AttachOnly)
        .with_request_timeout(BUDGET);

    let start = Instant::now();
    let outcome = tokio::time::timeout(GUARD, Runtime::start(config))
        .await
        .expect("Runtime::start hung past the outer guard: budget not applied");
    assert_timeout_outcome(start.elapsed(), outcome);
}

/// Behaviour 5: After a successful start, a later request on `runtime.client()`
/// still uses the configured budget, not the 30 s default. The listener answers
/// the start-up probe and then holds every later connection.
#[tokio::test]
async fn post_start_request_fails_within_budget() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let home = tempfile::tempdir().unwrap();
    let listener =
        tokio::net::UnixListener::bind(home.path().join("kindling.sock")).expect("bind socket");
    let health = serde_json::json!({
        "version": "test",
        "schemaVersion": kindling_store::wire_version(),
        "supportedKinds": [],
        "storagePath": home.path().display().to_string(),
        "kindRegistry": [],
        "features": [],
        "projects": [],
    })
    .to_string();
    tokio::spawn(async move {
        let mut held = Vec::new();
        let mut answered_probe = false;
        while let Ok((mut stream, _)) = listener.accept().await {
            if answered_probe {
                held.push(stream);
                continue;
            }
            answered_probe = true;
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).await.expect("read start probe");
                assert!(n > 0, "client closed before sending the start probe");
                request.extend_from_slice(&buf[..n]);
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\n\r\n{health}",
                health.len()
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write health");
            held.push(stream);
        }
    });

    let config = RuntimeConfig::with_home(home.path(), PROJECT, SpawnStrategy::AttachOnly)
        .with_request_timeout(BUDGET);
    let runtime = tokio::time::timeout(GUARD, Runtime::start(config))
        .await
        .expect("Runtime::start hung past the outer guard")
        .expect("start must succeed against a daemon that answers health");

    let start = Instant::now();
    let outcome = tokio::time::timeout(GUARD, runtime.client().health())
        .await
        .expect("post-start request hung past the outer guard: budget not applied");
    let elapsed = start.elapsed();
    assert!(elapsed >= BUDGET, "gave up before the budget: {elapsed:?}");
    assert!(elapsed < BUDGET + SLACK, "gave up too late: {elapsed:?}");
    match outcome {
        Err(ClientError::Http(msg)) => assert!(
            msg.contains("timed out after"),
            "timeout error should say so: {msg}"
        ),
        other => panic!("expected ClientError::Http timeout, got {other:?}"),
    }
}

fn assert_timeout_outcome(elapsed: Duration, outcome: Result<Runtime, RuntimeError>) {
    assert!(elapsed >= BUDGET, "gave up before the budget: {elapsed:?}");
    assert!(elapsed < BUDGET + SLACK, "gave up too late: {elapsed:?}");
    match outcome {
        Err(RuntimeError::Client(ClientError::Http(msg))) => assert!(
            msg.contains("timed out after"),
            "timeout error should say so: {msg}"
        ),
        Err(other) => panic!("expected ClientError::Http timeout, got {other:?}"),
        Ok(_) => panic!("start must fail against a stalled daemon"),
    }
}
