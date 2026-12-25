//! HTTP/1 transport with auto-spawn.
//!
//! One connection per request (simple and robust; no pooling). Before each
//! request we ensure the daemon is reachable: if the rendezvous (a UDS path on
//! Unix, a published TCP port on Windows/TCP) is missing or a connect is
//! refused, we invoke the spawner ONCE and poll until a connection succeeds or
//! the connect budget elapses. The budget covers the initial connect, spawn,
//! setup-file reads, and retry sleeps. Blocking setup (process spawn and
//! filesystem reads) runs on the blocking pool under the remaining time, so a
//! caller's timer can fire while it is in progress.
//!
//! A caller that abandons a call can leave such a blocking task running.
//! Dropping a Tokio runtime waits for started blocking tasks, so a short-lived
//! caller with a hard wall-clock limit must use `shutdown_background` or
//! `shutdown_timeout` instead of a plain runtime drop.
//!
//! The HTTP/1 exchange itself ([`send_http`]) is transport-agnostic: it wraps
//! any tokio `AsyncRead + AsyncWrite` in [`TokioIo`], so the UDS and TCP paths
//! share it verbatim. The default follows [`crate::ClientConfig::transport`].
//!
//! Once connected, the whole exchange (handshake, request, response body) is
//! bounded by the client's request timeout, so a daemon that accepts the
//! connection and then stalls fails the call instead of hanging it. A call
//! therefore takes at most `connect_timeout + request_timeout`.

use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use http_body_util::BodyExt;
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::Request;
use hyper::StatusCode;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio_rustls::{
    rustls::{self, pki_types::CertificateDer, pki_types::ServerName},
    TlsConnector,
};

use crate::config::{append_spawn_log, Spawner, Transport};
use crate::error::ClientError;
use crate::instance::{DaemonObservation, DaemonTracker};

#[cfg(feature = "local-connector")]
mod local {
    use super::*;
    use std::future::Future;

    pub(crate) trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
    impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}
    type Connection = Pin<Box<dyn Future<Output = io::Result<Box<dyn Stream>>> + Send>>;

    #[derive(Clone)]
    pub(crate) struct LocalConnector(pub(super) Arc<dyn Fn() -> Connection + Send + Sync>);

    impl std::fmt::Debug for LocalConnector {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("LocalConnector")
        }
    }

    impl LocalConnector {
        pub(crate) fn new<F, Fut, S>(connect: F) -> Self
        where
            F: Fn() -> Fut + Send + Sync + 'static,
            Fut: Future<Output = io::Result<S>> + Send + 'static,
            S: Stream + 'static,
        {
            Self(Arc::new(move || {
                let fut = connect();
                Box::pin(async move { Ok(Box::new(fut.await?) as Box<dyn Stream>) })
            }))
        }
    }
}
#[cfg(feature = "local-connector")]
pub(crate) use local::LocalConnector;

/// The most response-body bytes the client buffers for one request (#512).
///
/// The daemon's largest legitimate responses (a 1000-item list page,
/// retrieval with many candidates) are far below this, so the cap only stops a
/// misbehaving peer from growing the client's memory without limit. A body
/// that declares a larger `Content-Length` fails before any of it is read; a
/// chunked or unsized body fails as soon as it streams past the cap.
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

/// A decoded HTTP response: status, raw body bytes, and the daemon instance
/// recorded from its head (KINTEG-016).
pub(crate) struct RawResponse {
    pub status: StatusCode,
    pub body: Bytes,
    pub observation: DaemonObservation,
}

/// One request to send: verb, URI, optional project header, and a
/// pre-serialized JSON body (empty for bodyless requests).
pub(crate) struct OutgoingRequest<'a> {
    pub method: &'a str,
    pub path: &'a str,
    /// `X-Kindling-Project` header value; `None` for `/v1/health`.
    pub project: Option<&'a str>,
    pub body: String,
}

/// Connect to the daemon (spawning + polling per `cfg` if necessary) over the
/// configured transport, then send one request and collect the response within
/// `request_timeout`. The response head is recorded in `tracker`.
pub(crate) async fn request(
    client: &crate::Client,
    request_timeout: Duration,
    req: OutgoingRequest<'_>,
) -> Result<RawResponse, ClientError> {
    request_inner(client, Some(request_timeout), req, None).await
}

/// Outcome of a keyed transport failure. The send boundary is the first byte
/// accepted by the socket, rather than the start of the HTTP exchange.
pub(crate) struct AttemptFailure {
    pub sent: bool,
    pub message: &'static str,
}

#[derive(Default)]
struct AttemptProgress {
    deadline: Option<tokio::time::Instant>,
    sent: AtomicBool,
    status: AtomicU16,
    /// Recorded with `status`, so the status-only fallback carries it.
    observation: Mutex<Option<DaemonObservation>>,
}

impl AttemptProgress {
    fn expired(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
    }
}

