//! kindling daemon — HTTP API over a Unix domain socket.
//!
//! A long-running per-user process that serves the kindling v1 HTTP API,
//! wrapping the in-process [`kindling_service::KindlingService`]. This is the
//! `kindling serve` backend; the CLI wiring lives in a later task (PORT-013).
//! This crate exposes a library surface so it can be both unit/integration
//! tested and driven by the future CLI.
//!
//! # v1 HTTP API
//!
//! ```text
//! GET    /v1/health                  → 200 { version, schemaVersion, supportedKinds, storagePath, kindRegistry, projects: [...] }
//! POST   /v1/capsules                → 201 Capsule
//! GET    /v1/capsules/open?sessionId → 200 Capsule | null
//! PATCH  /v1/capsules/:id/close      → 200 Capsule
//! POST   /v1/observations            → 201 Observation
//! POST   /v1/observations/list       → 200 ListObservationsResult (paginated)
//! POST   /v1/observations/:id/forget  → 204 (redact an observation)
//! POST   /v1/retrieve                → 200 RetrieveResult
//! POST   /v1/pins                    → 201 Pin
//! DELETE /v1/pins/:id                → 204
//! POST   /v1/context/session-start   → 200 { additionalContext: string | null }
//! POST   /v1/context/pre-compact     → 200 { additionalContext: string | null }
//! ```
//!
//! Request bodies are camelCase JSON; response bodies serialize the domain
//! types (already camelCase). See [`dto`] for the request shapes. The
//! `/v1/context/*` endpoints assemble AND format the injected-context markdown
//! server-side (the byte-for-byte date/markdown logic lives in [`inject`]).
//!
//! # Per-project routing
//!
//! Every data endpoint requires the `X-Kindling-Project` header. Its value is
//! the **project root string**; the daemon derives the SQLite DB via
//! [`kindling_store::project_db_path`] under [`ServerConfig::kindling_home`]
//! and caches one service per project. `/v1/health` needs no header; any other
//! endpoint without it returns `400`.
//!
//! # Lifecycle
//!
//! [`serve`] takes the exclusive ownership lock (an OS file lock the kernel
//! releases if the daemon dies, so there is no stale-file cleanup — see
//! [`pid`]), binds the UDS at mode `0600`, builds the router, and runs until
//! idle. The daemon shuts down after [`ServerConfig::idle_timeout`] of no
//! in-flight and no recent requests, then removes the socket and PID file and
//! releases the lock. The lock file itself is never deleted.
//!
//! [`serve_with_options`] adds daemon-wide [`ServeOptions`] and a per-call
//! [`ServeControl`] from [`serve_control`]: its [`ServeHandle`] learns when the
//! daemon holds the lock and listener, and can request shutdown. On every exit
//! after the listener is bound, serve stops accepting connections, gives open
//! connections up to [`CONNECTION_DRAIN`] after a shutdown trigger, bounds
//! request decoding so an incomplete request body cannot pin an activity guard
//! forever, refuses any undecoded or later request with `503`, and waits for
//! already-admitted database work to finish. Only then does it remove the
//! socket or port file and release the lock. A caller that drops the serve
//! future instead (an outer timeout, a `select!`, an aborted task) closes
//! admission the same way, and the lock and socket or port file are still kept
//! until that admitted work finishes.
//!
//! # Abandoned session capsules
//!
//! A Claude Code hook `session` capsule (intent
//! [`kindling_types::CLAUDE_CODE_SESSION_INTENT`]) left open by a session that
//! ended without a `SessionEnd` hook is closed once it has been idle for longer
//! than 24 hours (`KINDLING_ABANDONED_CAPSULE_HOURS` overrides it). Editor,
//! SDK and CLI capsules are never closed by recovery. A pass starts in the
//! background when the daemon first opens a project's database (the request
//! that opened it does not wait), and then every [`RECOVERY_PERIOD`] for each
//! open project. Passes are not request activity, so they never keep an idle
//! daemon alive, and they stop at the next capsule once [`serve`] returns.
//! Each close appends a `recovery-close` note to the capsule first.

mod config;
mod dto;
mod error;
mod generic_events;
mod handlers;
pub mod inject;
mod json_object;
mod options;
mod pid;
mod query;
mod state;
mod tcp;

pub use config::{ServerConfig, Transport, DEFAULT_IDLE_TIMEOUT};
pub use error::{ApiError, ServerError};
pub use handlers::{PROJECT_HEADER, SESSION_HEADER};
pub use options::{
    serve_control, GenericEventServerSettings, ServeControl, ServeHandle, ServeOptions,
};
pub use pid::{acquire_pid_lock, lock_path_for, PidGuard};
pub use state::AppState;

use std::future::IntoFuture;
use std::sync::Arc;
use std::time::Duration;

use axum::response::IntoResponse;
use axum::routing::{delete, patch, post};
use axum::Router;

/// How often a running daemon re-checks its open projects for abandoned
/// `session` capsules (besides the check when a project is first opened).
pub const RECOVERY_PERIOD: Duration = Duration::from_secs(3600);

/// Maximum wall-clock lifetime allowed for decoding an admitted HTTP request
/// (reading and parsing its body) before database work is entered.
pub(crate) const REQUEST_DECODE_TIMEOUT: Duration = CONNECTION_DRAIN;

tokio::task_local! {
    static REQUEST_DECODED: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>;
}

/// Signal that the current HTTP request has finished decoding and entered
/// database execution, lifting the request-decoding deadline so admitted
/// database work runs to completion.
pub(crate) fn mark_request_decoded() {
    let _ = REQUEST_DECODED.try_with(|slot| {
        let _ = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    });
}

fn shutting_down_response() -> axum::response::Response {
    (
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        [(axum::http::header::CONNECTION, "close")],
        axum::Json(serde_json::json!({ "error": "daemon is shutting down" })),
    )
        .into_response()
}

fn request_timeout_response() -> axum::response::Response {
    (
        axum::http::StatusCode::REQUEST_TIMEOUT,
        [(axum::http::header::CONNECTION, "close")],
        axum::Json(serde_json::json!({ "error": "request body timed out" })),
    )
        .into_response()
}

/// Spawn the periodic abandoned-capsule recovery task. The first pass runs one
/// `period` after the call (opening a project already ran one). Passes do not
/// touch the activity tracker.
fn spawn_recovery_task(state: AppState, period: Duration) -> tokio::task::JoinHandle<()> {
    // Built before spawning so the schedule starts at the call, not at the
    // task's first poll.
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tokio::spawn(async move {
        loop {
            ticker.tick().await;
            state.recover_all_projects().await;
        }
    })
}

/// Stops abandoned-capsule recovery when dropped, so background work ends
/// with [`serve`] on every exit path: it cancels the state's recovery (a pass
/// already running stops before its next capsule) and aborts the hourly task.
struct StopRecoveryOnDrop {
    state: AppState,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for StopRecoveryOnDrop {
    fn drop(&mut self) {
        self.state.cancel_recovery();
        self.task.abort();
    }
}

/// Generate a 256-bit per-daemon secret, hex-encoded (64 chars). Used to
/// authenticate non-health requests over the loopback-TCP transport, which —
/// unlike the UDS path's filesystem permissions — has no per-user boundary
/// (KINTEG-010).
fn generate_tcp_secret() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS CSPRNG available for daemon auth secret");
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// A fresh daemon instance id (KINTEG-016): 16 bytes from the OS RNG as 32
/// lowercase hex characters, independent of the TCP bearer secret, the pid
/// and the time. `None` if the RNG fails: the daemon then serves without an
/// id and its responses carry no instance header, which clients read as an
/// unknown identity. Serving on matters more than the signal, and an id
/// derived from anything else could repeat across daemons.
pub(crate) fn mint_instance_id() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    let mut hex = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    Some(hex)
}

