//! Lifecycle tests for `serve_with_options`: readiness, shutdown and the
//! in-flight drain.
//!
//! The tests that shutdown waits for admitted database work
//! (`shutdown_waits_for_*`) live with the crate's unit tests in `src/lib.rs`:
//! they use a test-only hook to know the work has entered its blocking task
//! before they ask for shutdown.
//!
//! Unix-only: the shared `support` client talks HTTP over a Unix domain socket.

#![cfg(unix)]

mod support;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use kindling_server::{
    acquire_pid_lock, serve_control, serve_with_options, ServeControl, ServeHandle, ServeOptions,
    ServerConfig, ServerError,
};
use serde_json::json;
use support::Client;
use tokio::task::JoinHandle;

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

/// How long a test waits for a daemon to report ready, or for serve to refuse
/// to start. Readiness takes milliseconds; this is generous so a loaded CI
/// runner is never mistaken for a hang.
const READY_DEADLINE: Duration = Duration::from_secs(30);

/// How long a test waits for serve to return after shutdown when the test
/// asserts nothing about how quickly it stops. It covers the
/// [`kindling_server::CONNECTION_DRAIN`] bound with room for a slow runner.
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(30);

/// Await `future`, failing the test with a message naming `what` if it has not
/// finished within `deadline`, so a wait that never ends fails instead of
/// hanging the suite.
async fn within<F: Future>(deadline: Duration, what: &str, future: F) -> F::Output {
    match tokio::time::timeout(deadline, future).await {
        Ok(output) => output,
        Err(_) => panic!("timed out after {deadline:?} waiting for {what}"),
    }
}

/// A serve call spawned on the test runtime, with its handle.
///
/// Dropping the guard, including while a failed assertion unwinds, requests
/// shutdown and aborts the serve task, so a failing test never leaves a daemon
/// holding its socket and PID lock while the rest of the suite runs.
struct ServeGuard {
    handle: ServeHandle,
    task: Option<JoinHandle<Result<(), ServerError>>>,
}

impl ServeGuard {
    fn spawn(config: ServerConfig, options: ServeOptions) -> Self {
        let (control, handle) = serve_control();
        Self::spawn_with(control, handle, config, options)
    }

    /// Spawn serve with a control pair the test has already inspected.
    fn spawn_with(
        control: ServeControl,
        handle: ServeHandle,
        config: ServerConfig,
        options: ServeOptions,
    ) -> Self {
        let task = tokio::spawn(serve_with_options(config, options, control));
        Self {
            handle,
            task: Some(task),
        }
    }

    /// Wait, within [`READY_DEADLINE`], for the daemon to report ready.
    async fn ready(&self) -> bool {
        within(
            READY_DEADLINE,
            "the daemon to report ready",
            self.handle.ready(),
        )
        .await
    }

    /// Wait, within `deadline`, for serve to return, and return its result.
    /// This does not request shutdown. On timeout the task stays in the guard,
    /// so the panic's unwind aborts it.
    async fn join(&mut self, deadline: Duration, what: &str) -> Result<(), ServerError> {
        let task = self.task.as_mut().expect("serve was already joined");
        let joined = within(deadline, what, task).await;
        self.task = None;
        joined.expect("serve task panicked")
    }
}

impl Drop for ServeGuard {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            self.handle.shutdown();
            task.abort();
        }
    }
}

#[tokio::test]
async fn ready_fires_once_the_daemon_listens_and_shutdown_stops_it() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path());
    let socket = config.socket_path.clone();
    let (control, handle) = serve_control();
    assert!(!handle.is_ready());
    let mut serve = ServeGuard::spawn_with(control, handle, config, ServeOptions::default());
    assert!(
        serve.ready().await,
        "ready must fire once the daemon owns its socket"
    );
    assert!(serve.handle.is_ready());
    let mut client = Client::connect(&socket).await;
    assert_eq!(
        client.send("GET", "/v1/health", None, None).await.status,
        hyper::StatusCode::OK
    );

    serve.handle.shutdown();
    let result = serve
        .join(SHUTDOWN_DEADLINE, "shutdown to stop serve")
        .await;
    assert!(result.is_ok(), "{result:?}");
    assert!(!socket.exists(), "the socket is removed on shutdown");
}

#[tokio::test]
async fn a_shutdown_requested_before_serve_starts_still_stops_it() {
    let home = tempfile::tempdir().unwrap();
    let (control, handle) = serve_control();
    handle.shutdown();
    let result = within(
        SHUTDOWN_DEADLINE,
        "a sticky shutdown to stop serve",
        serve_with_options(config(home.path()), ServeOptions::default(), control),
    )
    .await;
    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test]