/// A keyed attempt's deadline covers connecting, sending and reading. Track
/// progress at the socket so a failed connection and a partial write have
/// different results.
pub(crate) async fn request_attempt(
    client: &crate::Client,
    attempt_timeout: Duration,
    req: OutgoingRequest<'_>,
) -> Result<RawResponse, AttemptFailure> {
    let progress = AttemptProgress {
        deadline: tokio::time::Instant::now().checked_add(attempt_timeout),
        ..Default::default()
    };
    let request = request_inner(client, None, req, Some(&progress));
    let response = match progress.deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, request).await,
        None => Ok(request.await),
    };
    let message = match response {
        Ok(Ok(raw)) => return Ok(raw),
        Ok(Err(_)) if progress.expired() => "attempt timed out",
        Ok(Err(ClientError::Unavailable(_))) => "daemon connection unavailable",
        Ok(Err(ClientError::InvalidRequest(_))) => "HTTP request could not be built",
        Ok(Err(_)) => "HTTP exchange failed",
        Err(_) => "attempt timed out",
    };

    // A recognised terminal status remains decisive when its body is absent
    // or incomplete. In particular, proxies may send a bare 413.
    if let Ok(status) = StatusCode::from_u16(progress.status.load(Ordering::Relaxed)) {
        if status.is_client_error() || status == StatusCode::INSUFFICIENT_STORAGE {
            let observation = progress
                .observation
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .unwrap_or_else(|| client.tracker.current());
            return Ok(RawResponse {
                status,
                body: Bytes::new(),
                observation,
            });
        }
    }
    Err(AttemptFailure {
        sent: progress.sent.load(Ordering::Relaxed),
        message,
    })
}

async fn request_inner(
    client: &crate::Client,
    request_timeout: Option<Duration>,
    req: OutgoingRequest<'_>,
    progress: Option<&AttemptProgress>,
) -> Result<RawResponse, ClientError> {
    // Reject permanently invalid local headers before connect/spawn so a
    // malformed request is never mistaken for an outage (and never spooled).
    validate_outgoing(&req)?;
    let cfg = client.config();
    let tracker = &client.tracker;
    #[cfg(feature = "local-connector")]
    if let Some(connector) = &client.connector {
        let stream = tokio::time::timeout(cfg.connect_timeout, (connector.0)())
            .await
            .map_err(|_| ClientError::Unavailable("local connection timed out".into()))?
            .map_err(|_| ClientError::Unavailable("local connection refused".into()))?;
        return send_http(stream, req, None, tracker, request_timeout, progress).await;
    }
    let setup_deadline = Instant::now() + cfg.connect_timeout;
    match cfg.transport {
        #[cfg(unix)]
        Transport::Uds => {
            let stream = ensure_connected(
                &cfg.socket_path,
                &cfg.spawn,
                cfg.connect_timeout,
                setup_deadline,
                cfg.poll_interval,
                cfg.effective_spawn_log_path().as_deref(),
            )
            .await?;
            // UDS authenticates by filesystem permissions; no bearer token.
            send_http(stream, req, None, tracker, request_timeout, progress).await
        }
        Transport::Tcp => {
            let stream = ensure_connected_tcp(
                &cfg.port_path,
                &cfg.spawn,
                cfg.connect_timeout,
                setup_deadline,
                cfg.poll_interval,
                cfg.effective_spawn_log_path().as_deref(),
            )
            .await?;
            let (token, connector) =
                read_tcp_credentials(&token_path_for(&cfg.port_path), setup_deadline).await?;
            // Authentication is on the same TLS connection that carries the
            // HTTP request. A stale or wrong listener receives no HTTP bytes.
            let stream = within_budget(
                setup_deadline,
                connector.connect(
                    ServerName::try_from("localhost").expect("valid name"),
                    stream,
                ),
            )
            .await
            .map_err(|_| ClientError::Unavailable("TCP daemon TLS handshake timed out".into()))?
            .map_err(|err| ClientError::Unavailable(format!("verifying TCP daemon: {err}")))?;
            send_http(
                stream,
                req,
                Some(&token),
                tracker,
                request_timeout,
                progress,
            )
            .await
        }
    }
}

/// Token-file path for a given port-file rendezvous.
///
/// The conventional default `kindling.port` keeps its stable legacy token
/// filename (`kindling.token`). Any other rendezvous appends `.token` to the full
/// filename: distinct custom files (`tenant-a.port`, `tenant-a.rendezvous`)
/// can never share a credential, and a file already named `*.token` cannot map
/// onto itself. Mirrors the daemon's `token_path_for` so both agree without a
/// shared config field.
fn token_path_for(port_path: &std::path::Path) -> std::path::PathBuf {
    if port_path.file_name().and_then(|n| n.to_str()) == Some("kindling.port") {
        return port_path.with_file_name("kindling.token");
    }
    let mut name = port_path.file_name().unwrap_or_default().to_os_string();
    name.push(".token");
    port_path.with_file_name(name)
}

/// Wire header carrying hex-encoded UTF-8 project-root bytes when raw HTTP/1.1
/// header framing would strip whitespace or reject control/non-ASCII bytes.
const PROJECT_HEX_HEADER: &str = "x-kindling-project-hex";

/// Fail loud on request fields that can never represent a valid project path.
///
/// Empty strings and NUL bytes cannot name a directory on any supported
/// platform; every other UTF-8 project root is sent either verbatim in
/// `X-Kindling-Project` (when HTTP/1.1 framing is lossless) or hex-encoded in
/// `X-Kindling-Project-Hex`.
fn validate_outgoing(req: &OutgoingRequest<'_>) -> Result<(), ClientError> {
    match req.project.and_then(invalid_project) {
        Some(message) => Err(ClientError::InvalidRequest(message)),
        None => Ok(()),
    }
}