/// Constant-time byte comparison so a bearer-token check does not leak the
/// secret through timing. Unequal lengths fail, but the loop still runs over
/// the presented value to keep the work data-independent.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Token-file path for a given port-file rendezvous.
///
/// The conventional default `kindling.port` keeps its stable legacy token
/// filename (`kindling.token`). Any other rendezvous appends `.token` to the full
/// filename: distinct custom files (`tenant-a.port`, `tenant-a.rendezvous`)
/// can never share a credential, and a file already named `*.token` cannot map
/// onto itself. Both the daemon and the client derive it from the shared
/// rendezvous so they agree.
fn token_path_for(port_path: &std::path::Path) -> std::path::PathBuf {
    if port_path.file_name().and_then(|n| n.to_str()) == Some("kindling.port") {
        return port_path.with_file_name("kindling.token");
    }
    let mut name = port_path.file_name().unwrap_or_default().to_os_string();
    name.push(".token");
    port_path.with_file_name(name)
}

/// Build the v1 API router over the given [`AppState`].
///
/// Exposed so integration tests (and the future CLI) can drive routes either
/// through the full [`serve`] over a temp socket or by serving this router
/// directly. An activity-tracking middleware updates the idle clock on every
/// request.
///
/// `tcp_secret` carries the per-daemon bearer secret when serving over loopback
/// TCP (KINTEG-010): when `Some`, a valid bearer authorizes data routes and
/// the full health response. Anonymous health requests receive capabilities
/// only. When `None` (UDS), socket permissions authorize all requests. The `X-Kindling-Project` header is routing only and
/// is never treated as authorization.
pub fn build_router(state: AppState, tcp_secret: Option<Arc<str>>) -> Router {
    let routes = Router::new()
        .route("/v1/health", axum::routing::get(handlers::health))
        .merge(generic_events::routes())
        .route("/v1/capsules", post(handlers::open_capsule))
        .route(
            "/v1/capsules/open",
            axum::routing::get(handlers::get_open_capsule),
        )
        .route("/v1/capsules/{id}/close", patch(handlers::close_capsule))
        .route("/v1/observations", post(handlers::append_observation))
        .route("/v1/observations/list", post(handlers::list_observations))
        .route(
            "/v1/observations/{id}/forget",
            post(handlers::forget_observation),
        )
        .route("/v1/retrieve", post(handlers::retrieve))
        .route("/v1/pins", post(handlers::create_pin))
        .route("/v1/pins/{id}", delete(handlers::unpin))
        .route(
            "/v1/context/session-start",
            post(handlers::session_start_context),
        )
        .route(
            "/v1/context/pre-compact",
            post(handlers::pre_compact_context),
        );
    finish_router(routes, state, tcp_secret)
}

/// A single registered project on an already authenticated embedded channel.
/// The caller must verify the peer and binding before dispatching each connection.
/// No standalone observation, retrieval or capsule routes are exposed.
pub struct RegisteredEvents {
    router: Router,
    activity: Arc<state::Activity>,
    owner: Arc<PidGuard>,
}

impl RegisteredEvents {
    /// Supply an isolated state per registration and the daemon's ownership lock.
    pub fn new(state: AppState, root: String, owner: Arc<PidGuard>) -> Self {
        let activity = state.activity().clone();
        let routes = generic_events::append_and_lookup()
            .layer(axum::middleware::from_fn(
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    let matches =
                        handlers::project_root(req.headers()).is_ok_and(|value| value == root);
                    async move {
                        if !matches {
                            return axum::http::StatusCode::FORBIDDEN.into_response();
                        }
                        next.run(req).await
                    }
                },
            ))
            .route("/v1/health", axum::routing::get(handlers::health));
        Self {
            router: finish_router(routes, state, None),
            activity,
            owner,
        }
    }

    /// Clone a router bound to this registration. Dropping the registration
    /// closes admission even on previously cloned routers.
    pub fn router(&self) -> Router {
        self.router.clone()
    }

    /// Close admission and finish work that has entered the storage layer.
    pub async fn drain(&self) {
        self.activity.close();
        self.activity.drained().await;
    }
}

impl Drop for RegisteredEvents {
    fn drop(&mut self) {
        let owner = self.owner.clone();
        self.activity
            .release_when_drained(Box::new(move || drop(owner)));
    }
}

fn finish_router(
    routes: Router<AppState>,
    state: AppState,
    tcp_secret: Option<Arc<str>>,
) -> Router {
    let activity = Arc::clone(state.activity());
    let instance = state
        .instance_id()
        .and_then(|id| axum::http::HeaderValue::from_str(id).ok());
    routes
        .layer(axum::middleware::from_fn(
            move |req, next: axum::middleware::Next| {
                let activity = Arc::clone(&activity);
                async move {
                    // A connection can outlive serve's drain bound, and with
                    // it this router. Once serve has closed admission, refuse
                    // the request rather than run it after the lock is gone.
                    let Some(_request) = state::RequestGuard::admit(Arc::clone(&activity)) else {
                        return shutting_down_response();
                    };
                    // Bound request decoding so a stalled body cannot hold an
                    // activity guard forever across idle or shutdown drains.
                    // Once database work is entered (`mark_request_decoded`),
                    // `_request` stays held without a timeout until completion.
                    let (decoded_tx, mut decoded_rx) = tokio::sync::oneshot::channel::<()>();
                    let mut closed = activity.closed();
                    let decode_deadline = tokio::time::sleep(REQUEST_DECODE_TIMEOUT);
                    tokio::pin!(decode_deadline);
                    let next_fut = REQUEST_DECODED
                        .scope(std::sync::Mutex::new(Some(decoded_tx)), next.run(req));
                    tokio::pin!(next_fut);

                    enum DecodeOutcome {
                        Responded(axum::response::Response),
                        Decoded,
                        ShuttingDown,
                        TimedOut,
                    }

                    let outcome = tokio::select! {
                        biased;
                        resp = &mut next_fut => DecodeOutcome::Responded(resp),
                        _ = &mut decoded_rx => DecodeOutcome::Decoded,
                        _ = closed.wait_for(|&is_closed| is_closed) => DecodeOutcome::ShuttingDown,
                        () = &mut decode_deadline => DecodeOutcome::TimedOut,
                    };

                    match outcome {
                        DecodeOutcome::Responded(resp) => resp,
                        DecodeOutcome::Decoded => next_fut.await,
                        DecodeOutcome::ShuttingDown => shutting_down_response(),
                        DecodeOutcome::TimedOut => request_timeout_response(),
                    }
                }
            },
        ))
        // TCP bearer-auth gate (KINTEG-010). Added after the activity layer so
        // it runs OUTERMOST — an unauthenticated request is rejected before it
        // touches a handler. A no-op when `tcp_secret` is None (UDS path).
        .layer(axum::middleware::from_fn(
            move |mut req: axum::extract::Request, next: axum::middleware::Next| {
                let tcp_secret = tcp_secret.clone();
                async move {
                    if let Some(secret) = tcp_secret.as_deref() {
                        let presented = req
                            .headers()
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .and_then(|v| v.strip_prefix("Bearer "));
                        let authorized = presented.is_some_and(|token| {
                            constant_time_eq(token.as_bytes(), secret.as_bytes())
                        });
                        if !authorized {
                            if req.uri().path() != "/v1/health" {
                                return axum::http::StatusCode::UNAUTHORIZED.into_response();
                            }
                            req.extensions_mut().insert(handlers::PublicHealth);
                        }
                    }
                    next.run(req).await
                }
            },
        ))
        // Daemon identity (KINTEG-016). Added last so it runs outermost and
        // labels every response the router writes, including the bearer
        // gate's 401, the drain's 503, the 404 fallback and 405.
        .layer(axum::middleware::map_response(
            move |mut response: axum::response::Response| {
                let instance = instance.clone();
                async move {
                    if let Some(value) = instance {
                        response.headers_mut().insert(
                            axum::http::HeaderName::from_static(
                                kindling_types::DAEMON_INSTANCE_HEADER,
                            ),
                            value,
                        );
                    }
                    response
                }
            },
        ))
        .with_state(state)
}

/// Run the daemon to completion: acquire the PID lock, bind the UDS at mode
/// `0600`, serve the v1 API, and shut down on idle — cleaning up the socket and
/// PID file on exit.
///
/// Resolves `Ok(())` on a clean idle shutdown, so callers (and tests) can wrap
/// it in a `tokio::time::timeout`.
pub async fn serve(config: ServerConfig) -> Result<(), ServerError> {
    serve_with_options(config, ServeOptions::default(), ServeControl::default()).await
}

