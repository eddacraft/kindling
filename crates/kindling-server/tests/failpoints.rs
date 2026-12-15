//! Failpoint crash suite (KINTEG-015d): a daemon process that dies at a named
//! point in the keyed append, and what a caller sees across the restart.
//!
//! Build with `--features test-failpoints`. The test binary re-executes
//! itself as the daemon: [`child_daemon`] serves when
//! `KINDLING_FAILPOINT_CHILD_HOME` is set and is a no-op otherwise. With
//! `KINDLING_FAILPOINT=<name>` the child ends with
//! [`kindling_service::FAILPOINT_EXIT_CODE`] at that point. The daemon uses
//! its platform transport: a Unix socket, or loopback TCP on Windows.
//!
//! The requests are written here instead of using `kindling-client`: a
//! versioned dev-dependency on the client would form a publish cycle with the
//! client's own dev-dependency on this crate. A request the daemon dies
//! during gets no response, which `kindling-client` reports as
//! `Indeterminate` (its own tests cover that mapping).
//!
//! These tests prove receipt, replay and recovery behaviour across a process
//! crash, not power-loss durability.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use kindling_server::{serve, ServerConfig, PROJECT_HEADER};
use kindling_types::{GenericEventLookup, GenericEventReceipt, GenericEventScope, ScopeIds};
use serde_json::{json, Value};

const PROJECT: &str = "/tmp/kindling-failpoints/project";
const CHILD_HOME: &str = "KINDLING_FAILPOINT_CHILD_HOME";
const APPEND: &str = "/v1/generic-events";
const LOOKUP: &str = "/v1/generic-events/lookup";

fn server_config(home: &Path) -> ServerConfig {
    ServerConfig {
        socket_path: home.join("kindling.sock"),
        kindling_home: home.to_path_buf(),
        pid_path: home.join("kindling.pid"),
        port_path: home.join("kindling.port"),
        idle_timeout: Duration::from_secs(600),
        transport: kindling_server::Transport::default(),
    }
}

/// The daemon child. Not a test of its own: it returns at once unless the
/// parent set [`CHILD_HOME`].
#[test]
fn child_daemon() {
    let Some(home) = std::env::var_os(CHILD_HOME) else {
        return;
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(serve(server_config(Path::new(&home))));
    panic!("the daemon child stopped without a failpoint: {result:?}");
}

struct Daemon {
    child: Child,
}

impl Daemon {
    fn start(home: &Path, failpoint: Option<&str>) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "child_daemon",
                "--exact",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env(CHILD_HOME, home)
            .env_remove("KINDLING_FAILPOINT")
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(name) = failpoint {
            command.env("KINDLING_FAILPOINT", name);
        }
        Self {
            child: command.spawn().unwrap(),
        }
    }

    /// Wait for the child to exit and return its code and stderr.
    fn wait_for_exit(mut self, within: Duration) -> (Option<i32>, String) {
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                let mut stderr = String::new();
                if let Some(mut pipe) = self.child.stderr.take() {
                    let _ = pipe.read_to_string(&mut stderr);
                }
                return (status.code(), stderr);
            }
            assert!(Instant::now() < deadline, "the daemon child did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What one request got back.
#[derive(Debug)]
enum Reply {
    /// A complete response: status and JSON body (`Null` when empty).
    Answered(u16, Value),
    /// The connection could not be made.
    Unreachable,
    /// The request went out and the connection ended before a single response
    /// byte arrived.
    NoResponse,
    /// The connection ended part-way through a response: some bytes arrived,
    /// but not a complete head, or fewer body bytes than its `content-length`.
    /// Holds what arrived, for the failure message.
    Partial(String),
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

/// Connect over the daemon's platform transport. Returns the stream and the
/// bearer token TCP requires.
fn connect(home: &Path) -> Option<(Box<dyn Stream>, Option<String>)> {
    #[cfg(unix)]
    {
        let stream = std::os::unix::net::UnixStream::connect(home.join("kindling.sock")).ok()?;
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        Some((Box::new(stream), None))
    }
    #[cfg(not(unix))]
    {
        let port: u16 = std::fs::read_to_string(home.join("kindling.port"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        use std::sync::Arc;
        use tokio_rustls::rustls::{self, pki_types::ServerName};

        let credentials = std::fs::read_to_string(home.join("kindling.token")).ok()?;
        let mut lines = credentials.lines();
        assert_eq!(lines.next()?, "kindling-tls-v1");
        let token = lines.next()?.to_owned();
        let mut roots = rustls::RootCertStore::empty();
        let cert = STANDARD.decode(lines.next()?).ok()?;
        roots.add(cert.into()).ok()?;
        let config = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = ServerName::try_from("localhost").unwrap();
        let tls = rustls::ClientConnection::new(Arc::new(config), name).ok()?;
        let stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        Some((Box::new(rustls::StreamOwned::new(tls, stream)), Some(token)))
    }
}

fn request(home: &Path, method: &str, path: &str, body: Option<&Value>) -> Reply {
    let Some((mut stream, token)) = connect(home) else {
        return Reply::Unreachable;
    };
    let body = body.map(Value::to_string).unwrap_or_default();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         {PROJECT_HEADER}: {PROJECT}\r\ncontent-type: application/json\r\n\
         content-length: {}\r\n",
        body.len()
    );
    if let Some(token) = token {
        head.push_str(&format!("authorization: Bearer {token}\r\n"));
    }
    head.push_str("\r\n");
    if stream.write_all(head.as_bytes()).is_err()
        || stream.write_all(body.as_bytes()).is_err()
        || stream.flush().is_err()
    {
        return Reply::Unreachable;
    }
    let mut raw = Vec::new();
    // A daemon that dies mid-request may reset the connection; what was read
    // before the error is still in `raw` and is classified below.
    let _ = stream.read_to_end(&mut raw);
    parse_reply(&raw)
}

/// Classify everything read from a connection that has ended. Only zero bytes
/// is [`Reply::NoResponse`]; any incomplete response is [`Reply::Partial`], so
/// a daemon that started a reply before dying is not taken for one that sent
/// nothing.
fn parse_reply(raw: &[u8]) -> Reply {
    if raw.is_empty() {
        return Reply::NoResponse;
    }
    let partial = || Reply::Partial(String::from_utf8_lossy(raw).into_owned());
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return partial();
    };
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("malformed status line: {head}"));
    let body = &raw[split + 4..];
    let content_length = head.lines().skip(1).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim().eq_ignore_ascii_case("content-length").then(|| {
            value
                .trim()
                .parse::<usize>()
                .unwrap_or_else(|_| panic!("malformed content-length: {line}"))
        })
    });
    if content_length.is_some_and(|expected| body.len() < expected) {
        return partial();
    }
    let json = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(body).unwrap_or_else(|err| panic!("non-JSON body ({err}): {body:?}"))
    };
    Reply::Answered(status, json)
}