/// Why `project` can never be sent as a project header, or `None` when it can.
/// Keyed operations check this before their first attempt, so the rejection
/// keeps its meaning instead of becoming a transport failure.
pub(crate) fn invalid_project(project: &str) -> Option<String> {
    (project.is_empty() || project.contains('\0'))
        .then(|| format!("invalid {} header value", crate::PROJECT_HEADER))
}

/// True when `project` survives HTTP/1.1 header framing byte for byte:
/// non-empty visible ASCII (`0x20..=0x7E`) without leading or trailing spaces.
fn is_lossless_header_value(project: &str) -> bool {
    let bytes = project.as_bytes();
    !bytes.is_empty()
        && bytes.first() != Some(&b' ')
        && bytes.last() != Some(&b' ')
        && bytes.iter().all(|b| (0x20..=0x7E).contains(b))
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Send one HTTP/1 request over an established byte stream and collect the
/// response, failing with [`ClientError::Http`] if the exchange does not finish
/// within `request_timeout`. Transport-agnostic: works over any
/// `AsyncRead + AsyncWrite`.
///
/// The timeout maps to `Http`, not `Unavailable`: the daemon was reached and the
/// request may already have been sent (and even committed), so this is a
/// mid-exchange transport failure. Both variants are connectivity failures for
/// the spool.
async fn send_http<S>(
    stream: S,
    req: OutgoingRequest<'_>,
    auth_token: Option<&str>,
    tracker: &DaemonTracker,
    request_timeout: Option<Duration>,
    progress: Option<&AttemptProgress>,
) -> Result<RawResponse, ClientError>
where
    S: AsyncRead + AsyncWrite + Send + Unpin,
{
    let (method, path) = (req.method, req.path);
    let exchange = exchange(
        stream,
        req,
        auth_token,
        tracker,
        progress,
        MAX_RESPONSE_BYTES,
    );
    match request_timeout {
        Some(timeout) => tokio::time::timeout(timeout, exchange)
            .await
            .unwrap_or_else(|_| {
                Err(ClientError::Http(format!(
                    "{method} {path} timed out after {timeout:?} waiting for the daemon"
                )))
            }),
        None => exchange.await,
    }
}

/// The HTTP/1 exchange behind [`send_http`], unbounded in time. The response
/// body is bounded by `max_body_bytes` ([`MAX_RESPONSE_BYTES`] outside tests).
async fn exchange<S>(
    stream: S,
    req: OutgoingRequest<'_>,
    auth_token: Option<&str>,
    tracker: &DaemonTracker,
    progress: Option<&AttemptProgress>,
    max_body_bytes: usize,
) -> Result<RawResponse, ClientError>
where
    S: AsyncRead + AsyncWrite + Send + Unpin,
{
    let io = TokioIo::new(TrackedIo { stream, progress });
    let OutgoingRequest {
        method,
        path,
        project,
        body,
    } = req;

    let (mut sender, conn) = http1::handshake::<_, String>(io)
        .await
        .map_err(|e| ClientError::Http(format!("handshake failed: {e}")))?;

    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "kindling.local")
        .header("content-type", "application/json");
    if let Some(p) = project {
        if is_lossless_header_value(p) {
            builder = builder.header(crate::PROJECT_HEADER, p);
        } else {
            builder = builder.header(PROJECT_HEX_HEADER, hex_encode(p.as_bytes()));
        }
    }
    // Only verified TCP connections carry a bearer, which also authorizes the
    // local metadata in the health response.
    if let Some(token) = auth_token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let req = builder
        .body(body)
        .map_err(|e| ClientError::InvalidRequest(format!("building request: {e}")))?;

    let response = async move {
        let resp = sender
            .send_request(req)
            .await
            .map_err(|e| ClientError::Http(format!("send_request: {e}")))?;
        let status = resp.status();
        // Record the instance when the head arrives, so a body that never
        // completes still counts as an answer from that daemon.
        let observation = tracker.record(resp.headers());
        if let Some(progress) = progress {
            *progress
                .observation
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(observation.clone());
            progress.status.store(status.as_u16(), Ordering::Relaxed);
        }
        let body = collect_body(resp.into_body(), max_body_bytes).await?;
        Ok(RawResponse {
            status,
            body,
            observation,
        })
    };
    tokio::pin!(response);
    // Drive both futures in this task. Cancellation then drops the connection
    // before a keyed attempt reads its progress. The connection may finish
    // while the response body still has buffered bytes.
    tokio::select! {
        biased;
        result = &mut response => result,
        _ = conn => response.await,
    }
}

