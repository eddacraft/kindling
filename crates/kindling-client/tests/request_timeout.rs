//! Request-deadline regressions (#341).
//!
//! `connect_timeout` bounds only reaching (or spawning) the daemon. Once a
//! connection is accepted, the HTTP exchange is bounded by the client's
//! request timeout, so a daemon that accepts and then stalls produces a
//! transport error instead of hanging the caller.

mod support;
#[path = "support/tls.rs"]
mod tls;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kindling_client::{
    Client, ClientConfig, ClientError, Spawner, Transport, DEFAULT_REQUEST_TIMEOUT,
};
use support::{schema_version_u32, TestDaemon};

const PROJECT: &str = "/tmp/kindling-client-test/request-timeout";
/// Request budget used against the stalled listeners.
const BUDGET: Duration = Duration::from_millis(200);
/// Upper bound on how late the deadline may fire (scheduling slack on a busy CI
/// runner). A fixed one-second timeout must miss this window.
const SLACK: Duration = Duration::from_millis(400);
/// Outer wait for the stalled peer to observe EOF after we drop the connection.
const RELEASE_WAIT: Duration = Duration::from_secs(2);
/// Outer guard so a regression fails the test instead of stalling the suite.
const GUARD: Duration = Duration::from_secs(10);

/// Accept every connection on `listener` and hold it open without ever
/// writing a response: a daemon wedged after `accept`.
#[cfg(unix)]
fn stall_uds(listener: tokio::net::UnixListener) {
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
}

fn stall_tcp(listener: tls::TestListener) {
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
}

fn config(socket_path: PathBuf, port_path: PathBuf, transport: Transport) -> ClientConfig {
    ClientConfig {
        socket_path,
        port_path,
        project_root: PROJECT.to_string(),
        expected_schema_version: schema_version_u32(),
        connect_timeout: Duration::from_secs(2),
        poll_interval: Duration::from_millis(10),
        spawn: Spawner::custom(|| panic!("spawner must not run: the listener is up")),
        transport,
        spawn_log_path: None,
    }
}

/// A UDS client whose daemon accepts connections and never answers.
#[cfg(unix)]
fn stalled_uds_client(dir: &Path) -> Client {
    let socket_path = dir.join("stalled.sock");
    stall_uds(tokio::net::UnixListener::bind(&socket_path).expect("bind stalled socket"));
    Client::with_config(config(socket_path, dir.join("unused.port"), Transport::Uds))
        .with_request_timeout(BUDGET)
}

/// Await `fut` under the outer guard and assert it failed with the request
/// deadline's transport error within `[BUDGET, BUDGET + SLACK)`.
async fn assert_times_out<T: std::fmt::Debug>(
    fut: impl std::future::Future<Output = Result<T, ClientError>>,
) {
    assert_times_out_after(fut, BUDGET, SLACK).await;
}

/// As [`assert_times_out`], with an explicit budget and slack window.
async fn assert_times_out_after<T: std::fmt::Debug>(
    fut: impl std::future::Future<Output = Result<T, ClientError>>,
    budget: Duration,
    slack: Duration,
) {
    let start = Instant::now();
    let outcome = tokio::time::timeout(GUARD, fut)
        .await
        .expect("client call hung past the outer guard: no request deadline");
    let elapsed = start.elapsed();
    assert!(
        elapsed >= budget,
        "deadline fired before the budget: {elapsed:?} < {budget:?}"
    );
    assert!(
        elapsed < budget + slack,
        "deadline fired too late: {elapsed:?}"
    );
    match outcome {
        Err(ClientError::Http(msg)) => assert!(
            msg.contains("timed out after"),
            "timeout error should say so: {msg}"
        ),
        other => panic!("expected ClientError::Http timeout, got {other:?}"),
    }
}