fn wait_until_serving(home: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !matches!(
        request(home, "GET", "/v1/health", None),
        Reply::Answered(200, _)
    ) {
        assert!(Instant::now() < deadline, "the daemon child never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn envelope() -> Value {
    json!({
        "envelopeVersion": 1,
        "schemaName": "example.audit",
        "schemaVersion": 1,
        "key": "crash-1",
        "scopeIds": {},
        "payload": "eyJrIjoidiJ9"
    })
}

fn lookup(home: &Path) -> Value {
    match request(
        home,
        "POST",
        LOOKUP,
        Some(&json!({ "schemaName": "example.audit", "key": "crash-1" })),
    ) {
        Reply::Answered(200, body) => body,
        other => panic!("lookup failed: {other:?}"),
    }
}

fn row_count(home: &Path) -> i64 {
    let store =
        kindling_store::SqliteKindlingStore::open(&kindling_store::project_db_path(home, PROJECT))
            .unwrap();
    store
        .connection()
        .query_row("SELECT COUNT(*) FROM generic_events", [], |row| row.get(0))
        .unwrap()
}

/// Crash the daemon at `failpoint` during one append. Asserts the request got
/// no response and the child died at that failpoint.
fn append_through_a_crash(home: &Path, failpoint: &str) {
    let daemon = Daemon::start(home, Some(failpoint));
    wait_until_serving(home);

    let seen = request(home, "POST", APPEND, Some(&envelope()));
    assert!(
        matches!(seen, Reply::NoResponse),
        "the daemon must die before it writes a single response byte: {seen:?}"
    );

    let (code, stderr) = daemon.wait_for_exit(Duration::from_secs(10));
    assert_eq!(
        code,
        Some(kindling_service::FAILPOINT_EXIT_CODE),
        "the child must end at the failpoint, not by a panic or an error; stderr: {stderr}"
    );
    assert!(
        stderr.contains(&format!("failpoint {failpoint}")),
        "the child must name the failpoint it died at; stderr: {stderr}"
    );
}

#[test]
fn a_crash_before_the_insert_leaves_nothing_and_the_retry_inserts() {
    let home = tempfile::tempdir().unwrap();
    append_through_a_crash(home.path(), "keyed_before_commit");

    let _daemon = Daemon::start(home.path(), None);
    wait_until_serving(home.path());
    assert_eq!(lookup(home.path()), json!({ "state": "notFound" }));
    match request(home.path(), "POST", APPEND, Some(&envelope())) {
        Reply::Answered(201, receipt) => assert_eq!(receipt["key"], "crash-1"),
        other => panic!("the retry must insert (201): {other:?}"),
    }
    assert_eq!(row_count(home.path()), 1);
}

#[test]
fn a_crash_after_the_commit_keeps_the_row_and_the_retry_replays_it() {
    let home = tempfile::tempdir().unwrap();
    append_through_a_crash(home.path(), "keyed_after_commit");

    let _daemon = Daemon::start(home.path(), None);
    wait_until_serving(home.path());
    let found = lookup(home.path());
    assert_eq!(
        found["state"], "found",
        "the committed row must survive the crash: {found}"
    );
    let replay = match request(home.path(), "POST", APPEND, Some(&envelope())) {
        Reply::Answered(200, replay) => replay,
        other => panic!("the retry must replay (200): {other:?}"),
    };
    assert_same_receipt(&replay, &found);
    assert_eq!(row_count(home.path()), 1);
}

/// The replay must return the receipt the crashed append committed, as the
/// lookup reads it back: every field, nothing missing and nothing extra
/// (CONTEXT.md, Receipt: byte-identical on every replay). Both sides are
/// parsed into the typed contract, so a field missing from one or both fails
/// the parse instead of reading as `Null` on both. The JSON objects are then
/// compared whole, and the replay must re-serialise from the typed receipt
/// unchanged, so a field outside the contract fails even when both sides
/// carry it.
fn assert_same_receipt(replay: &Value, lookup: &Value) {
    let typed_replay: GenericEventReceipt = serde_json::from_value(replay.clone())
        .unwrap_or_else(|err| panic!("the replay is not a full receipt ({err}): {replay}"));
    let (typed_found, payload) = match serde_json::from_value(lookup.clone()) {
        Ok(GenericEventLookup::Found { receipt, payload }) => (receipt, payload),
        Ok(other) => panic!("the lookup must find the committed row: {other:?}"),
        Err(err) => panic!("the lookup is not a full lookup body ({err}): {lookup}"),
    };

    let sent = envelope();
    assert_eq!(typed_found.envelope_version, 1);
    assert_eq!(typed_found.schema_name, sent["schemaName"]);
    assert_eq!(typed_found.schema_version, 1);
    assert_eq!(typed_found.key, sent["key"]);
    assert_eq!(
        typed_found.scope,
        GenericEventScope::from_project_and_scope(
            typed_found.scope.project_id.clone(),
            &ScopeIds::default()
        ),
        "the receipt scope must carry only the daemon-derived project id"
    );
    assert!(!typed_found.scope.project_id.is_empty());
    assert_eq!(
        payload, b"{\"k\":\"v\"}",
        "the committed payload must survive"
    );

    assert_eq!(
        typed_replay, typed_found,
        "the replay must return the committed receipt"
    );
    assert_eq!(
        replay, &lookup["receipt"],
        "the replay receipt must match the lookup receipt field for field"
    );
    assert_eq!(
        &serde_json::to_value(&typed_replay).unwrap(),
        replay,
        "the replay must hold only the receipt's contract fields"
    );
}

/// The reader behind every assertion above: only an empty read is
/// `NoResponse`, so the crash tests cannot pass on a half-written reply.
#[test]
fn the_reader_reports_no_response_only_for_zero_bytes() {
    assert!(matches!(parse_reply(b""), Reply::NoResponse));

    for partial in [
        &b"H"[..],
        b"HTTP/1.1 201 Created",
        b"HTTP/1.1 201 Created\r\ncontent-length: 2\r\n",
        b"HTTP/1.1 201 Created\r\ncontent-length: 7\r\n\r\n",
        b"HTTP/1.1 201 Created\r\nContent-Length: 7\r\n\r\n{\"k\":",
    ] {
        match parse_reply(partial) {
            Reply::Partial(seen) => assert_eq!(seen.as_bytes(), partial),
            other => panic!(
                "{:?} must be Partial, got {other:?}",
                String::from_utf8_lossy(partial)
            ),
        }
    }

    match parse_reply(b"HTTP/1.1 201 Created\r\ncontent-length: 7\r\n\r\n{\"k\":1}") {
        Reply::Answered(201, body) => assert_eq!(body, json!({ "k": 1 })),
        other => panic!("a complete response must be Answered, got {other:?}"),
    }
    match parse_reply(b"HTTP/1.1 204 No Content\r\n\r\n") {
        Reply::Answered(204, Value::Null) => {}
        other => panic!("an empty complete response must be Answered, got {other:?}"),
    }
}