/// [`serve`] with serve-time options and a per-call [`ServeControl`].
///
/// The control's [`ServeHandle`] learns when the daemon holds its ownership
/// lock and listener, and can stop it. On every exit after the listener is
/// bound, including idle shutdown, serve stops accepting connections and waits
/// for in-flight requests and keyed database work to finish before it
/// releases the lock and the socket or port file. Connections still open
/// [`CONNECTION_DRAIN`] after a shutdown request are left to close on their
/// own; in-flight work is still waited for.
///
/// Dropping the returned future before it completes stops admitting requests
/// at once, but does not release ownership early: the lock, PID file and
/// socket or port file stay until already-admitted database work finishes,
/// even though the future is gone.
pub async fn serve_with_options(
    config: ServerConfig,
    options: ServeOptions,
    control: ServeControl,
) -> Result<(), ServerError> {
    let state = AppState::new(config.kindling_home.clone())
        .with_generic_event_settings(options.generic_events);
    serve_with_state(config, state, control).await
}

/// How long a shutdown request waits for open connections to close before
/// serve stops waiting for them.
pub const CONNECTION_DRAIN: Duration = Duration::from_secs(5);

/// [`serve`] over a prepared [`AppState`] (tests install hooks on it).
async fn serve_with_state(
    config: ServerConfig,
    state: AppState,
    mut control: ServeControl,
) -> Result<(), ServerError> {
    if config.transport == Transport::Tcp {
        tcp::prepare_rendezvous(&config.port_path)?;
    }
    // Declared before everything serve spawns, so it drops last: a caller
    // that drops this future mid-drain still releases nothing until admitted
    // work finishes (GH-520).
    let mut ownership = ServeOwnership::new(
        acquire_pid_lock(&config.pid_path)?,
        state.activity().clone(),
    );
    // One id per serve call, minted once this call owns the lock, so a daemon
    // that loses the lock race never has one (KINTEG-016).
    let instance: Option<Arc<str>> = mint_instance_id().map(Arc::from);
    let state = state.set_instance_id(instance.clone());
    if let Some(instance) = instance {
        control.assign_instance(instance);
    }

    // The loopback-TCP transport has no per-user boundary (any local process can
    // connect to 127.0.0.1:<port>), so it requires a per-daemon bearer secret;
    // the UDS path relies on filesystem permissions and needs none (KINTEG-010).
    let tcp_secret: Option<Arc<str>> = match config.transport {
        Transport::Tcp => Some(Arc::from(generate_tcp_secret().as_str())),
        #[cfg(unix)]
        Transport::Uds => None,
    };
    let app = build_router(state.clone(), tcp_secret.clone());
    let _recovery = StopRecoveryOnDrop {
        state: state.clone(),
        task: spawn_recovery_task(state.clone(), RECOVERY_PERIOD),
    };

    match config.transport {
        #[cfg(unix)]
        Transport::Uds => {
            // `serve_on_uds` hands the bound socket to `ownership`, which
            // unlinks only that inode, then removes the PID file and releases
            // the lock.
            serve_on_uds(
                &config,
                app,
                state.activity().clone(),
                &control,
                &mut ownership,
            )
            .await
        }
        Transport::Tcp => {
            let secret = tcp_secret.expect("TCP transport always has an auth secret");
            serve_on_tcp(
                &config,
                app,
                state.activity().clone(),
                &secret,
                &control,
                &mut ownership,
            )
            .await
        }
    }
}

/// One serve call's daemon ownership: the PID lock, plus the rendezvous files
/// (socket, or port and token files) to remove before the lock is released.
///
/// The lock must outlive every database operation the daemon admitted, so no
/// new daemon opens the database while an old commit is still running. On the
/// normal path serve has already waited for that work, and dropping this
/// releases at once. If the caller drops the serve future first (an outer
/// timeout, a `select!`, an aborted task), the drop closes admission and parks
/// the release on the [`state::Activity`] tracker, and the last in-flight
/// request or keyed task to finish runs it (GH-520).
struct ServeOwnership {
    activity: Arc<state::Activity>,
    release: Option<OwnershipRelease>,
}

impl ServeOwnership {
    fn new(pid_guard: PidGuard, activity: Arc<state::Activity>) -> Self {
        Self {
            activity,
            release: Some(OwnershipRelease {
                rendezvous: Vec::new(),
                _pid_guard: pid_guard,
            }),
        }
    }

    /// Remove `rendezvous` when ownership is released, before the lock.
    fn remove_on_release(&mut self, rendezvous: Rendezvous) {
        if let Some(release) = self.release.as_mut() {
            release.rendezvous.push(rendezvous);
        }
    }
}

impl Drop for ServeOwnership {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            self.activity
                .release_when_drained(Box::new(move || drop(release)));
        }
    }
}

/// Removes the rendezvous files on drop. The PID guard is dropped after that
/// (fields drop after `drop` runs), so the lock is released last.
struct OwnershipRelease {
    rendezvous: Vec<Rendezvous>,
    _pid_guard: PidGuard,
}

impl Drop for OwnershipRelease {
    fn drop(&mut self) {
        for rendezvous in self.rendezvous.drain(..) {
            rendezvous.remove();
        }
    }
}

/// A file through which clients find this daemon.
enum Rendezvous {
    /// The UDS path. Unlinked only while it is still the socket that was
    /// bound; a replacement (a regular file, another socket) is left alone.
    #[cfg(unix)]
    Socket {
        path: std::path::PathBuf,
        bound: Option<BoundSocket>,
    },
    /// The TCP port or token file, removed best-effort.
    File(std::path::PathBuf),
}

impl Rendezvous {
    fn remove(self) {
        match self {
            #[cfg(unix)]
            Self::Socket { path, bound } => {
                let _ = remove_unix_socket(&path, bound);
            }
            Self::File(path) => {
                let _ = remove_path_if_exists(&path);
            }
        }
    }
}

/// Run `server` until it stops on its own (idle or error), or until
/// [`CONNECTION_DRAIN`] after a stop trigger. Then cut off any still-decoding
/// requests and wait for admitted database work and keyed tasks to finish.
///
/// Keyed work keeps running on the blocking pool after its client leaves.
/// [`ServeOwnership`] removes the socket or port file, and then releases the
/// PID lock, only after that work drains, so no new daemon opens the database
/// while an old commit is still running. It does so whether this returns or
/// the serve future is dropped first.
async fn run_until_drained<F>(
    server: F,
    activity: &state::Activity,
    mut stop_notified: tokio::sync::watch::Receiver<bool>,
) -> std::io::Result<()>
where
    F: std::future::Future<Output = std::io::Result<()>>,
{
    let result = tokio::select! {
        result = server => result,
        () = async {
            let _ = stop_notified.wait_for(|&stopped| stopped).await;
            tokio::time::sleep(CONNECTION_DRAIN).await;
        } => Ok(()),
    };
    // A connection still open past the bound keeps its task and the router.
    // Close admission before draining, so nothing new starts after the drain
    // and any request still waiting on body decoding releases its guard.
    activity.close();
    activity.drained().await;
    result
}

/// Graceful-shutdown trigger: idle, or a shutdown request.
fn stop_signal(
    activity: Arc<state::Activity>,
    idle_timeout: Duration,
    control: &ServeControl,
    stop_tx: tokio::sync::watch::Sender<bool>,
) -> impl std::future::Future<Output = ()> + Send + 'static {
    let shutdown = control.shutdown_requested();
    async move {
        tokio::select! {
            () = wait_until_idle(activity, idle_timeout) => {}
            () = shutdown => {}
        }
        stop_tx.send_replace(true);
    }
}

/// Idle-shutdown future: resolves once the daemon has been idle for
/// `idle_timeout`. Polled at a fraction of the timeout (min 25ms) so short
/// test timeouts still fire promptly.
async fn wait_until_idle(activity: Arc<state::Activity>, idle_timeout: Duration) {
    let poll = idle_timeout
        .checked_div(4)
        .unwrap_or(idle_timeout)
        .max(Duration::from_millis(25));
    loop {
        tokio::time::sleep(poll).await;
        if activity.is_idle_for(idle_timeout) {
            return;
        }
    }
}

