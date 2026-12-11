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
    assert!(!handle.is_ready());
    let serve = tokio::spawn(serve_with_options(config, ServeOptions::default(), control));

    assert!(
        tokio::time::timeout(Duration::from_secs(5), handle.ready())
            .await
            .unwrap(),
        "ready must fire once the daemon owns its socket"
    );
    assert!(handle.is_ready());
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
    assert!(!handle.is_ready());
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_waits_for_admitted_ordinary_database_work() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path());
    let socket = config.socket_path.clone();
    let pid_path = config.pid_path.clone();
    let (control, handle) = serve_control();
    let serve = tokio::spawn(serve_with_options(config, ServeOptions::default(), control));
    assert!(handle.ready().await);

    // Initialize the project DB, then hold an external SQLite write transaction.
    let mut client = Client::connect(&socket).await;
    assert_eq!(
        client
            .send(
                "POST",
                "/v1/retrieve",
                Some(PROJECT),
                Some(json!({ "query": "seed", "scopeIds": {} })),
            )
            .await
            .status,
        hyper::StatusCode::OK
    );
    let external = kindling_service::KindlingService::open(&db_path(home.path())).unwrap();
    external
        .store()
        .connection()
        .execute_batch("BEGIN IMMEDIATE")
        .unwrap();

    // Send a complete ordinary observation write so request decoding finishes
    // and database work is admitted onto the writer before shutdown is asked.
    let socket_for_write = socket.clone();
    let write_req = tokio::spawn(async move {
        let mut client = Client::connect(&socket_for_write).await;
        client
            .send(
                "POST",
                "/v1/observations",
                Some(PROJECT),
                Some(json!({
                    "kind": "message",
                    "content": "admitted before shutdown",
                    "scopeIds": {}
                })),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    handle.shutdown();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !serve.is_finished(),
        "serve returned while admitted ordinary database work was still running"
    );
    assert!(
        socket.exists() && pid_path.exists(),
        "the socket and PID lock must stay held until admitted database work finishes"
    );

    external
        .store()
        .connection()
        .execute_batch("ROLLBACK")
        .unwrap();
    let resp = tokio::time::timeout(Duration::from_secs(5), write_req)
        .await
        .expect("admitted write must complete once lock is released")
        .unwrap();
    assert_eq!(resp.status, hyper::StatusCode::CREATED);

    let result = tokio::time::timeout(Duration::from_secs(5), serve)
        .await
        .expect("serve must finish once admitted work completes")
        .unwrap();
    assert!(result.is_ok(), "{result:?}");
    let row: i64 = external
        .store()
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM observations WHERE content = 'admitted before shutdown'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(row, 1, "admitted write committed before serve returned");
}

/// A connection that is still sending its request headers when the
/// [`kindling_server::CONNECTION_DRAIN`] bound expires outlives serve: hyper
/// keeps the connection task, with its router, after serve stops waiting.
/// Once serve has returned and another daemon owns the lock, a request
/// finished on that connection must be refused without touching the database.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_finished_after_serve_returns_is_refused() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    let home = tempfile::tempdir().unwrap();
    let config = config(home.path());
    let socket = config.socket_path.clone();
    let pid_path = config.pid_path.clone();
    let (control, handle) = serve_control();
    let serve = tokio::spawn(serve_with_options(config, ServeOptions::default(), control));
    assert!(handle.ready().await);

    let body = envelope().to_string();
    let mut raw = UnixStream::connect(&socket).unwrap();
    raw.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let head = format!(
        "POST /v1/generic-events HTTP/1.1\r\nHost: kindling\r\nX-Kindling-Project: {PROJECT}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    raw.write_all(head.as_bytes()).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    handle.shutdown();
    let result = tokio::time::timeout(Duration::from_secs(20), serve)
        .await
        .expect("serve stops waiting for the connection after the drain bound")
        .unwrap();
    assert!(result.is_ok(), "{result:?}");
    let _new_owner = acquire_pid_lock(&pid_path).expect("the lock is free once serve returns");

    raw.write_all(format!("\r\n{body}").as_bytes()).unwrap();
    let mut response = Vec::new();
    let mut buf = [0u8; 1024];
    while !response.windows(4).any(|w| w == b"\r\n\r\n") {
        // A timeout, reset or EOF all mean no answer; only a status line counts.
        match raw.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => response.extend_from_slice(&buf[..n]),
        }
    }
    let status_line = String::from_utf8_lossy(&response)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(
        status_line.starts_with("HTTP/1.1 503"),
        "a straggler request must be refused, got {status_line:?}"
    );
    assert!(
        !db_path(home.path()).exists(),
        "a straggler request must not open the project database"
    );
}