#[test]
fn default_request_timeout_is_thirty_seconds() {
    assert_eq!(DEFAULT_REQUEST_TIMEOUT, Duration::from_secs(30));
    let dir = tempfile::tempdir().unwrap();
    let client = Client::with_config(config(
        dir.path().join("k.sock"),
        dir.path().join("k.port"),
        Transport::default(),
    ));
    assert_eq!(client.request_timeout(), DEFAULT_REQUEST_TIMEOUT);
    let tuned = client.with_request_timeout(Duration::from_secs(3));
    assert_eq!(tuned.request_timeout(), Duration::from_secs(3));
}

#[cfg(unix)]
#[tokio::test]
async fn stalled_uds_daemon_times_out_bodyless_request() {
    let dir = tempfile::tempdir().unwrap();
    let client = stalled_uds_client(dir.path());
    assert_times_out(client.health()).await;
}

#[cfg(unix)]
#[tokio::test]
async fn stalled_uds_daemon_times_out_request_with_body() {
    let dir = tempfile::tempdir().unwrap();
    let client = stalled_uds_client(dir.path());
    assert_times_out(client.append_observation(message_input("stalled"), None, None)).await;
}

#[tokio::test]
async fn stalled_tcp_daemon_times_out() {
    let dir = tempfile::tempdir().unwrap();
    stall_tcp(tls::TestListener::bind(dir.path()).await);
    let port_path = dir.path().join("kindling.port");

    let client = Client::with_config(config(
        dir.path().join("unused.sock"),
        port_path,
        Transport::Tcp,
    ))
    .with_request_timeout(BUDGET);
    assert_times_out(client.health()).await;
}

/// Request body for the stalled-upload tests: far larger than any loopback
/// socket buffer (UDS or autotuned TCP), so most of it is still unsent when the
/// listener stops reading.
const UPLOAD_BODY_BYTES: usize = 16 * 1024 * 1024;
/// How much the stalled listener reads before it stops: past the request head
/// and into the body.
const UPLOAD_PREFIX_BYTES: usize = 64 * 1024;
/// Upper bound on how long after the listener stalls the deadline may fire.
/// Generous, so CPU load cannot flake it; a regression that leaves the upload
/// unbounded hangs until `GUARD` instead. Measured from the stall, not from the
/// call, because building and serialising the large body happens before the
/// request deadline starts and takes seconds on a loaded runner.
const UPLOAD_SLACK: Duration = Duration::from_secs(5);

/// What a stalled-upload listener reports back to the test.
struct StalledUpload {
    /// When the listener stopped reading.
    stalled_at: tokio::sync::oneshot::Receiver<Instant>,
    /// Tells the listener to drain the connection once the client gave up.
    drain: tokio::sync::oneshot::Sender<()>,
    /// Total request bytes that reached the listener, sent after the drain.
    total: tokio::sync::oneshot::Receiver<usize>,
}

/// Serve one connection from `accept` as a daemon that wedges partway through
/// the request body: read `UPLOAD_PREFIX_BYTES`, then stop reading and hold
/// the connection open. When the test signals `drain`, read everything the
/// client managed to send until EOF and report the total, which shows whether
/// the client finished uploading before the deadline fired.
fn stall_upload<S, F>(accept: F) -> StalledUpload
where
    S: tokio::io::AsyncRead + Unpin + Send + 'static,
    F: std::future::Future<Output = S> + Send + 'static,
{
    use tokio::io::AsyncReadExt;
    use tokio::sync::oneshot;

    let (stalled_tx, stalled_at) = oneshot::channel();
    let (drain, drain_rx) = oneshot::channel::<()>();
    let (total_tx, total) = oneshot::channel();
    tokio::spawn(async move {
        let mut stream = accept.await;
        let mut buf = vec![0u8; 64 * 1024];
        let mut read = 0;
        while read < UPLOAD_PREFIX_BYTES {
            match stream.read(&mut buf[..UPLOAD_PREFIX_BYTES - read]).await {
                Ok(0) | Err(_) => break,
                Ok(n) => read += n,
            }
        }
        let _ = stalled_tx.send(Instant::now());
        if drain_rx.await.is_err() {
            return;
        }
        loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => read += n,
            }
        }
        let _ = total_tx.send(read);
    });
    StalledUpload {
        stalled_at,
        drain,
        total,
    }
}