/// Collect a response body of at most `limit` bytes. A declared
/// `Content-Length` over the limit fails before any body byte is read; a
/// chunked or unsized body fails once it streams past the limit, so at most
/// `limit` bytes are ever buffered. Both report [`ClientError::Http`], which
/// the spool treats as a connectivity failure.
async fn collect_body(body: hyper::body::Incoming, limit: usize) -> Result<Bytes, ClientError> {
    use hyper::body::Body as _;

    let too_large = || ClientError::Http(format!("response body exceeds the {limit}-byte limit"));
    if body.size_hint().lower() > limit as u64 {
        return Err(too_large());
    }
    match http_body_util::Limited::new(body, limit).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(e) if e.is::<http_body_util::LengthLimitError>() => Err(too_large()),
        Err(e) => Err(ClientError::Http(format!("reading body: {e}"))),
    }
}

struct TrackedIo<'a, S> {
    stream: S,
    progress: Option<&'a AttemptProgress>,
}

impl<S> TrackedIo<'_, S> {
    fn check_deadline(&self) -> io::Result<()> {
        if self.progress.is_some_and(AttemptProgress::expired) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    }

    fn track(&self, result: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        if matches!(result, Poll::Ready(Ok(count)) if count > 0) {
            if let Some(progress) = self.progress {
                progress.sent.store(true, Ordering::Relaxed);
            }
        }
        result
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for TrackedIo<'_, S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for TrackedIo<'_, S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        // A setup completion and the timer can be ready on the same poll.
        // A timed-out attempt must not write any more request bytes.
        self.check_deadline()?;
        let result = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.track(result)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.check_deadline()?;
        let result = Pin::new(&mut self.stream).poll_write_vectored(cx, bufs);
        self.track(result)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// Ensure the daemon is reachable over UDS, auto-spawning once if needed.
///
/// 1. Try to connect, bounded by `connect_timeout`. On success, return the
///    stream.
/// 2. If the socket is missing OR the connect is refused/not-found, invoke the
///    spawner ONCE (still inside the same budget), then poll-connect every
///    `poll_interval` until success or the remaining budget elapses. Each
///    connect and sleep is capped by the time left.
/// 3. If still failing, return [`ClientError::Unavailable`].
#[cfg(unix)]
async fn ensure_connected(
    socket_path: &Path,
    spawner: &Spawner,
    connect_timeout: Duration,
    deadline: Instant,
    poll_interval: Duration,
    spawn_log_path: Option<&Path>,
) -> Result<UnixStream, ClientError> {
    let timeout_target = format!("daemon socket {}", socket_path.display());

    // Fast path: daemon already up.
    match within_budget(deadline, UnixStream::connect(socket_path)).await {
        Ok(Ok(stream)) => return Ok(stream),
        Ok(Err(e)) if is_absent(&e) => { /* fall through to spawn + poll */ }
        Ok(Err(e)) => {
            return Err(ClientError::Unavailable(format!(
                "connecting to {}: {e}",
                socket_path.display()
            )));
        }
        Err(BudgetExhausted) => {
            return timeout_unavailable(
                &timeout_target,
                connect_timeout,
                "connect timed out",
                spawn_log_path,
            );
        }
    }

    // Spawn exactly once, then poll within the remaining budget.
    if let Err(e) = spawn_daemon(spawner, deadline).await {
        let msg = format!("failed to spawn kindling daemon: {e}");
        log_spawn_failure(spawn_log_path, &msg, deadline).await;
        return Err(ClientError::Unavailable(msg));
    }

    if remaining_budget(deadline).is_none() {
        return timeout_unavailable(
            &timeout_target,
            connect_timeout,
            "spawn exhausted the connect budget",
            spawn_log_path,
        );
    }

    let mut last_err = String::from("not yet reachable");
    loop {
        match within_budget(deadline, UnixStream::connect(socket_path)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) if is_absent(&e) => last_err = e.to_string(),
            Ok(Err(e)) => {
                let msg = format!("connecting to {} after spawn: {e}", socket_path.display());
                log_spawn_failure(spawn_log_path, &msg, deadline).await;
                return Err(ClientError::Unavailable(msg));
            }
            Err(BudgetExhausted) => {
                return timeout_unavailable(
                    &timeout_target,
                    connect_timeout,
                    &last_err,
                    spawn_log_path,
                );
            }
        }
        if let Err(BudgetExhausted) = sleep_poll_interval(deadline, poll_interval).await {
            return timeout_unavailable(
                &timeout_target,
                connect_timeout,
                &last_err,
                spawn_log_path,
            );
        }
    }
}