#[cfg(unix)]
async fn serve_on_uds(
    config: &ServerConfig,
    app: Router,
    activity: Arc<state::Activity>,
    control: &ServeControl,
    ownership: &mut ServeOwnership,
) -> Result<(), ServerError> {
    // A leftover socket from an unclean shutdown would make placing the new
    // one fail with EEXIST. Remove it only when the path is already a socket
    // (the PID lock guarantees no live daemon is using it). A regular file at
    // this path is left untouched so startup cannot delete user data.
    let _ = remove_unix_socket(&config.socket_path, None);
    prepare_socket_dir(&config.socket_path, &config.kindling_home)?;
    let (listener, bound) = bind_private_socket(&config.socket_path)?;
    // From here on the socket is removed with ownership: on return, on error,
    // and when this future is dropped (after admitted work drains).
    ownership.remove_on_release(Rendezvous::Socket {
        path: config.socket_path.clone(),
        bound,
    });

    control.mark_ready();
    let idle_timeout = config.idle_timeout;
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let server = axum::serve(listener, app)
        .with_graceful_shutdown(stop_signal(
            activity.clone(),
            idle_timeout,
            control,
            stop_tx,
        ))
        .into_future();
    run_until_drained(server, &activity, stop_rx).await?;
    Ok(())
}

/// Serve over loopback TCP on an ephemeral `127.0.0.1` port.
///
/// Compiled on all platforms (it is the Windows default, and is exercised by
/// the Linux test suite). Binds `127.0.0.1:0`, reads back the OS-assigned port,
/// and publishes it as decimal text to [`ServerConfig::port_path`] so the
/// client can discover where to connect — TCP has no filesystem rendezvous like
/// a UDS path. The port file is removed (best-effort) on shutdown.
async fn serve_on_tcp(
    config: &ServerConfig,
    app: Router,
    activity: Arc<state::Activity>,
    secret: &str,
    control: &ServeControl,
    ownership: &mut ServeOwnership,
) -> Result<(), ServerError> {
    use tokio::net::TcpListener;

    let (acceptor, credentials) = tcp::identity(secret)?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    // The client can authenticate the TLS peer as soon as it discovers the port.
    let token_path = token_path_for(&config.port_path);
    tcp::publish_credentials(&token_path, credentials.as_bytes())?;
    // Both side-channel files go with ownership from here on, mirroring the
    // UDS socket. The port file is registered before it is written, so a
    // failed or partial write is cleaned up too.
    ownership.remove_on_release(Rendezvous::File(token_path));
    ownership.remove_on_release(Rendezvous::File(config.port_path.clone()));
    std::fs::write(&config.port_path, port.to_string())?;
    let listener = tcp::TlsListener::new(listener, acceptor);
    control.mark_ready();

    let idle_timeout = config.idle_timeout;
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let server = axum::serve(listener, app)
        .with_graceful_shutdown(stop_signal(
            activity.clone(),
            idle_timeout,
            control,
            stop_tx,
        ))
        .into_future();
    run_until_drained(server, &activity, stop_rx).await?;
    Ok(())
}

/// Make sure the socket's parent directory exists, without loosening or
/// tightening a directory the caller supplied (GH-515).
///
/// Directories kindling owns are private (`0700`): the kindling home, and any
/// directory created here. An existing caller-supplied directory keeps its
/// mode; [`bind_private_socket`] keeps the socket private inside it.
#[cfg(unix)]
fn prepare_socket_dir(
    socket_path: &std::path::Path,
    kindling_home: &std::path::Path,
) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    let Some(parent) = socket_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Ok(());
    };
    let private = std::fs::Permissions::from_mode(0o700);
    if !parent.try_exists()? {
        // Every missing level is created 0700 (the umask can only narrow it);
        // the leaf is set explicitly in case the umask stripped owner bits.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        std::fs::set_permissions(parent, private)?;
    } else if is_same_dir(parent, kindling_home) {
        std::fs::set_permissions(parent, private)?;
    }
    Ok(())
}

/// Whether `a` and `b` name the same existing directory.
#[cfg(unix)]
fn is_same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Bind the daemon socket at `path` with no window in which another user can
/// connect to it.
///
/// `bind` creates the socket with the process umask, and the umask is
/// process-wide (the server may run inside a host application), so it is not
/// narrowed here. Instead the socket is bound inside a fresh `0700`
/// subdirectory of the target directory, where no other user can reach it,
/// set to `0600`, and only then linked into place. `link` is atomic on the
/// same filesystem and, unlike `rename`, never replaces an existing entry, so
/// a regular file or symlink at `path` is left alone and startup fails. The
/// subdirectory and its entry are removed on success and on every error.
///
/// Returns the listener and the identity of the socket now at `path`.
#[cfg(unix)]
fn bind_private_socket(
    path: &std::path::Path,
) -> std::io::Result<(tokio::net::UnixListener, Option<BoundSocket>)> {
    use std::os::unix::fs::PermissionsExt;

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    // `mkdir` with a random name: it fails rather than follow anything an
    // attacker planted, and tempfile retries on a name collision. The short
    // names keep the staging path within the socket path-length limit: it is
    // at most 11 bytes longer than `<parent>/<name>` (`/.kXXXXXX/s`).
    let staging = tempfile::Builder::new()
        .prefix(".k")
        .rand_bytes(6)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    // Restore owner bits a restrictive umask stripped from the `mkdir`.
    std::fs::set_permissions(staging.path(), std::fs::Permissions::from_mode(0o700))?;
    // tempfile makes its path absolute; bind through `parent` as given, so a
    // relative socket path stays relative and short. This assumes the cwd
    // does not change before `bind`; if a host thread does change it, bind
    // fails (no such staging directory there) and the staging dir is still
    // removed through its absolute path.
    let staged = match staging.path().file_name() {
        Some(name) => parent.join(name).join("s"),
        None => staging.path().join("s"),
    };
    let listener = tokio::net::UnixListener::bind(&staged)?;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o600))?;
    let bound = unix_socket_identity(&staged)?;
    std::fs::hard_link(&staged, path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            std::io::Error::new(
                e.kind(),
                format!(
                    "socket path {} is occupied by something that is not a socket: {e}",
                    path.display()
                ),
            )
        } else {
            e
        }
    })?;
    // Best effort: the socket is already in place and owned by the caller's
    // cleanup, so a failure here only leaves an empty private directory.
    let _ = staging.close();
    Ok((listener, bound))
}