/// Run `append` against a listener that stalls mid-body and assert the request
/// deadline cut the upload off: the call fails with the timeout error soon
/// after the stall, and fewer bytes than the body ever reached the listener.
async fn assert_stalled_upload_times_out<T: std::fmt::Debug>(
    append: impl std::future::Future<Output = Result<T, ClientError>>,
    listener: StalledUpload,
) {
    let start = Instant::now();
    let outcome = tokio::time::timeout(GUARD, append)
        .await
        .expect("upload hung past the outer guard: the deadline does not cover the body");
    let returned_at = Instant::now();
    match outcome {
        Err(ClientError::Http(msg)) => assert!(
            msg.contains("timed out after"),
            "timeout error should say so: {msg}"
        ),
        other => panic!("expected ClientError::Http timeout, got {other:?}"),
    }
    assert!(
        returned_at - start >= BUDGET,
        "deadline fired before the budget: {:?} < {BUDGET:?}",
        returned_at - start
    );
    let stalled_at = listener
        .stalled_at
        .await
        .expect("listener never reached the body: no stall during upload");
    let after_stall = returned_at.saturating_duration_since(stalled_at);
    assert!(
        after_stall < BUDGET + UPLOAD_SLACK,
        "deadline fired too late after the stall: {after_stall:?}"
    );

    listener.drain.send(()).expect("listener task ended early");
    // Draining what the client sent can take a while through debug-build TLS
    // on a loaded runner, so allow up to the outer guard.
    let total = tokio::time::timeout(GUARD, listener.total)
        .await
        .expect("connection still open after the timeout: not released")
        .expect("listener task ended without draining");
    assert!(
        total >= UPLOAD_PREFIX_BYTES,
        "listener received only {total} bytes: the upload never reached the body"
    );
    assert!(
        total < UPLOAD_BODY_BYTES,
        "listener received {total} bytes, at least the whole body: the stall was not during upload"
    );
}

/// A UDS daemon that stops reading partway through a multi-MiB request body is
/// cut off by the request deadline, not only one that stalls before answering.
#[cfg(unix)]
#[tokio::test]
async fn stalled_uds_upload_times_out() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("stalled-upload.sock");
    let listener = tokio::net::UnixListener::bind(&socket_path).expect("bind socket");
    let stalled = stall_upload(async move { listener.accept().await.expect("accept").0 });

    let client = Client::with_config(config(
        socket_path,
        dir.path().join("unused.port"),
        Transport::Uds,
    ))
    .with_request_timeout(BUDGET);
    let body = "x".repeat(UPLOAD_BODY_BYTES);
    assert_stalled_upload_times_out(
        client.append_observation(message_input(&body), None, None),
        stalled,
    )
    .await;
}

/// As [`stalled_uds_upload_times_out`], over the TLS loopback TCP transport.
#[tokio::test]
async fn stalled_tcp_upload_times_out() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tls::TestListener::bind(dir.path()).await;
    let stalled = stall_upload(async move { listener.accept().await.expect("accept").0 });

    let client = Client::with_config(config(
        dir.path().join("unused.sock"),
        dir.path().join("kindling.port"),
        Transport::Tcp,
    ))
    .with_request_timeout(BUDGET);
    let body = "x".repeat(UPLOAD_BODY_BYTES);
    assert_stalled_upload_times_out(
        client.append_observation(message_input(&body), None, None),
        stalled,
    )
    .await;
}