/// Ensure the daemon is reachable over loopback TCP, auto-spawning once if
/// needed. This is the Windows default transport, and is exercised on Linux.
///
/// Unlike UDS, TCP has no filesystem rendezvous: the daemon binds an ephemeral
/// port and publishes it to `port_path`. So discovery is two-step — read the
/// port file, then connect to `127.0.0.1:<port>`.
///
/// 1. Read the port file and try to connect, bounded by `connect_timeout`. On
///    success, return the stream.
/// 2. If the port file is missing/unparseable OR the connect is refused, invoke
///    the spawner ONCE (still inside the same budget), then poll (re-reading
///    the port file each iteration, as the daemon writes it only after binding)
///    until success or the remaining budget elapses. Each connect and sleep is
///    capped by the time left.
/// 3. If still failing, return [`ClientError::Unavailable`].
async fn ensure_connected_tcp(
    port_path: &Path,
    spawner: &Spawner,
    connect_timeout: Duration,
    deadline: Instant,
    poll_interval: Duration,
    spawn_log_path: Option<&Path>,
) -> Result<TcpStream, ClientError> {
    let timeout_target = format!("daemon TCP port (via {})", port_path.display());

    // Fast path: port file present and daemon already up.
    if let Some(port) = read_port(port_path, deadline).await {
        match within_budget(deadline, TcpStream::connect(("127.0.0.1", port))).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) if is_absent(&e) => { /* stale port file; spawn + poll */ }
            Ok(Err(e)) => {
                return Err(ClientError::Unavailable(format!(
                    "connecting to 127.0.0.1:{port}: {e}"
                )));
            }
            Err(BudgetExhausted) => {
                return timeout_unavailable(
                    &timeout_target,
                    connect_timeout,
                    "connect timed out",
                    spawn_log_path,
                );
            }
        }
    }

    // Spawn exactly once, then poll within the remaining budget.
    if let Err(e) = spawn_daemon(spawner, deadline).await {
        let msg = format!("failed to spawn kindling daemon: {e}");
        log_spawn_failure(spawn_log_path, &msg, deadline).await;
        return Err(ClientError::Unavailable(msg));
    }

    if remaining_budget(deadline).is_none() {
        return timeout_unavailable(
            &timeout_target,
            connect_timeout,
            "spawn exhausted the connect budget",
            spawn_log_path,
        );
    }

    let mut last_err = format!("port file {} not yet present", port_path.display());
    loop {
        match read_port(port_path, deadline).await {
            Some(port) => {
                match within_budget(deadline, TcpStream::connect(("127.0.0.1", port))).await {
                    Ok(Ok(stream)) => return Ok(stream),
                    Ok(Err(e)) if is_absent(&e) => {
                        last_err = format!("connecting to 127.0.0.1:{port}: {e}");
                    }
                    Ok(Err(e)) => {
                        let msg = format!("connecting to 127.0.0.1:{port} after spawn: {e}");
                        log_spawn_failure(spawn_log_path, &msg, deadline).await;
                        return Err(ClientError::Unavailable(msg));
                    }
                    Err(BudgetExhausted) => {
                        return timeout_unavailable(
                            &timeout_target,
                            connect_timeout,
                            &last_err,
                            spawn_log_path,
                        );
                    }
                }
            }
            None => {
                last_err = format!("port file {} not yet present", port_path.display());
            }
        }
        if let Err(BudgetExhausted) = sleep_poll_interval(deadline, poll_interval).await {
            return timeout_unavailable(
                &timeout_target,
                connect_timeout,
                &last_err,
                spawn_log_path,
            );
        }
    }
}

/// Run setup that can block in a process call or filesystem on the blocking
/// pool. Dropping the wait cancels queued work when possible. A running call
/// may finish on its worker, but the worker does not own the request or socket.
async fn run_blocking_setup<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    struct AbortQueuedSetup<T>(tokio::task::JoinHandle<T>);

    impl<T> Drop for AbortQueuedSetup<T> {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    let mut task = AbortQueuedSetup(tokio::task::spawn_blocking(work));
    (&mut task.0).await.map_err(io::Error::other)?
}

/// Run one blocking setup step within the request's setup deadline.
async fn bounded_setup<T: Send + 'static>(
    deadline: Instant,
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    match within_budget(deadline, run_blocking_setup(work)).await {
        Ok(result) => result,
        Err(BudgetExhausted) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "daemon setup exceeded the connect budget",
        )),
    }
}

async fn spawn_daemon(spawner: &Spawner, deadline: Instant) -> io::Result<()> {
    let spawner = spawner.clone();
    bounded_setup(deadline, move || spawner.spawn()).await
}

async fn read_setup_file(path: &Path, deadline: Instant) -> io::Result<String> {
    let path = path.to_owned();
    bounded_setup(deadline, move || std::fs::read_to_string(path)).await
}

/// Load the bearer and the daemon's public certificate from one snapshot.
async fn read_tcp_credentials(
    path: &Path,
    deadline: Instant,
) -> Result<(String, TlsConnector), ClientError> {
    let contents = read_setup_file(path, deadline).await.map_err(|err| {
        ClientError::Unavailable(format!(
            "reading TCP daemon credentials {}: {err}",
            path.display()
        ))
    })?;
    configured_tcp_credentials(&contents).ok_or_else(|| {
        ClientError::Unavailable(format!(
            "invalid TLS credentials at {}; restart the kindling daemon",
            path.display()
        ))
    })
}

fn configured_tcp_credentials(contents: &str) -> Option<(String, TlsConnector)> {
    let mut lines = contents.lines();
    if lines.next()? != "kindling-tls-v1" {
        return None;
    }
    let token = lines.next()?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let der = STANDARD.decode(lines.next()?).ok()?;
    if lines.next().is_some() {
        return None;
    }
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(der)).ok()?;
    let config = rustls::ClientConfig::builder_with_provider(tls_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Some((token.to_string(), TlsConnector::from(Arc::new(config))))
}

