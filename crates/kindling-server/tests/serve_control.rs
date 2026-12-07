//! Lifecycle tests for `serve_with_options`: readiness, shutdown and the
//! in-flight drain.
//!
//! Unix-only: the shared `support` client talks HTTP over a Unix domain socket.

#![cfg(unix)]

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use kindling_server::{
    acquire_pid_lock, serve_control, serve_with_options, ServeOptions, ServerConfig, ServerError,
};
use serde_json::json;
use support::Client;

const PROJECT: &str = "/tmp/serve-control/proj";

fn config(home: &Path) -> ServerConfig {
    ServerConfig {
        socket_path: home.join("k.sock"),
        kindling_home: home.to_path_buf(),
        pid_path: home.join("k.pid"),
        port_path: home.join("k.port"),
        idle_timeout: Duration::from_secs(3600),
        transport: kindling_server::Transport::default(),
    }
}

fn envelope() -> serde_json::Value {
    json!({
        "envelopeVersion": 1,
        "schemaName": "example.audit",
        "schemaVersion": 1,
        "key": "drained",
        "scopeIds": {},
        "payload": "eyJrIjoidiJ9"
    })
}

fn db_path(home: &Path) -> PathBuf {
    kindling_store::project_db_path(home, PROJECT)
}

#[tokio::test]
async fn ready_fires_once_the_daemon_listens_and_shutdown_stops_it() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path());
    let socket = config.socket_path.clone();
    let (control, handle) = serve_control();
    let serve = tokio::spawn(serve_with_options(config, ServeOptions::default(), control));

    assert!(
        tokio::time::timeout(Duration::from_secs(5), handle.ready())
            .await
            .unwrap(),
        "ready must fire once the daemon owns its socket"
    );
    let mut client = Client::connect(&socket).await;
    assert_eq!(
        client.send("GET", "/v1/health", None, None).await.status,
        hyper::StatusCode::OK
    );

    handle.shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), serve)
        .await
        .expect("shutdown must stop serve")
        .unwrap();
    assert!(result.is_ok(), "{result:?}");
    assert!(!socket.exists(), "the socket is removed on shutdown");
}

#[tokio::test]
async fn a_shutdown_requested_before_serve_starts_still_stops_it() {
    let home = tempfile::tempdir().unwrap();
    let (control, handle) = serve_control();
    handle.shutdown();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        serve_with_options(config(home.path()), ServeOptions::default(), control),
    )
    .await
    .expect("a sticky shutdown must stop serve");
    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test]
async fn a_daemon_that_loses_the_pid_lock_never_reports_ready() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path());
    let _owner = acquire_pid_lock(&config.pid_path).unwrap();
    let (control, handle) = serve_control();
    let result = serve_with_options(config, ServeOptions::default(), control).await;
    assert!(
        matches!(result, Err(ServerError::AlreadyRunning(_))),
        "{result:?}"
    );
    assert!(
        !handle.ready().await,
        "ready must report false when serve ends first"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_waits_for_keyed_work_whose_client_went_away() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path());
    let socket = config.socket_path.clone();
    let pid_path = config.pid_path.clone();
    let (control, handle) = serve_control();
    let serve = tokio::spawn(serve_with_options(config, ServeOptions::default(), control));
    assert!(handle.ready().await);

    // Create the project database, then hold its write lock from outside.
    let mut client = Client::connect(&socket).await;
    let lookup = json!({ "schemaName": "example.audit", "key": "drained" });
    client
        .send(
            "POST",
            "/v1/generic-events/lookup",
            Some(PROJECT),
            Some(lookup),
        )
        .await;
    let external = kindling_service::KindlingService::open(&db_path(home.path())).unwrap();
    external
        .store()
        .connection()
        .execute_batch("BEGIN IMMEDIATE")
        .unwrap();

    // The append waits on the lock inside its blocking task. Its client then
    // disconnects, so only the in-flight drain can keep serve alive.
    let socket_for_append = socket.clone();
    let append = tokio::spawn(async move {
        let mut client = Client::connect(&socket_for_append).await;
        client
            .send(
                "POST",
                "/v1/generic-events",
                Some(PROJECT),
                Some(envelope()),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    append.abort();
    let _ = append.await;
    handle.shutdown();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !serve.is_finished(),
        "serve returned while a keyed task was still running"
    );
    assert!(
        socket.exists() && pid_path.exists(),
        "the socket and PID lock must stay held until keyed work drains"
    );

    // Releasing the lock lets the keyed task commit; serve then finishes.
    external
        .store()
        .connection()
        .execute_batch("ROLLBACK")
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), serve)
        .await
        .expect("serve must finish once in-flight work drains")
        .unwrap();
    assert!(result.is_ok(), "{result:?}");
    let row: i64 = external
        .store()
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM generic_events WHERE event_key = 'drained'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        row, 1,
        "the drained keyed task committed before serve returned"
    );
}