/// A daemon that delays the response head, then never sends the promised body,
/// is still cut off by the one deadline started at the request: headers and
/// body share it. Prompt headers would let a restarted body timer look like
/// that same deadline. The connection is released, so the daemon side sees EOF
/// once the client gives up.
#[cfg(unix)]
#[tokio::test]
async fn stalled_response_body_times_out_and_releases_connection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Headers consume this much of the budget before the body stalls, so a
    // fresh body timer would miss SHARED_BUDGET + SHARED_SLACK.
    const HEADER_DELAY: Duration = Duration::from_millis(350);
    const SHARED_BUDGET: Duration = Duration::from_millis(500);
    // Must stay below HEADER_DELAY: a restarted body timer fires at about
    // HEADER_DELAY + SHARED_BUDGET.
    const SHARED_SLACK: Duration = Duration::from_millis(200);

    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("stalled-body.sock");
    let listener = tokio::net::UnixListener::bind(&socket_path).expect("bind socket");
    let (eof_tx, eof_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        // Read the request head, wait, then promise a body that never comes.
        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut buf).await.expect("read request");
            assert!(n > 0, "client closed before sending its request");
            request.extend_from_slice(&buf[..n]);
        }
        tokio::time::sleep(HEADER_DELAY).await;
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                  content-length: 1024\r\n\r\n{\"version\":",
            )
            .await
            .expect("write partial response");
        // Hold the connection open until the client drops it.
        loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        let _ = eof_tx.send(());
    });

    let client = Client::with_config(config(
        socket_path,
        dir.path().join("unused.port"),
        Transport::Uds,
    ))
    .with_request_timeout(SHARED_BUDGET);
    assert_times_out_after(client.health(), SHARED_BUDGET, SHARED_SLACK).await;

    tokio::time::timeout(RELEASE_WAIT, eof_rx)
        .await
        .expect("connection still open after the timeout: not released")
        .expect("listener task ended without seeing EOF");
}

/// A responsive daemon is unaffected by a tight (but realistic) budget, across
/// bodyless, body-carrying, and data-endpoint calls on one client.
#[cfg(unix)]
#[tokio::test]
async fn responsive_daemon_is_unaffected_by_request_timeout() {
    let daemon = TestDaemon::start().await;
    // Warm up with the default budget: the first data call creates the project
    // database, which can take many seconds on a slow disk and is not what this
    // test measures.
    let capsule = daemon
        .client(PROJECT)
        .open_capsule(
            kindling_client::CapsuleType::Session,
            "request timeout",
            kindling_client::ScopeIds {
                session_id: Some("s-timeout".to_string()),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("open capsule (creates the project database)");

    let client = daemon
        .client(PROJECT)
        .with_request_timeout(Duration::from_secs(2));
    client.health().await.expect("health within budget");
    client
        .append_observation(message_input("fits in the budget"), None, None)
        .await
        .expect("append within budget");
    let open = client
        .get_open_capsule("s-timeout")
        .await
        .expect("query within budget")
        .expect("capsule is open");
    assert_eq!(open.id, capsule.id);
}

/// A request timeout is a connectivity failure for durable emit: the append is
/// spooled for later replay rather than propagated.
#[cfg(all(unix, feature = "spool"))]
#[tokio::test]
async fn spooled_client_spools_append_that_times_out() {
    use kindling_client::spool::{AppendOutcome, SpooledClient};

    let dir = tempfile::tempdir().unwrap();
    let spool_path = dir.path().join("spool.ndjson");
    let spooled = SpooledClient::new(stalled_uds_client(dir.path()), spool_path.clone());

    let start = Instant::now();
    let outcome = tokio::time::timeout(
        GUARD,
        spooled.append_observation(message_input("spool me"), None, None),
    )
    .await
    .expect("spooled append hung past the outer guard")
    .expect("a timeout must spool, not propagate");
    assert!(start.elapsed() < BUDGET + SLACK);
    assert!(
        matches!(outcome, AppendOutcome::Spooled),
        "expected Spooled, got {outcome:?}"
    );

    let status = spooled.spool_status().await.expect("spool status");
    assert_eq!(status.pending_count, 1);
    let spooled_text = std::fs::read_to_string(&spool_path).expect("spool file written");
    assert!(spooled_text.contains("spool me"));
}

fn message_input(content: &str) -> kindling_client::ObservationInput {
    kindling_client::ObservationInput {
        id: None,
        kind: kindling_client::ObservationKind::Message,
        content: content.to_string(),
        provenance: None,
        ts: None,
        scope_ids: kindling_client::ScopeIds {
            session_id: Some("s1".to_string()),
            repo_id: Some(PROJECT.to_string()),
            ..Default::default()
        },
        redacted: None,
    }
}