/// An HTTP request whose headers were already parsed has entered the router's
/// activity middleware, but if its body never finishes arriving, shutdown must
/// stop waiting once the drain bound elapses rather than hang indefinitely on
/// the request's activity guard.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_does_not_wait_indefinitely_for_an_admitted_stalled_request_body() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    let home = tempfile::tempdir().unwrap();
    let config = config(home.path());
    let socket = config.socket_path.clone();
    let pid_path = config.pid_path.clone();
    let (control, handle) = serve_control();
    let serve = tokio::spawn(serve_with_options(config, ServeOptions::default(), control));
    assert!(handle.ready().await);

    // Complete headers (`\r\n\r\n`) plus one body byte: hyper dispatches the
    // request into the router, so `RequestGuard::admit` has entered while the
    // body extractor is still waiting for the remaining bytes.
    let mut raw = UnixStream::connect(&socket).unwrap();
    raw.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    // Start sending request headers before shutdown so hyper keeps the
    // connection open in graceful shutdown instead of closing an idle socket.
    raw.write_all(b"POST /v1/observations HTTP/1.1\r\nHost: kindling\r\n")
        .unwrap();
    raw.flush().unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Trigger shutdown, then finish headers + one body byte 2 s into the 5 s
    // drain window: the request is admitted into the router with 3 s of drain
    // remaining (less than REQUEST_DECODE_TIMEOUT), so `activity.close()` at
    // CONNECTION_DRAIN expiry is what must cut off the stalled decode with 503.
    handle.shutdown();
    tokio::time::sleep(Duration::from_secs(2)).await;
    raw.write_all(
        format!(
            "X-Kindling-Project: {PROJECT}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: 1000000\r\n\
             \r\n\
             {{"
        )
        .as_bytes(),
    )
    .unwrap();
    raw.flush().unwrap();

    let after_admit = std::time::Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(5), serve)
        .await
        .expect("shutdown must cut off stalled decoding once CONNECTION_DRAIN elapses")
        .unwrap();
    assert!(result.is_ok(), "{result:?}");
    assert!(
        after_admit.elapsed() < Duration::from_millis(4500),
        "drain expiry must cut off decoding before a fresh 5 s decode timeout"
    );
    let _new_owner = acquire_pid_lock(&pid_path).expect("the lock is free once serve returns");

    let mut response = Vec::new();
    let mut buf = [0u8; 1024];
    while !response.windows(4).any(|w| w == b"\r\n\r\n") {
        match raw.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => response.extend_from_slice(&buf[..n]),
        }
    }
    let status_line = String::from_utf8_lossy(&response)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(
        status_line.starts_with("HTTP/1.1 503"),
        "stalled decode cut off by drain expiry must receive 503, got {status_line:?}"
    );
    assert!(
        !db_path(home.path()).exists(),
        "an undecoded request must not open the project database"
    );
}