fn remove_path_if_exists(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct BoundSocket {
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
fn unix_socket_identity(path: &std::path::Path) -> std::io::Result<Option<BoundSocket>> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => Ok(Some(BoundSocket {
            dev: meta.dev(),
            ino: meta.ino(),
        })),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Remove `path` when it is a Unix socket.
///
/// When `bound` is `Some`, the inode must match the socket captured after
/// bind. When `bound` is `None`, any socket is removed (a stale socket before
/// bind). Regular files, directories, and symlinks are left in place.
#[cfg(unix)]
fn remove_unix_socket(path: &std::path::Path, bound: Option<BoundSocket>) -> std::io::Result<()> {
    match unix_socket_identity(path)? {
        Some(current) if bound.is_none() || bound == Some(current) => {}
        Some(_) | None => return Ok(()),
    }
    remove_path_if_exists(path)
}

#[cfg(test)]
mod token_path_tests {
    use super::*;
    use std::path::Path;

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
}

#[cfg(test)]
mod tests {
    use super::*;
    use kindling_service::{AppendObservationOptions, OpenCapsuleOptions};
    use kindling_types::{CapsuleStatus, CapsuleType, ObservationInput, ObservationKind, ScopeIds};

    const HOUR_MS: i64 = 3_600_000;
    const PROJECT: &str = "/tmp/kindling-test/recovery-periodic";

    fn wall_now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    /// Seed a hook session capsule opened 30 h ago whose last observation is
    /// 25 h old.
    fn seed_abandoned(state: &AppState, session: &str) -> String {
        seed_abandoned_with_intent(state, kindling_types::CLAUDE_CODE_SESSION_INTENT, session)
    }

    /// As [`seed_abandoned`], with the capsule opened under `intent`.
    fn seed_abandoned_with_intent(state: &AppState, intent: &str, session: &str) -> String {
        let writer = state.service_for(PROJECT).unwrap();
        let svc = writer.lock().unwrap();
        seed_into(&svc, intent, session)
    }

    /// Seed `count` abandoned hook capsules straight into the project database
    /// under `home`, before any daemon opens it. Returns their ids.
    fn seed_before_open(home: &std::path::Path, count: usize) -> Vec<String> {
        let svc = kindling_service::KindlingService::open(&kindling_store::project_db_path(
            home, PROJECT,
        ))
        .unwrap();
        (0..count)
            .map(|i| {
                seed_into(
                    &svc,
                    kindling_types::CLAUDE_CODE_SESSION_INTENT,
                    &format!("s-{i}"),
                )
            })
            .collect()
    }

    /// A capsule opened 30 h ago whose last observation is 25 h old.
    fn seed_into(svc: &kindling_service::KindlingService, intent: &str, session: &str) -> String {
        let scope = ScopeIds {
            session_id: Some(session.to_string()),
            ..Default::default()
        };
        let now = wall_now();
        let capsule = svc
            .open_capsule_at(
                OpenCapsuleOptions {
                    kind: CapsuleType::Session,
                    intent: intent.to_string(),
                    scope_ids: scope.clone(),
                    id: None,
                },
                now - 30 * HOUR_MS,
            )
            .unwrap();
        svc.append_observation_at(
            ObservationInput {
                id: None,
                kind: ObservationKind::Message,
                content: "last words".to_string(),
                provenance: None,
                ts: Some(now - 25 * HOUR_MS),
                scope_ids: scope,
                redacted: None,
            },
            AppendObservationOptions::default(),
            now - 25 * HOUR_MS,
        )
        .unwrap();
        capsule.id
    }

    fn status(state: &AppState, capsule_id: &str) -> CapsuleStatus {
        let writer = state.service_for(PROJECT).unwrap();
        let svc = writer.lock().unwrap();
        svc.get_capsule(capsule_id).unwrap().unwrap().status
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_pass_closes_capsules_abandoned_after_first_open() {
        let home = tempfile::tempdir().unwrap();
        let state = AppState::new(home.path().to_path_buf())
            .with_abandoned_after(Duration::from_secs(24 * 3600));
        // First open runs its own pass in the background on an empty project.
        // Wait for it, then seed, so only the periodic pass can close it.
        state.service_for(PROJECT).unwrap();
        state.first_pass_finished(PROJECT).await;
        let capsule = seed_abandoned(&state, "s-after-open");
        assert_eq!(status(&state, &capsule), CapsuleStatus::Open);

        // A real request guard would stamp last-activity with a nonzero time.
        std::thread::sleep(Duration::from_millis(5));
        let activity = Arc::clone(state.activity());
        let last_active_before = activity.last_active_ms();

        let task = StopRecoveryOnDrop {
            state: state.clone(),
            task: spawn_recovery_task(state.clone(), RECOVERY_PERIOD),
        };

        tokio::time::advance(RECOVERY_PERIOD - Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            status(&state, &capsule),
            CapsuleStatus::Open,
            "no pass before the period elapses"
        );

        tokio::time::advance(Duration::from_secs(60)).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while status(&state, &capsule) == CapsuleStatus::Open {
            assert!(
                std::time::Instant::now() < deadline,
                "periodic pass never closed the abandoned capsule"
            );
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(task);

        assert_eq!(
            activity.last_active_ms(),
            last_active_before,
            "a background pass must not reset the idle-shutdown clock"
        );
        assert_eq!(activity.in_flight(), 0);
        assert!(activity.is_idle_for(Duration::from_millis(5)));
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_pass_leaves_active_capsules_open() {
        let home = tempfile::tempdir().unwrap();
        let state = AppState::new(home.path().to_path_buf())
            .with_abandoned_after(Duration::from_secs(24 * 3600));
        let writer = state.service_for(PROJECT).unwrap();
        state.first_pass_finished(PROJECT).await;
        let live = writer
            .lock()
            .unwrap()
            .open_capsule(OpenCapsuleOptions {
                kind: CapsuleType::Session,
                intent: kindling_types::CLAUDE_CODE_SESSION_INTENT.to_string(),
                scope_ids: ScopeIds {
                    session_id: Some("s-live".to_string()),
                    ..Default::default()
                },
                id: None,
            })
            .unwrap()
            .id;
        let abandoned = seed_abandoned(&state, "s-gone");
        let editor = seed_abandoned_with_intent(&state, "VS Code editor session", "s-editor");

        let _task = StopRecoveryOnDrop {
            state: state.clone(),
            task: spawn_recovery_task(state.clone(), RECOVERY_PERIOD),
        };
        tokio::time::advance(RECOVERY_PERIOD).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while status(&state, &abandoned) == CapsuleStatus::Open {
            assert!(std::time::Instant::now() < deadline, "pass never ran");
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(status(&state, &live), CapsuleStatus::Open);
        assert_eq!(
            status(&state, &editor),
            CapsuleStatus::Open,
            "the hourly pass never closes a non-hook capsule"
        );
    }

    /// Longest a [`Gate`] holds a pass.
    const GATE_MAX_HOLD: Duration = Duration::from_secs(10);

    /// Gate for the recovery test hook, which runs before each capsule of a
    /// pass. The call numbered `hold_at` (0-based, across all passes) blocks
    /// until [`Gate::release`]; every other call passes straight through.
    struct Gate {
        state: std::sync::Mutex<GateState>,
        changed: std::sync::Condvar,
    }

    struct GateState {
        arrived: usize,
        hold_at: Option<usize>,
    }

    impl Gate {
        fn hold_at(call: usize) -> Arc<Self> {
            Arc::new(Self {
                state: std::sync::Mutex::new(GateState {
                    arrived: 0,
                    hold_at: Some(call),
                }),
                changed: std::sync::Condvar::new(),
            })
        }

        fn hook(self: &Arc<Self>) -> Arc<dyn Fn() + Send + Sync> {
            let gate = Arc::clone(self);
            Arc::new(move || {
                let mut state = gate.state.lock().unwrap();
                let me = state.arrived;
                state.arrived += 1;
                gate.changed.notify_all();
                // Held at most `GATE_MAX_HOLD`, so a regression that makes a
                // request wait for the pass fails the test instead of hanging
                // it (runtime shutdown waits for blocking threads).
                let (_state, timeout) = gate
                    .changed
                    .wait_timeout_while(state, GATE_MAX_HOLD, |s| s.hold_at == Some(me))
                    .unwrap();
                assert!(
                    !timeout.timed_out(),
                    "recovery gate held call {me} for {GATE_MAX_HOLD:?} without a release: \
                     the test never released it, or a request waited for the pass"
                );
            })
        }

        /// Block until at least `calls` calls have reached the hook.
        async fn arrived(self: &Arc<Self>, calls: usize) {
            let gate = Arc::clone(self);
            tokio::task::spawn_blocking(move || {
                let state = gate.state.lock().unwrap();
                let (_state, timeout) = gate
                    .changed
                    .wait_timeout_while(state, Duration::from_secs(10), |s| s.arrived < calls)
                    .unwrap();
                assert!(!timeout.timed_out(), "the pass never reached call {calls}");
            })
            .await
            .unwrap();
        }

        fn release(&self) {
            self.state.lock().unwrap().hold_at = None;
            self.changed.notify_all();
        }
    }

    /// Statuses of `ids`, read on a fresh connection.
    fn statuses(home: &std::path::Path, ids: &[String]) -> Vec<CapsuleStatus> {
        let svc = kindling_service::KindlingService::open(&kindling_store::project_db_path(
            home, PROJECT,
        ))
        .unwrap();
        ids.iter()
            .map(|id| svc.get_capsule(id).unwrap().unwrap().status)
            .collect()
    }

    fn closed_count(home: &std::path::Path, ids: &[String]) -> usize {
        statuses(home, ids)
            .into_iter()
            .filter(|s| *s == CapsuleStatus::Closed)
            .count()
    }

    fn test_config(home: &std::path::Path, idle_timeout: Duration) -> ServerConfig {
        ServerConfig {
            socket_path: home.join("k.sock"),
            kindling_home: home.to_path_buf(),
            pid_path: home.join("k.pid"),
            port_path: home.join("k.port"),
            idle_timeout,
            transport: Transport::default(),
        }
    }

    async fn wait_for_socket(path: &std::path::Path) {
        for _ in 0..400 {
            if path.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("daemon socket never appeared");
    }

    /// One HTTP/1 request on its own connection, closed afterwards. Fails the
    /// test if the response takes longer than `budget`.
    #[cfg(unix)]
    async fn request_within(
        socket: &std::path::Path,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
        budget: Duration,
    ) -> axum::http::StatusCode {
        use http_body_util::BodyExt;
        let send = async {
            let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
            let (mut sender, conn) =
                hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
                    .await
                    .unwrap();
            let conn = tokio::spawn(conn);
            let req = hyper::Request::builder()
                .method(method)
                .uri(path)
                .header("host", "kindling.local")
                .header("content-type", "application/json")
                .header(PROJECT_HEADER, PROJECT)
                .body(body.map(|b| b.to_string()).unwrap_or_default())
                .unwrap();
            let resp = sender.send_request(req).await.unwrap();
            let status = resp.status();
            resp.into_body().collect().await.unwrap();
            drop(sender);
            let _ = conn.await;
            status
        };
        tokio::time::timeout(budget, send)
            .await
            .unwrap_or_else(|_| panic!("{method} {path} took longer than {budget:?}"))
    }

    const HOOK_BUDGET: Duration = Duration::from_millis(500);

    /// The first request returns without waiting for the first pass, and an
    /// append made while the pass is part-way through is not held behind it:
    /// the writer is locked per capsule, never across the pass.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn first_pass_runs_in_the_background_and_lets_appends_through() {
        let home = tempfile::tempdir().unwrap();
        let ids = seed_before_open(home.path(), 3);
        // The first capsule closes, then the pass stops before the second.
        let gate = Gate::hold_at(1);
        let state = AppState::new(home.path().to_path_buf()).with_recovery_hook(gate.hook());
        let config = test_config(home.path(), Duration::from_secs(3600));
        let socket = config.socket_path.clone();
        let server = tokio::spawn(serve_with_state(
            config,
            state.clone(),
            ServeControl::default(),
        ));
        wait_for_socket(&socket).await;

        // The request that opens the project returns while the pass is held.
        let status = request_within(
            &socket,
            "GET",
            "/v1/capsules/open?sessionId=s-unrelated",
            None,
            HOOK_BUDGET,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);

        gate.arrived(2).await;
        assert_eq!(closed_count(home.path(), &ids), 1, "the pass is mid-sweep");
        let status = request_within(
            &socket,
            "POST",
            "/v1/observations",
            Some(serde_json::json!({
                "kind": "message",
                "content": "a hook capture during the sweep",
                "scopeIds": { "sessionId": "s-live" },
            })),
            HOOK_BUDGET,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::CREATED);

        gate.release();
        state.first_pass_finished(PROJECT).await;
        assert_eq!(closed_count(home.path(), &ids), 3);
        server.abort();
    }

    /// The first pass holds no request guard, so the daemon idles out while it
    /// is still running; when `serve` returns, the pass stops at the next
    /// capsule instead of finishing the backlog.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn idle_shutdown_happens_during_a_pass_and_stops_it() {
        let home = tempfile::tempdir().unwrap();
        let ids = seed_before_open(home.path(), 3);
        let gate = Gate::hold_at(1);
        let state = AppState::new(home.path().to_path_buf()).with_recovery_hook(gate.hook());
        let config = test_config(home.path(), Duration::from_millis(200));
        let socket = config.socket_path.clone();
        let server = tokio::spawn(serve_with_state(
            config,
            state.clone(),
            ServeControl::default(),
        ));
        wait_for_socket(&socket).await;

        let status = request_within(
            &socket,
            "GET",
            "/v1/capsules/open?sessionId=s-x",
            None,
            HOOK_BUDGET,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        gate.arrived(2).await;

        // The pass is held mid-sweep, yet the daemon still shuts down on idle.
        tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .expect("a running recovery pass must not keep the daemon alive")
            .unwrap()
            .unwrap();
        assert_eq!(state.activity().in_flight(), 0);

        gate.release();
        state.first_pass_finished(PROJECT).await;
        assert_eq!(
            closed_count(home.path(), &ids),
            1,
            "after serve returns the pass closes nothing more"
        );
    }

    /// Wait up to five seconds for `acquire_pid_lock` to succeed.
    #[cfg(unix)]
    async fn acquire_within_budget(pid_path: &std::path::Path) -> PidGuard {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            match acquire_pid_lock(pid_path) {
                Ok(guard) => return guard,
                Err(ServerError::AlreadyRunning(_)) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(err) => panic!("ownership was never released: {err}"),
            }
        }
    }

    /// GH-520: a caller that drops the serve future (an outer timeout, a
    /// `select!`, or an aborted task) while admitted database work is still
    /// running on the blocking pool must not release ownership early. The
    /// lock, PID file and socket stay until that work drains, so no new daemon
    /// can open the database under it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_serve_keeps_ownership_until_admitted_db_work_drains() {
        use std::sync::mpsc;

        let home = tempfile::tempdir().unwrap();
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let entered_tx = std::sync::Mutex::new(entered_tx);
        let release_rx = std::sync::Mutex::new(release_rx);
        let state = AppState::new(home.path().to_path_buf()).with_read_hook(Arc::new(move || {
            let _ = entered_tx.lock().unwrap().send(());
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30));
        }));
        let config = test_config(home.path(), Duration::from_secs(3600));
        let socket = config.socket_path.clone();
        let pid_path = config.pid_path.clone();
        let server = tokio::spawn(serve_with_state(
            config,
            state.clone(),
            ServeControl::default(),
        ));
        wait_for_socket(&socket).await;

        // A read enters the database and stalls there, on the blocking pool.
        let read = tokio::spawn({
            let socket = socket.clone();
            async move {
                request_within(
                    &socket,
                    "POST",
                    "/v1/retrieve",
                    Some(serde_json::json!({ "query": "alpha", "scopeIds": {} })),
                    Duration::from_secs(30),
                )
                .await
            }
        });
        tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the read never reached the database");
        })
        .await
        .unwrap();

        // The caller cancels serve before the drain completes.
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
        // Let any release that runs on drop settle before checking.
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert!(
            matches!(
                acquire_pid_lock(&pid_path),
                Err(ServerError::AlreadyRunning(_))
            ),
            "the lock must stay held while admitted database work runs"
        );
        assert!(pid_path.exists(), "the PID file must stay with the lock");
        assert!(socket.exists(), "the socket must stay until the drain");

        // Once the work finishes, ownership is released and the socket goes.
        release_tx.send(()).unwrap();
        let guard = acquire_within_budget(&pid_path).await;
        assert!(!socket.exists(), "the released daemon removes its socket");
        assert_eq!(state.activity().in_flight(), 0);
        drop(guard);
        // The connection may or may not deliver the response once serve is
        // gone; only ownership matters here.
        read.abort();
        let _ = read.await;
    }

    /// A writer hook that reports each ordinary write or keyed task as it
    /// enters its database work, holding writer admission.
    fn writer_entries() -> (
        crate::state::WriterHook,
        tokio::sync::mpsc::UnboundedReceiver<()>,
    ) {
        let (entered_tx, entered_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let hook: crate::state::WriterHook = Arc::new(move || {
            let _ = entered_tx.send(());
        });
        (hook, entered_rx)
    }

    /// Wait, within a bound, until a write or keyed task has entered its
    /// database work.
    async fn expect_writer_entry(
        entered: &mut tokio::sync::mpsc::UnboundedReceiver<()>,
        what: &str,
    ) {
        tokio::time::timeout(Duration::from_secs(10), entered.recv())
            .await
            .unwrap_or_else(|_| panic!("{what} never reached its database work"))
            .expect("the writer hook outlives the test");
    }

    /// Hold the project database's write lock from a connection the daemon
    /// does not own, so admitted database work blocks inside its task.
    fn hold_write_lock(home: &std::path::Path) -> kindling_service::KindlingService {
        let external = kindling_service::KindlingService::open(&kindling_store::project_db_path(
            home, PROJECT,
        ))
        .unwrap();
        external
            .store()
            .connection()
            .execute_batch("BEGIN IMMEDIATE")
            .unwrap();
        external
    }

    /// A keyed append whose client disconnects after the append has entered
    /// its blocking task still holds the shutdown drain: serve keeps its
    /// socket and PID lock until the append commits.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_waits_for_keyed_work_whose_client_went_away() {
        let home = tempfile::tempdir().unwrap();
        let (hook, mut entered) = writer_entries();
        let state = AppState::new(home.path().to_path_buf()).with_writer_hook(hook);
        let config = test_config(home.path(), Duration::from_secs(3600));
        let socket = config.socket_path.clone();
        let pid_path = config.pid_path.clone();
        let (control, handle) = serve_control();
        let serve = tokio::spawn(serve_with_state(config, state, control));
        assert!(handle.ready().await);

        // Create the project database, then hold its write lock from outside.
        request_within(
            &socket,
            "POST",
            "/v1/generic-events/lookup",
            Some(serde_json::json!({ "schemaName": "example.audit", "key": "drained" })),
            Duration::from_secs(10),
        )
        .await;
        // The lookup's own task has finished; forget its entry.
        while entered.try_recv().is_ok() {}
        let external = hold_write_lock(home.path());

        // The append waits on the lock inside its blocking task. Its client
        // disconnects only once the task has started, so only the in-flight
        // drain can keep serve alive.
        let append = tokio::spawn({
            let socket = socket.clone();
            async move {
                request_within(
                    &socket,
                    "POST",
                    "/v1/generic-events",
                    Some(serde_json::json!({
                        "envelopeVersion": 1,
                        "schemaName": "example.audit",
                        "schemaVersion": 1,
                        "key": "drained",
                        "scopeIds": {},
                        "payload": "eyJrIjoidiJ9"
                    })),
                    Duration::from_secs(30),
                )
                .await
            }
        });
        expect_writer_entry(&mut entered, "the keyed append").await;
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
        let rows: i64 = external
            .store()
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM generic_events WHERE event_key = 'drained'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            rows, 1,
            "the drained keyed task committed before serve returned"
        );
    }

    /// An ordinary write that has entered its database work before shutdown
    /// is asked runs to completion, and serve keeps its socket and PID lock
    /// until it does.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_waits_for_admitted_ordinary_database_work() {
        let home = tempfile::tempdir().unwrap();
        let (hook, mut entered) = writer_entries();
        let state = AppState::new(home.path().to_path_buf()).with_writer_hook(hook);
        let config = test_config(home.path(), Duration::from_secs(3600));
        let socket = config.socket_path.clone();
        let pid_path = config.pid_path.clone();
        let (control, handle) = serve_control();
        let serve = tokio::spawn(serve_with_state(config, state, control));
        assert!(handle.ready().await);

        // Initialize the project DB, then hold an external SQLite write transaction.
        assert_eq!(
            request_within(
                &socket,
                "POST",
                "/v1/retrieve",
                Some(serde_json::json!({ "query": "seed", "scopeIds": {} })),
                Duration::from_secs(10),
            )
            .await,
            axum::http::StatusCode::OK
        );
        while entered.try_recv().is_ok() {}
        let external = hold_write_lock(home.path());

        // Shutdown is asked only once the write has been decoded and admitted
        // onto the writer, inside its blocking task.
        let write = tokio::spawn({
            let socket = socket.clone();
            async move {
                request_within(
                    &socket,
                    "POST",
                    "/v1/observations",
                    Some(serde_json::json!({
                        "kind": "message",
                        "content": "admitted before shutdown",
                        "scopeIds": {}
                    })),
                    Duration::from_secs(30),
                )
                .await
            }
        });
        expect_writer_entry(&mut entered, "the observation write").await;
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
        let status = tokio::time::timeout(Duration::from_secs(5), write)
            .await
            .expect("admitted write must complete once lock is released")
            .unwrap();
        assert_eq!(status, axum::http::StatusCode::CREATED);

        let result = tokio::time::timeout(Duration::from_secs(5), serve)
            .await
            .expect("serve must finish once admitted work completes")
            .unwrap();
        assert!(result.is_ok(), "{result:?}");
        let rows: i64 = external
            .store()
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM observations WHERE content = 'admitted before shutdown'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1, "admitted write committed before serve returned");
    }

    /// The TCP side-channel files go with ownership too: a dropped ownership
    /// with work in flight keeps the lock, port file and token file, and the
    /// last leave removes the files before it releases the lock.
    #[test]
    fn dropped_ownership_keeps_rendezvous_files_and_lock_until_work_drains() {
        let home = tempfile::tempdir().unwrap();
        let pid_path = home.path().join("k.pid");
        let port_path = home.path().join("k.port");
        let token_path = token_path_for(&port_path);
        std::fs::write(&port_path, "1").unwrap();
        std::fs::write(&token_path, "t").unwrap();

        let state = AppState::new(home.path().to_path_buf());
        let activity = Arc::clone(state.activity());
        let mut ownership =
            ServeOwnership::new(acquire_pid_lock(&pid_path).unwrap(), Arc::clone(&activity));
        ownership.remove_on_release(Rendezvous::File(token_path.clone()));
        ownership.remove_on_release(Rendezvous::File(port_path.clone()));

        let work = state::RequestGuard::new(Arc::clone(&activity));
        drop(ownership);
        assert!(matches!(
            acquire_pid_lock(&pid_path),
            Err(ServerError::AlreadyRunning(_))
        ));
        assert!(pid_path.exists() && port_path.exists() && token_path.exists());

        drop(work);
        assert!(!port_path.exists() && !token_path.exists() && !pid_path.exists());
        drop(acquire_pid_lock(&pid_path).expect("released after the drain"));
    }

    /// With nothing in flight (the normal path, after `run_until_drained`)
    /// dropping ownership releases at once.
    #[test]
    fn dropped_ownership_with_nothing_in_flight_releases_at_once() {
        let home = tempfile::tempdir().unwrap();
        let pid_path = home.path().join("k.pid");
        let state = AppState::new(home.path().to_path_buf());
        let ownership = ServeOwnership::new(
            acquire_pid_lock(&pid_path).unwrap(),
            Arc::clone(state.activity()),
        );
        drop(ownership);
        assert!(!pid_path.exists());
        drop(acquire_pid_lock(&pid_path).expect("released at once"));
    }

    /// A cancelled state runs no hourly pass either.
    #[tokio::test]
    async fn cancelled_hourly_pass_closes_nothing() {
        let home = tempfile::tempdir().unwrap();
        let state = AppState::new(home.path().to_path_buf());
        state.service_for(PROJECT).unwrap();
        state.first_pass_finished(PROJECT).await;
        let capsule = seed_abandoned(&state, "s-cancelled");

        state.cancel_recovery();
        state.recover_all_projects().await;
        assert_eq!(status(&state, &capsule), CapsuleStatus::Open);
    }

    /// A first pass and an hourly pass over the same backlog close each
    /// capsule once, with one recovery note each.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overlapping_passes_close_each_capsule_once() {
        let home = tempfile::tempdir().unwrap();
        let ids = seed_before_open(home.path(), 3);
        // The first pass lists every capsule, then is held before closing any.
        let gate = Gate::hold_at(0);
        let state = AppState::new(home.path().to_path_buf()).with_recovery_hook(gate.hook());
        state.service_for(PROJECT).unwrap();
        gate.arrived(1).await;

        // An hourly pass runs to completion meanwhile.
        state.recover_all_projects().await;
        assert_eq!(closed_count(home.path(), &ids), 3);

        // The held first pass re-checks each capsule and writes nothing.
        gate.release();
        state.first_pass_finished(PROJECT).await;

        let svc = kindling_service::KindlingService::open(&kindling_store::project_db_path(
            home.path(),
            PROJECT,
        ))
        .unwrap();
        for id in &ids {
            let capsule = svc.get_capsule(id).unwrap().unwrap();
            assert_eq!(capsule.status, CapsuleStatus::Closed);
            assert_eq!(capsule.observation_ids.len(), 1, "one note on {id}");
        }
        let notes: i64 = svc
            .store()
            .connection()
            .query_row(
                "SELECT count(*) FROM observations
                 WHERE json_extract(provenance, '$.sourceEvent') = 'recovery-close'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(notes, 3);
    }
}