async fn a_daemon_that_loses_the_pid_lock_never_reports_ready() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path());
    let _owner = acquire_pid_lock(&config.pid_path).unwrap();
    let (control, handle) = serve_control();
    let result = within(
        READY_DEADLINE,
        "serve to refuse a PID lock another daemon holds",
        serve_with_options(config, ServeOptions::default(), control),
    )
    .await;
    assert!(
        matches!(result, Err(ServerError::AlreadyRunning(_))),
        "{result:?}"
    );
    assert!(
        !within(
            READY_DEADLINE,
            "ready to report that serve ended",
            handle.ready()
        )
        .await,
        "ready must report false when serve ends first"
    );
    assert!(!handle.is_ready());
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
    let mut serve = ServeGuard::spawn(config, ServeOptions::default());
    assert!(serve.ready().await);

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

    serve.handle.shutdown();
    let result = serve
        .join(
            Duration::from_secs(20),
            "serve to stop waiting for the connection after the drain bound",
        )
        .await;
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
    let mut serve = ServeGuard::spawn(config, ServeOptions::default());
    assert!(serve.ready().await);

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
    serve.handle.shutdown();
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
    let result = serve
        .join(
            Duration::from_secs(5),
            "shutdown to cut off stalled decoding once CONNECTION_DRAIN elapses",
        )
        .await;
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
    let mut serve = ServeGuard::spawn(config, options);
    assert!(serve.ready().await);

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

    serve.handle.shutdown();
    let result = serve
        .join(SHUTDOWN_DEADLINE, "shutdown to stop serve")
        .await;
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
        let mut serve = ServeGuard::spawn_with(control, handle, config, ServeOptions::default());
        assert!(serve.ready().await);
        let id = serve
            .handle
            .instance_id()
            .expect("a ready daemon has an id");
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

        serve.handle.shutdown();
        let result = serve
            .join(SHUTDOWN_DEADLINE, "shutdown to stop serve")
            .await;
        assert!(result.is_ok(), "{result:?}");
        seen.push(id);
    }
    assert_ne!(seen[0], seen[1], "a new serve call is a new daemon");
}

/// A loopback-TCP daemon config on `home`.
fn tcp_config(home: &Path) -> ServerConfig {
    ServerConfig {
        transport: kindling_server::Transport::Tcp,
        ..config(home)
    }
}

/// Where a TCP daemon on `config` publishes its credentials. `k.port` is a
/// custom rendezvous, so the daemon's `token_path_for` appends `.token` to the
/// full filename (not the legacy `kindling.token`).
fn token_path(config: &ServerConfig) -> PathBuf {
    let mut token_name = config.port_path.file_name().unwrap().to_os_string();
    token_name.push(".token");
    config.port_path.with_file_name(token_name)
}

/// KINTEG-016: the id is never the loopback-TCP bearer secret, which health
/// and 401 responses would otherwise leak to an unauthenticated caller.
#[tokio::test]
async fn the_instance_id_is_not_the_tcp_secret() {
    let home = tempfile::tempdir().unwrap();
    let config = tcp_config(home.path());
    let token_path = token_path(&config);
    let mut serve = ServeGuard::spawn(config, ServeOptions::default());
    assert!(serve.ready().await);
    let id = serve.handle.instance_id().unwrap();
    let credentials = std::fs::read_to_string(token_path).unwrap();
    let secret = credentials.lines().nth(1).unwrap();
    assert!(!secret.is_empty());
    assert_ne!(id, secret);
    assert!(!secret.contains(&id) && !id.contains(secret));

    serve.handle.shutdown();
    let result = serve
        .join(SHUTDOWN_DEADLINE, "shutdown to stop serve")
        .await;
    assert!(result.is_ok(), "{result:?}");
}

/// One HTTP/1 connection to a loopback-TCP daemon over TLS that trusts only
/// the certificate the daemon published in its credential file.
struct TcpClient {
    sender: hyper::client::conn::http1::SendRequest<String>,
}