/// The loopback transport's TLS provider, chosen here so an embedding process
/// cannot change it: aws-lc-rs, offering hybrid post-quantum key exchange
/// first. The classical groups stay as fallbacks so a 0.5.0 daemon, which
/// used the classical-only `ring` provider, still accepts the connection.
/// kindling-server's `tcp.rs` builds the same provider; keep the two in step.
fn tls_provider() -> Arc<rustls::crypto::CryptoProvider> {
    use rustls::crypto::aws_lc_rs::{self, kx_group};
    Arc::new(rustls::crypto::CryptoProvider {
        kx_groups: vec![
            kx_group::X25519MLKEM768,
            kx_group::X25519,
            kx_group::SECP256R1,
        ],
        ..aws_lc_rs::default_provider()
    })
}

/// Best-effort spawn diagnostics detached from the call. Short-lived callers
/// that need the line before exit must not tear down their runtime with a
/// plain drop, which waits for started blocking tasks.
fn log_spawn_failure_detached(path: &Path, detail: &str) {
    let path = path.to_owned();
    let detail = detail.to_owned();
    drop(tokio::task::spawn_blocking(move || {
        append_spawn_log(&path, &detail);
    }));
}

/// Best-effort spawn diagnostics, bounded by the same setup deadline. A fast
/// write completes before the call returns; a slow one is abandoned at the
/// deadline. Once the deadline has passed, still make one detached attempt.
async fn log_spawn_failure(path: Option<&Path>, detail: &str, deadline: Instant) {
    let Some(path) = path else {
        return;
    };
    if remaining_budget(deadline).is_none() {
        log_spawn_failure_detached(path, detail);
        return;
    }
    let path = path.to_owned();
    let detail = detail.to_owned();
    let _ = bounded_setup(deadline, move || {
        append_spawn_log(&path, &detail);
        Ok(())
    })
    .await;
}

fn timeout_unavailable<T>(
    what: &str,
    connect_timeout: Duration,
    last_err: &str,
    spawn_log_path: Option<&Path>,
) -> Result<T, ClientError> {
    let msg = format!("{what} did not become reachable within {connect_timeout:?} ({last_err})");
    if let Some(path) = spawn_log_path {
        log_spawn_failure_detached(path, &msg);
    }
    Err(ClientError::Unavailable(msg))
}

/// Marker returned when the connect budget has no time left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BudgetExhausted;

fn remaining_budget(deadline: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        None
    } else {
        Some(remaining)
    }
}

/// Run `fut`, aborting it once `deadline` is reached.
async fn within_budget<T>(
    deadline: Instant,
    fut: impl Future<Output = T>,
) -> Result<T, BudgetExhausted> {
    let Some(remaining) = remaining_budget(deadline) else {
        return Err(BudgetExhausted);
    };
    tokio::time::timeout(remaining, fut)
        .await
        .map_err(|_| BudgetExhausted)
}

/// Sleep `poll_interval`, or whatever is left in the budget, whichever is shorter.
async fn sleep_poll_interval(
    deadline: Instant,
    poll_interval: Duration,
) -> Result<(), BudgetExhausted> {
    let Some(remaining) = remaining_budget(deadline) else {
        return Err(BudgetExhausted);
    };
    tokio::time::sleep(remaining.min(poll_interval)).await;
    Ok(())
}