#[tokio::test]
async fn serve_options_reach_every_project_the_daemon_serves() {
    use kindling_server::GenericEventServerSettings;

    let home = tempfile::tempdir().unwrap();
    let config = config(home.path());
    let socket = config.socket_path.clone();
    let mut settings = GenericEventServerSettings::default();
    settings.project_quota_bytes = Some(3);
    let mut options = ServeOptions::default();
    options.generic_events = settings;
    let (control, handle) = serve_control();
    let serve = tokio::spawn(serve_with_options(config, options, control));
    assert!(handle.ready().await);

    let mut client = Client::connect(&socket).await;
    for project in [PROJECT, "/tmp/serve-control/other"] {
        let response = client
            .send(
                "POST",
                "/v1/generic-events",
                Some(project),
                Some(envelope()),
            )
            .await;
        assert_eq!(
            response.status,
            hyper::StatusCode::INSUFFICIENT_STORAGE,
            "{project}"
        );
        assert_eq!(response.json()["code"], "quota_exceeded", "{project}");
    }
    let health = client.send("GET", "/v1/health", None, None).await.json();
    assert_eq!(health["features"][0]["limits"]["projectQuotaBytes"], 3);

    handle.shutdown();
    let result = tokio::time::timeout(Duration::from_secs(10), serve)
        .await
        .unwrap()
        .unwrap();
    assert!(result.is_ok(), "{result:?}");
}

fn instance_header(response: &support::TestResponse) -> Option<&str> {
    response
        .headers
        .get(kindling_types::DAEMON_INSTANCE_HEADER)
        .map(|value| value.to_str().unwrap())
}

/// KINTEG-016: each serve call, even two in one process on the same home, has
/// its own instance id. The handle reports it only once the daemon is ready,
/// and every response carries it. Health does not.
#[tokio::test]
async fn each_serve_call_has_its_own_instance_id_on_every_response() {
    let home = tempfile::tempdir().unwrap();
    let mut seen = Vec::new();
    for _ in 0..2 {
        let config = config(home.path());
        let socket = config.socket_path.clone();
        let (control, handle) = serve_control();
        assert_eq!(
            handle.instance_id(),
            None,
            "no id before the daemon is ready"
        );
        let serve = tokio::spawn(serve_with_options(config, ServeOptions::default(), control));
        assert!(tokio::time::timeout(Duration::from_secs(5), handle.ready())
            .await
            .unwrap());
        let id = handle.instance_id().expect("a ready daemon has an id");
        assert_eq!(id.len(), 32, "{id}");
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{id}"
        );

        {
            let mut client = Client::connect(&socket).await;
            let health = client.send("GET", "/v1/health", None, None).await;
            assert_eq!(instance_header(&health), Some(id.as_str()));
            assert!(health.json().get("instanceId").is_none());
            let missing = client.send("GET", "/v1/no-such-route", None, None).await;
            assert_eq!(missing.status, hyper::StatusCode::NOT_FOUND);
            assert_eq!(instance_header(&missing), Some(id.as_str()));
        }

        handle.shutdown();
        let result = tokio::time::timeout(Duration::from_secs(10), serve)
            .await
            .unwrap()
            .unwrap();
        assert!(result.is_ok(), "{result:?}");
        seen.push(id);
    }
    assert_ne!(seen[0], seen[1], "a new serve call is a new daemon");
}

/// KINTEG-016: the id is never the loopback-TCP bearer secret, which health
/// and 401 responses would otherwise leak to an unauthenticated caller.
#[tokio::test]
async fn the_instance_id_is_not_the_tcp_secret() {
    let home = tempfile::tempdir().unwrap();
    let config = ServerConfig {
        transport: kindling_server::Transport::Tcp,
        ..config(home.path())
    };
    // `k.port` is a custom rendezvous, so the daemon's `token_path_for`
    // appends `.token` to the full filename (not the legacy `kindling.token`).
    let mut token_name = config.port_path.file_name().unwrap().to_os_string();
    token_name.push(".token");
    let token_path = config.port_path.with_file_name(token_name);
    let (control, handle) = serve_control();
    let serve = tokio::spawn(serve_with_options(config, ServeOptions::default(), control));
    assert!(tokio::time::timeout(Duration::from_secs(5), handle.ready())
        .await
        .unwrap());
    let id = handle.instance_id().unwrap();
    let credentials = std::fs::read_to_string(token_path).unwrap();
    let secret = credentials.lines().nth(1).unwrap();
    assert!(!secret.is_empty());
    assert_ne!(id, secret);
    assert!(!secret.contains(&id) && !id.contains(secret));

    handle.shutdown();
    let result = tokio::time::timeout(Duration::from_secs(10), serve)
        .await
        .unwrap()
        .unwrap();
    assert!(result.is_ok(), "{result:?}");
}