impl TcpClient {
    async fn connect(port: u16, cert_der: Vec<u8>) -> Self {
        use std::sync::Arc;
        use tokio_rustls::rustls::{self, pki_types::ServerName};

        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der.into()).unwrap();
        // The same provider the daemon and client choose, so the test does not
        // depend on a process-wide default.
        #[allow(deprecated, reason = "classical TLS for the local transport")]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tcp = within(
            READY_DEADLINE,
            "a TCP connection to the daemon",
            tokio::net::TcpStream::connect(("127.0.0.1", port)),
        )
        .await
        .expect("connect to the daemon's loopback port");
        let stream = within(
            READY_DEADLINE,
            "the TLS handshake with the daemon",
            tokio_rustls::TlsConnector::from(Arc::new(tls))
                .connect(ServerName::try_from("localhost").unwrap(), tcp),
        )
        .await
        .expect("TLS handshake with the daemon's published certificate");
        let (sender, conn) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
                .await
                .expect("http1 handshake");
        tokio::spawn(async move {
            let _ = conn.await;
        });
        Self { sender }
    }

    /// Send a bodiless request with an optional bearer token and project.
    async fn send(
        &mut self,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        project: Option<&str>,
    ) -> support::TestResponse {
        use http_body_util::BodyExt;

        let mut builder = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "kindling.local");
        if let Some(token) = bearer {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        if let Some(project) = project {
            builder = builder.header(kindling_server::PROJECT_HEADER, project);
        }
        let request = builder.body(String::new()).unwrap();
        let response = within(
            READY_DEADLINE,
            "the daemon's TCP response",
            self.sender.send_request(request),
        )
        .await
        .expect("send_request");
        let status = response.status();
        let headers = response.headers().clone();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        support::TestResponse {
            status,
            headers,
            body,
        }
    }
}

/// #556 / KINTEG-016: over the real loopback-TCP listener, the public health
/// response and the bearer gate's 401 both carry the ready daemon's instance
/// id, and no response header or body carries the bearer secret.
#[tokio::test]
async fn tcp_health_and_unauthorized_responses_carry_the_instance_id_not_the_secret() {
    let home = tempfile::tempdir().unwrap();
    let config = tcp_config(home.path());
    let token_path = token_path(&config);
    let port_path = config.port_path.clone();
    let mut serve = ServeGuard::spawn(config, ServeOptions::default());
    assert!(serve.ready().await);
    let id = serve
        .handle
        .instance_id()
        .expect("a ready daemon has an id");

    // Both rendezvous files are published before the daemon reports ready.
    let port: u16 = std::fs::read_to_string(&port_path)
        .unwrap()
        .trim()
        .parse()
        .expect("the port file holds a port");
    let credentials = std::fs::read_to_string(&token_path).unwrap();
    let mut lines = credentials.lines();
    assert_eq!(lines.next(), Some("kindling-tls-v1"));
    let secret = lines.next().unwrap().to_string();
    assert!(!secret.is_empty());
    let cert = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(lines.next().unwrap())
            .unwrap()
    };
    // Same length and alphabet as the real secret, but not it.
    let wrong: String = secret
        .bytes()
        .map(|b| if b == b'0' { '1' } else { '0' })
        .collect();
    assert_ne!(wrong, secret);

    let data = "/v1/capsules/open?sessionId=s";
    let cases = [
        ("public health", "/v1/health", None, hyper::StatusCode::OK),
        (
            "health with a wrong token",
            "/v1/health",
            Some(wrong.as_str()),
            hyper::StatusCode::OK,
        ),
        (
            "authorized health",
            "/v1/health",
            Some(secret.as_str()),
            hyper::StatusCode::OK,
        ),
        (
            "data request without a token",
            data,
            None,
            hyper::StatusCode::UNAUTHORIZED,
        ),
        (
            "data request with a wrong token",
            data,
            Some(wrong.as_str()),
            hyper::StatusCode::UNAUTHORIZED,
        ),
    ];

    for (what, path, bearer, expected) in cases {
        // A fresh connection per case, so a 401 that closes its connection
        // cannot fail the next case.
        let mut client = TcpClient::connect(port, cert.clone()).await;
        let project = (path == data).then_some(PROJECT);
        let response = client.send("GET", path, bearer, project).await;
        assert_eq!(response.status, expected, "{what}");
        assert_eq!(
            instance_header(&response),
            Some(id.as_str()),
            "{what}: the response must name the ready daemon"
        );
        for (name, value) in &response.headers {
            let value = String::from_utf8_lossy(value.as_bytes());
            assert!(
                !value.contains(&secret),
                "{what}: header {name} leaks the bearer secret"
            );
        }
        assert!(
            !String::from_utf8_lossy(&response.body).contains(&secret),
            "{what}: the body leaks the bearer secret"
        );
    }

    serve.handle.shutdown();
    let result = serve
        .join(SHUTDOWN_DEADLINE, "shutdown to stop serve")
        .await;
    assert!(result.is_ok(), "{result:?}");
}