/// Read and parse the daemon's published TCP port. Returns `None` when the file
/// is missing, empty, or does not contain a valid `u16` (treated identically to
/// "daemon not listening yet").
async fn read_port(port_path: &Path, deadline: Instant) -> Option<u16> {
    read_setup_file(port_path, deadline)
        .await
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Whether a connect error means "daemon not (yet) listening": a missing socket
/// file or a refused connection.
fn is_absent(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

#[cfg(test)]
mod tls_tests {
    use super::*;
    use rustls::crypto::{aws_lc_rs, SupportedKxGroup};
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use rustls::{NamedGroup, ProtocolVersion};
    use tokio_rustls::TlsAcceptor;

    /// A daemon-side acceptor that offers `kx_groups`, and the credentials
    /// file it would publish.
    fn daemon(kx_groups: &[&'static dyn SupportedKxGroup]) -> (TlsAcceptor, String) {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let key = PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into();
        let provider = rustls::crypto::CryptoProvider {
            kx_groups: kx_groups.to_vec(),
            ..aws_lc_rs::default_provider()
        };
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], key)
            .unwrap();
        let credentials = format!(
            "kindling-tls-v1\n{}\n{}\n",
            "a".repeat(64),
            STANDARD.encode(cert.der())
        );
        (TlsAcceptor::from(Arc::new(config)), credentials)
    }

    async fn negotiated(
        kx_groups: &[&'static dyn SupportedKxGroup],
    ) -> (NamedGroup, ProtocolVersion) {
        let (acceptor, credentials) = daemon(kx_groups);
        let (_, connector) = configured_tcp_credentials(&credentials).expect("valid credentials");
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let peer = ServerName::try_from("localhost").unwrap();
        let (client, server) = tokio::join!(
            connector.connect(peer, client_io),
            acceptor.accept(server_io)
        );
        server.expect("server handshake");
        let client = client.expect("client handshake");
        let session = client.get_ref().1;
        (
            session.negotiated_key_exchange_group().unwrap().name(),
            session.protocol_version().unwrap(),
        )
    }

    #[tokio::test]
    async fn current_daemons_negotiate_hybrid_post_quantum_key_exchange() {
        assert_eq!(
            negotiated(aws_lc_rs::DEFAULT_KX_GROUPS).await,
            (NamedGroup::X25519MLKEM768, ProtocolVersion::TLSv1_3)
        );
    }

    #[tokio::test]
    async fn classical_only_daemons_still_accept_the_connection() {
        // The groups a 0.5.0 daemon offered from the `ring` provider.
        use aws_lc_rs::kx_group::{SECP256R1, SECP384R1, X25519};
        assert_eq!(
            negotiated(&[X25519, SECP256R1, SECP384R1]).await,
            (NamedGroup::X25519, ProtocolVersion::TLSv1_3)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_path_tracks_the_port_rendezvous() {
        // The conventional default keeps its legacy token filename.
        assert_eq!(
            token_path_for(Path::new("/home/u/.kindling/kindling.port")),
            Path::new("/home/u/.kindling/kindling.token")
        );
        // Custom rendezvous append `.token`, so distinct files never collide.
        assert_eq!(
            token_path_for(Path::new("/run/kindling/tenant-a.port")),
            Path::new("/run/kindling/tenant-a.port.token")
        );
        assert_eq!(
            token_path_for(Path::new("/run/kindling/tenant-a.rendezvous")),
            Path::new("/run/kindling/tenant-a.rendezvous.token")
        );
        assert_ne!(
            token_path_for(Path::new("/run/kindling/tenant-a.port")),
            token_path_for(Path::new("/run/kindling/tenant-a.rendezvous"))
        );
        assert_ne!(
            token_path_for(Path::new("/run/kindling/tenant-a.port")),
            token_path_for(Path::new("/run/kindling/tenant-b.port"))
        );
    }

    #[test]
    fn token_path_never_maps_a_token_rendezvous_onto_itself() {
        let path = Path::new("/run/kindling/tenant-a.token");
        assert_ne!(token_path_for(path), path);
        assert_eq!(
            token_path_for(path),
            Path::new("/run/kindling/tenant-a.token.token")
        );
    }

    #[tokio::test]
    async fn expired_credential_read_is_unavailable() {
        let path = Path::new("/definitely/not/read/kindling.token");
        let deadline = Instant::now() - Duration::from_secs(1);
        let err = read_tcp_credentials(path, deadline)
            .await
            .err()
            .expect("no credentials");
        assert!(matches!(err, ClientError::Unavailable(_)));
    }

    #[tokio::test]
    async fn missing_and_legacy_tcp_credentials_are_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kindling.token");
        let deadline = Instant::now() + Duration::from_secs(1);
        assert!(matches!(
            read_tcp_credentials(&path, deadline).await,
            Err(ClientError::Unavailable(_))
        ));
        std::fs::write(&path, "a".repeat(64)).unwrap();
        assert!(matches!(
            read_tcp_credentials(&path, deadline).await,
            Err(ClientError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn send_boundary_counts_partial_vectored_write_but_not_failed_or_empty_writes() {
        use tokio::io::AsyncWriteExt;

        let before = AttemptProgress::default();
        let (stream, peer) = tokio::io::duplex(1);
        let mut tracked = TrackedIo {
            stream,
            progress: Some(&before),
        };
        assert_eq!(tracked.write(b"").await.unwrap(), 0);
        drop(peer);
        assert!(tracked.write(b"request").await.is_err());
        assert!(!before.sent.load(Ordering::Relaxed));

        let after = AttemptProgress::default();
        let (stream, peer) = tokio::io::duplex(1);
        let mut tracked = TrackedIo {
            stream,
            progress: Some(&after),
        };
        let bufs = [
            io::IoSlice::new(b"POST "),
            io::IoSlice::new(b"/v1/generic-events"),
        ];
        assert_eq!(tracked.write_vectored(&bufs).await.unwrap(), 1);
        drop(peer);
        assert!(tracked.write(b"remainder").await.is_err());
        assert!(after.sent.load(Ordering::Relaxed));
    }

    #[test]
    fn remaining_budget_is_none_once_deadline_passes() {
        let deadline = Instant::now() + Duration::from_millis(1);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(remaining_budget(deadline), None);
    }

    #[tokio::test]
    async fn slow_attempt_is_capped_by_remaining_budget() {
        let deadline = Instant::now() + Duration::from_millis(40);
        let start = Instant::now();
        let result = within_budget(deadline, tokio::time::sleep(Duration::from_secs(5))).await;
        let elapsed = start.elapsed();
        assert_eq!(result, Err(BudgetExhausted));
        assert!(
            elapsed < Duration::from_millis(250),
            "slow attempt overran the budget: {elapsed:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(20),
            "slow attempt returned too quickly: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn poll_sleep_does_not_exceed_remaining_budget() {
        let deadline = Instant::now() + Duration::from_millis(30);
        let start = Instant::now();
        sleep_poll_interval(deadline, Duration::from_secs(2))
            .await
            .expect("sleep within remaining budget");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(250),
            "poll sleep used the full interval past the deadline: {elapsed:?}"
        );
        assert_eq!(remaining_budget(deadline), None);
    }

    /// Small cap so the over-cap paths run without allocating 64 MiB.
    const TEST_CAP: usize = 64;
    /// A regression that waits for the rest of an oversized body hangs; fail
    /// it here instead.
    const CAP_GUARD: Duration = Duration::from_secs(5);

    /// What a test peer sends after reading the request head.
    #[derive(Clone, Copy)]
    enum Reply {
        /// A complete response with a `Content-Length` body of this many bytes.
        Sized(usize),
        /// A head declaring this `Content-Length`, then no body at all: only a
        /// client that refuses up front can finish.
        DeclaredOnly(usize),
        /// A chunked body of 16-byte chunks that never ends: only a client that
        /// enforces the cap while streaming can finish.
        EndlessChunks,
    }

    /// Serve one HTTP/1 exchange on `stream`, then hold it until the client
    /// drops it.
    async fn serve_reply<S>(mut stream: S, reply: Reply)
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => request.extend_from_slice(&buf[..n]),
            }
        }
        let head = |len: &str| {
            format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n{len}\r\n\r\n")
        };
        match reply {
            Reply::Sized(n) => {
                let mut out = head(&format!("content-length: {n}")).into_bytes();
                out.extend(std::iter::repeat_n(b'x', n));
                let _ = stream.write_all(&out).await;
            }
            Reply::DeclaredOnly(n) => {
                let _ = stream
                    .write_all(head(&format!("content-length: {n}")).as_bytes())
                    .await;
            }
            Reply::EndlessChunks => {
                if stream
                    .write_all(head("transfer-encoding: chunked").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
                let chunk = format!("10\r\n{}\r\n", "y".repeat(16));
                while stream.write_all(chunk.as_bytes()).await.is_ok() {
                    tokio::task::yield_now().await;
                }
                return;
            }
        }
        // Hold the connection open until the client drops it.
        while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
    }

    fn health_request() -> OutgoingRequest<'static> {
        OutgoingRequest {
            method: "GET",
            path: "/v1/health",
            project: None,
            body: String::new(),
        }
    }

    async fn exchange_capped<S>(stream: S) -> Result<RawResponse, ClientError>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin,
    {
        let tracker = DaemonTracker::default();
        tokio::time::timeout(
            CAP_GUARD,
            exchange(stream, health_request(), None, &tracker, None, TEST_CAP),
        )
        .await
        .expect("exchange hung past the guard: the body cap was not enforced")
    }

    #[cfg(unix)]
    async fn exchange_over_uds(reply: Reply) -> Result<RawResponse, ClientError> {
        let (client, server) = tokio::net::UnixStream::pair().unwrap();
        tokio::spawn(serve_reply(server, reply));
        exchange_capped(client).await
    }

    async fn exchange_over_tcp(reply: Reply) -> Result<RawResponse, ClientError> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (server, _) = listener.accept().await.unwrap();
            serve_reply(server, reply).await;
        });
        exchange_capped(TcpStream::connect(addr).await.unwrap()).await
    }

    fn assert_over_cap(result: Result<RawResponse, ClientError>) {
        match result {
            Err(ClientError::Http(msg)) => assert_eq!(
                msg,
                format!("response body exceeds the {TEST_CAP}-byte limit")
            ),
            Err(other) => panic!("expected ClientError::Http naming the cap, got {other:?}"),
            Ok(resp) => panic!("over-cap body was accepted: {} bytes", resp.body.len()),
        }
    }

    fn assert_body_len(result: Result<RawResponse, ClientError>, len: usize) {
        let resp = result.expect("body within the cap");
        assert_eq!(resp.status, StatusCode::OK);
        assert_eq!(resp.body.len(), len);
    }

    #[test]
    fn response_cap_is_sixty_four_mebibytes() {
        assert_eq!(MAX_RESPONSE_BYTES, 64 * 1024 * 1024);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uds_body_at_the_cap_is_collected() {
        assert_body_len(exchange_over_uds(Reply::Sized(TEST_CAP)).await, TEST_CAP);
        assert_body_len(exchange_over_uds(Reply::Sized(0)).await, 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uds_declared_length_over_the_cap_fails_before_reading() {
        assert_over_cap(exchange_over_uds(Reply::DeclaredOnly(TEST_CAP + 1)).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uds_streamed_body_over_the_cap_fails_while_streaming() {
        assert_over_cap(exchange_over_uds(Reply::EndlessChunks).await);
    }

    #[tokio::test]
    async fn tcp_body_at_the_cap_is_collected() {
        assert_body_len(exchange_over_tcp(Reply::Sized(TEST_CAP)).await, TEST_CAP);
    }

    #[tokio::test]
    async fn tcp_declared_length_over_the_cap_fails_before_reading() {
        assert_over_cap(exchange_over_tcp(Reply::DeclaredOnly(TEST_CAP + 1)).await);
    }

    #[tokio::test]
    async fn tcp_streamed_body_over_the_cap_fails_while_streaming() {
        assert_over_cap(exchange_over_tcp(Reply::EndlessChunks).await);
    }

    #[tokio::test]
    async fn exhausted_budget_skips_poll_sleep() {
        let deadline = Instant::now();
        let start = Instant::now();
        let result = sleep_poll_interval(deadline, Duration::from_secs(2)).await;
        assert_eq!(result, Err(BudgetExhausted));
        assert!(start.elapsed() < Duration::from_millis(50));
    }
}