/// KINTEG-016: the instance header is on every response the router writes.
#[cfg(test)]
mod instance_header_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use kindling_types::DAEMON_INSTANCE_HEADER;
    use tower::ServiceExt;

    const ID: &str = "0123456789abcdef0123456789abcdef";
    const PROJECT: &str = "/tmp/kindling-instance-header/project";

    fn request(method: &str, path: &str, project: Option<&str>, body: String) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if let Some(project) = project {
            builder = builder.header(PROJECT_HEADER, project);
        }
        builder.body(Body::from(body)).unwrap()
    }

    async fn send(router: &Router, req: Request<Body>) -> (StatusCode, Option<String>) {
        let response = router.clone().oneshot(req).await.unwrap();
        let instance = response
            .headers()
            .get(DAEMON_INSTANCE_HEADER)
            .map(|value| value.to_str().unwrap().to_string());
        (response.status(), instance)
    }

    #[tokio::test]
    async fn every_response_class_carries_the_instance_header() {
        let home = tempfile::tempdir().unwrap();
        let state = AppState::new(home.path().to_path_buf()).with_instance_id(ID);
        let router = build_router(state.clone(), None);
        let oversized = format!("{{\"payload\":\"{}\"}}", "A".repeat(BODY_LIMIT_PROBE));
        let cases = [
            (
                StatusCode::OK,
                request("GET", "/v1/health", None, String::new()),
            ),
            (
                StatusCode::BAD_REQUEST,
                request("GET", "/v1/capsules/open?sessionId=s", None, String::new()),
            ),
            (
                StatusCode::NOT_FOUND,
                request("GET", "/v1/no-such-route", None, String::new()),
            ),
            (
                StatusCode::METHOD_NOT_ALLOWED,
                request("GET", "/v1/generic-events", Some(PROJECT), String::new()),
            ),
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                request("POST", "/v1/generic-events", Some(PROJECT), oversized),
            ),
        ];
        for (expected, req) in cases {
            let (status, instance) = send(&router, req).await;
            assert_eq!(status, expected);
            assert_eq!(instance.as_deref(), Some(ID), "{expected}");
        }

        // 5xx: the project database cannot be created under a file.
        let file = home.path().join("not-a-directory");
        std::fs::write(&file, b"x").unwrap();
        let broken = build_router(AppState::new(file).with_instance_id(ID), None);
        let (status, instance) = send(
            &broken,
            request(
                "GET",
                "/v1/capsules/open?sessionId=s",
                Some(PROJECT),
                String::new(),
            ),
        )
        .await;
        assert!(status.is_server_error(), "{status}");
        assert_eq!(instance.as_deref(), Some(ID));

        // 401 from the TCP bearer gate.
        let tcp = build_router(state.clone(), Some(Arc::from("secret")));
        let (status, instance) = send(
            &tcp,
            request(
                "GET",
                "/v1/capsules/open?sessionId=s",
                Some(PROJECT),
                String::new(),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(instance.as_deref(), Some(ID));

        // 503 once serve has closed admission during a drain.
        state.activity().close();
        let (status, instance) =
            send(&router, request("GET", "/v1/health", None, String::new())).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(instance.as_deref(), Some(ID));
    }

    /// A daemon without an id (its OS RNG failed) sends no header at all,
    /// rather than an empty or derived one.
    #[tokio::test]
    async fn a_daemon_without_an_id_sends_no_instance_header() {
        let home = tempfile::tempdir().unwrap();
        let state = AppState::new(home.path().to_path_buf()).set_instance_id(None);
        let router = build_router(state, None);
        let (status, instance) =
            send(&router, request("GET", "/v1/health", None, String::new())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(instance, None);
    }

    #[test]
    fn a_minted_id_is_32_lowercase_hex_characters_and_never_repeats() {
        let first = mint_instance_id().unwrap();
        assert_eq!(first.len(), 32);
        assert!(first
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert_ne!(first, mint_instance_id().unwrap());
    }

    /// Larger than the generic-event body limit.
    const BODY_LIMIT_PROBE: usize = 512 * 1024;

    #[tokio::test(start_paused = true)]
    async fn stalled_body_times_out_with_408_and_releases_activity_while_admitted_db_work_runs_past_decode_bound(
    ) {
        use std::sync::mpsc;

        let home = tempfile::tempdir().unwrap();
        let (entered_tx, mut entered_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = std::sync::Mutex::new(release_rx);
        let state = AppState::new(home.path().to_path_buf())
            .with_instance_id(ID)
            .with_read_hook(Arc::new(move || {
                let _ = entered_tx.send(());
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(30));
            }));
        let router = build_router(state.clone(), None);

        // 1. A stalled body stream times out after REQUEST_DECODE_TIMEOUT with
        //    408 + Connection: close + X-Kindling-Instance, and drops in_flight.
        let stalled = Request::builder()
            .method("POST")
            .uri("/v1/observations")
            .header(PROJECT_HEADER, PROJECT)
            .header("content-type", "application/json")
            .body(Body::new(PendingBodyStream))
            .unwrap();
        let stalled_task = tokio::spawn({
            let router = router.clone();
            async move { router.oneshot(stalled).await.unwrap() }
        });
        tokio::task::yield_now().await;
        assert_eq!(state.activity().in_flight(), 1);

        tokio::time::advance(REQUEST_DECODE_TIMEOUT + Duration::from_millis(1)).await;
        let response = stalled_task.await.unwrap();
        assert_eq!(response.status(), StatusCode::REQUEST_TIMEOUT);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::CONNECTION)
                .and_then(|v| v.to_str().ok()),
            Some("close")
        );
        assert_eq!(
            response
                .headers()
                .get(DAEMON_INSTANCE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some(ID)
        );
        assert_eq!(state.activity().in_flight(), 0);

        // 2. A fully decoded request that has entered database work stays
        //    protected past REQUEST_DECODE_TIMEOUT and across activity.close().
        let retrieve = request(
            "POST",
            "/v1/retrieve",
            Some(PROJECT),
            r#"{"query":"alpha","scopeIds":{}}"#.to_string(),
        );
        let db_task = tokio::spawn({
            let router = router.clone();
            async move { router.oneshot(retrieve).await.unwrap() }
        });
        entered_rx.recv().await.unwrap();
        assert!(
            state.activity().in_flight() >= 1,
            "admitted DB work must hold activity"
        );

        // Advance well past REQUEST_DECODE_TIMEOUT and close admission (as
        // run_until_drained does after CONNECTION_DRAIN): the admitted DB
        // operation must NOT be cancelled or timed out.
        tokio::time::advance(REQUEST_DECODE_TIMEOUT * 3).await;
        state.activity().close();
        tokio::task::yield_now().await;
        assert!(
            !db_task.is_finished(),
            "already-admitted database work must continue past decode timeout and close()"
        );

        let drained = tokio::spawn({
            let activity = Arc::clone(state.activity());
            async move { activity.drained().await }
        });
        tokio::task::yield_now().await;
        assert!(
            !drained.is_finished(),
            "drained() must wait for already-admitted database work"
        );

        release_tx.send(()).unwrap();
        let db_response = db_task.await.unwrap();
        assert_eq!(db_response.status(), StatusCode::OK);
        drained.await.unwrap();
        assert_eq!(state.activity().in_flight(), 0);
    }

    struct PendingBodyStream;

    impl axum::body::HttpBody for PendingBodyStream {
        type Data = axum::body::Bytes;
        type Error = std::io::Error;

        fn poll_frame(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
            std::task::Poll::Pending
        }
    }
}
