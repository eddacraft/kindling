//! kindling-runtime — the anvil-first integration facade.
//!
//! One Cargo dependency that bundles daemon startup, client wiring, and durable
//! emit for Rust downstreams (chiefly **anvil**) that want **one binary** and
//! **daemon semantics** without a separate `kindling` install.
//!
//! The runtime composes the existing crates — it does not fork their wire
//! shapes:
//!
//! - [`kindling-client`](kindling_client) for the HTTP-over-UDS surface
//!   (re-exported as [`Client`]).
//! - the opt-in `spool` layer for durable emit (re-exported as
//!   [`SpooledClient`]).
//! - [`kindling-server`](kindling_server) started in-process on a tokio task
//!   (the `embedded-daemon` feature).
//! - [`kindling-types`](kindling_types) re-exported as [`types`] (and the
//!   common shapes at the crate root) so consumers need no separate dep.
//!
//! kindling stays **mechanism, not policy**: the runtime owns process lifecycle
//! and client wiring; it does not encode anvil governance.
//!
//! # Quickstart
//!
//! ```no_run
//! # #[cfg(all(feature = "embedded-daemon", feature = "spool"))]
//! # async fn run() -> Result<(), kindling_runtime::RuntimeError> {
//! use kindling_runtime::{Runtime, RuntimeConfig};
//! use kindling_runtime::types::{ObservationInput, ObservationKind, ScopeIds};
//!
//! // Embedded daemon (default), durable spooled emit, default ~/.kindling home.
//! let runtime = Runtime::start(RuntimeConfig::embedded("/path/to/my/project")).await?;
//!
//! // Durable append: reaches the daemon, or buffers to the spool on outage.
//! let input = ObservationInput {
//!     id: None,
//!     kind: ObservationKind::Message,
//!     content: "gate evaluated: pass".to_string(),
//!     provenance: None,
//!     ts: None,
//!     scope_ids: ScopeIds::default(),
//!     redacted: None,
//! };
//! runtime
//!     .spooled_client()
//!     .append_observation(input, None, None)
//!     .await
//!     .expect("durable append");
//!
//! runtime.shutdown().await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Attach-or-start
//!
//! [`Runtime::start`] never *pre-emptively* starts a daemon. It builds a client
//! for the configured socket; the client only spawns when the socket does not
//! answer. So if a daemon (the CLI, a Claude Code hook, or another runtime) is
//! already listening on the same socket, the runtime **attaches** to it and the
//! embedded spawner is not invoked.
//!
//! This "attach, don't spawn" guarantee holds for the **sequential** case: a
//! daemon that is already bound when [`start`](Runtime::start) runs is attached
//! to. It is *not* a cross-process lock. If two cold-starts race on the same
//! socket (neither daemon bound yet), both embedded spawners can briefly fire;
//! the second `serve` then fails to bind the already-taken socket and its task
//! exits cleanly, leaving exactly one daemon. For v1 anvil (a single binary
//! owning its socket) this window does not arise, so the runtime deliberately
//! ships no socket lock — see the design spec's "socket lock file" note.

#![forbid(unsafe_code)]

#[cfg(feature = "restricted")]
mod restricted;
#[cfg(feature = "restricted")]
pub use restricted::{RestrictedRuntime, RestrictedScope};

#[cfg(feature = "client")]
mod spawn;

use std::path::PathBuf;

/// Domain types, re-exported so consumers need no separate `kindling-types`
/// dependency.
pub use kindling_types as types;

// The common domain shapes at the crate root for ergonomic access.
pub use kindling_types::{
    Capsule, CapsuleStatus, CapsuleType, CommitFailure, ConflictKind, GenericEvent,
    GenericEventForget, GenericEventLimits, GenericEventLookup, GenericEventReceipt,
    GenericEventScope, Id, Observation, ObservationInput, ObservationKind, Pin, RejectReason,
    RetrieveOptions, RetrieveResult, ScopeIds,
};

#[cfg(feature = "client")]
pub use kindling_client::{
    AppendEventError, Client, ClientConfig, ClientError, DaemonInstance, DaemonObservation,
    ForgetEventError, GenericEventOptions, LookupEventError, Spawner, Transport,
    DEFAULT_REQUEST_TIMEOUT,
};

#[cfg(feature = "spool")]
pub use kindling_client::spool::{AppendOutcome, FlushReport, SpoolError, SpooledClient};

use std::time::Duration;

/// How long [`Runtime::shutdown`] waits for an embedded daemon to stop: the
/// daemon's 5 s connection drain plus room for in-flight keyed work, whose
/// SQLite busy wait is capped at 1 s.
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// Keyed generic-event limits for a daemon the runtime starts.
///
/// They apply only to an embedded daemon this runtime starts, and to every
/// project that daemon serves. A runtime that attaches to a daemon started
/// elsewhere cannot change its limits:
/// [`Runtime::generic_event_support`] reports whether they hold.
///
/// `#[non_exhaustive]`: start from [`Default`] and set the fields.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenericEventSettings {
    /// Cap on live generic-event payload bytes per project. `None` means no
    /// quota.
    pub project_quota_bytes: Option<u64>,
    /// Reject new keyed rows while free disk space is below this many bytes.
    /// `None` keeps the daemon's 64 MiB default; `Some(0)` disables the floor.
    pub low_disk_floor_bytes: Option<u64>,
}

/// How the runtime obtains a running daemon when the socket is not answering.
///
/// Note that *all* strategies attach to an already-running daemon on the
/// configured socket — the variant only decides what happens when a spawn is
/// actually required.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpawnStrategy {
    /// Start an in-process [`kindling-server`](kindling_server) on a tokio task
    /// (requires the `embedded-daemon` feature). The blessed anvil path: one
    /// binary, no `kindling` on `PATH`. This is the default.
    #[default]
    Embedded,
    /// Exec the real `kindling` binary: `$KINDLING_BIN` when set and non-empty,
    /// else `kindling` on `PATH` (requires the `external-spawn` feature). For
    /// hosts that ship the CLI separately.
    External,
    /// Never spawn. Attach to an already-running daemon or fail with
    /// [`ClientError::Unavailable`](kindling_client::ClientError::Unavailable).
    /// For tests and hosts that manage the daemon externally.
    AttachOnly,
}

/// Configuration for a [`Runtime`].
///
/// `#[non_exhaustive]`: build via [`RuntimeConfig::embedded`],
/// [`RuntimeConfig::with_home`], or [`RuntimeConfig::from_default_home`], then
/// mutate the public fields or use the builders (such as
/// `with_request_timeout`, with the `client` feature), so new fields can be
/// added without a breaking change.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RuntimeConfig {
    /// Root of the per-project databases and the daemon's socket/pid/port files
    /// (`~/.kindling` by default). Using the default layout shares the DB with
    /// the `kindling` CLI and Claude Code hooks.
    pub kindling_home: PathBuf,
    /// Project root string, sent as the `X-Kindling-Project` header on every
    /// data endpoint for per-project DB routing.
    pub project_root: String,
    /// Path to the durable-emit spool file. Defaults to `<home>/spool.ndjson`
    /// when `None`. Only meaningful with the `spool` feature.
    pub spool_path: Option<PathBuf>,
    /// How to obtain the daemon. Defaults to [`SpawnStrategy::Embedded`].
    pub spawn: SpawnStrategy,
    /// Keyed generic-event limits for a daemon this runtime starts.
    pub generic_events: GenericEventSettings,
    /// Per-request budget of the runtime's client. Set it with
    /// [`with_request_timeout`](Self::with_request_timeout).
    #[cfg(feature = "client")]
    request_timeout: Duration,
    /// Bound on [`Runtime::shutdown`]'s wait. Set it with
    /// [`with_shutdown_timeout`](Self::with_shutdown_timeout).
    shutdown_timeout: Duration,
}

impl RuntimeConfig {
    /// Build a config rooted at the default kindling home (`~/.kindling`) for
    /// `project_root`, with the default [`SpawnStrategy`].
    ///
    /// Errors only if no home directory can be determined.
    pub fn from_default_home(project_root: impl Into<String>) -> Result<Self, RuntimeError> {
        let kindling_home = default_kindling_home()
            .ok_or_else(|| RuntimeError::Config("could not determine kindling home".into()))?;
        Ok(Self {
            kindling_home,
            project_root: project_root.into(),
            spool_path: None,
            spawn: SpawnStrategy::default(),
            generic_events: GenericEventSettings::default(),
            #[cfg(feature = "client")]
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
        })
    }

    /// Build an embedded-daemon config rooted at the default home for
    /// `project_root` (the common anvil case).
    ///
    /// Infallible: if no home directory can be determined it **silently falls
    /// back** to `.kindling` in the current working directory. Prefer
    /// [`from_default_home`](Self::from_default_home) when you want a missing
    /// home to surface as an error instead of a cwd-relative fallback.
    pub fn embedded(project_root: impl Into<String>) -> Self {
        let kindling_home = default_kindling_home().unwrap_or_else(|| PathBuf::from(".kindling"));
        Self {
            kindling_home,
            project_root: project_root.into(),
            spool_path: None,
            spawn: SpawnStrategy::Embedded,
            generic_events: GenericEventSettings::default(),
            #[cfg(feature = "client")]
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
        }
    }

    /// Build a config rooted at an explicit `kindling_home` (tests / isolated
    /// hosts) with the given [`SpawnStrategy`].
    pub fn with_home(
        kindling_home: impl Into<PathBuf>,
        project_root: impl Into<String>,
        spawn: SpawnStrategy,
    ) -> Self {
        Self {
            kindling_home: kindling_home.into(),
            project_root: project_root.into(),
            spool_path: None,
            spawn,
            generic_events: GenericEventSettings::default(),
            #[cfg(feature = "client")]
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
        }
    }

    /// Set the per-request time budget of the client the runtime builds.
    ///
    /// One budget covers every operation: the start-up `health` probe in
    /// [`Runtime::start`], every call through [`Runtime::client`], and every
    /// delivery and flush through [`Runtime::spooled_client`]. The default is
    /// [`DEFAULT_REQUEST_TIMEOUT`] (30 s). It bounds the HTTP exchange once a
    /// connection is accepted; reaching or spawning the daemon has its own 5 s
    /// connect budget, so the worst case per call is up to 5 s plus this value.
    /// A very small budget makes every call fail, including the start probe.
    ///
    /// Trade-offs of a short budget:
    ///
    /// - **More spooled appends.** A timed-out append through the spooled
    ///   client counts as a connectivity failure and is written to the spool
    ///   for later replay, so a short budget means more spooled entries.
    /// - **A write can commit after the client gave up.** Under SQLite lock
    ///   contention the daemon waits up to its 5 s busy timeout, so a write can
    ///   still commit after a shorter client budget expired. Replay is deduped
    ///   by observation id, so the spooled copy does not duplicate it; a
    ///   timed-out write through the plain [`Runtime::client`] returns an error
    ///   although it may have been stored.
    ///
    /// ```
    /// use std::time::Duration;
    /// use kindling_runtime::RuntimeConfig;
    ///
    /// let config = RuntimeConfig::embedded("/path/to/project")
    ///     .with_request_timeout(Duration::from_secs(3));
    /// assert_eq!(config.request_timeout(), Duration::from_secs(3));
    /// ```
    #[cfg(feature = "client")]
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// The per-request timeout the runtime's client will use (see
    /// [`with_request_timeout`](Self::with_request_timeout)). Defaults to
    /// [`DEFAULT_REQUEST_TIMEOUT`] (30 s).
    #[cfg(feature = "client")]
    pub fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    /// Set how long [`Runtime::shutdown`] waits for an embedded daemon to stop
    /// before it aborts the daemon and returns
    /// [`RuntimeError::ShutdownTimedOut`]. The default is
    /// [`DEFAULT_SHUTDOWN_TIMEOUT`] (10 s).
    pub fn with_shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.shutdown_timeout = timeout;
        self
    }

    /// The bound on [`Runtime::shutdown`]'s wait (see
    /// [`with_shutdown_timeout`](Self::with_shutdown_timeout)).
    pub fn shutdown_timeout(&self) -> Duration {
        self.shutdown_timeout
    }

    /// The effective spool path: the configured one, or `<home>/spool.ndjson`.
    pub fn effective_spool_path(&self) -> PathBuf {
        self.spool_path
            .clone()
            .unwrap_or_else(|| self.kindling_home.join("spool.ndjson"))
    }

    #[cfg(feature = "client")]
    fn socket_path(&self) -> PathBuf {
        self.kindling_home.join("kindling.sock")
    }

    #[cfg(feature = "client")]
    fn port_path(&self) -> PathBuf {
        self.kindling_home.join("kindling.port")
    }
}

/// Errors from [`Runtime`] operations.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RuntimeError {
    /// Invalid or unresolvable configuration (e.g. no home directory).
    #[error("runtime config error: {0}")]
    Config(String),

    /// The requested [`SpawnStrategy`] needs a feature that was not compiled in.
    #[error("runtime feature error: {0}")]
    Feature(String),

    /// A client-side failure surfaced while wiring or probing the daemon.
    #[cfg(feature = "client")]
    #[error(transparent)]
    Client(#[from] kindling_client::ClientError),

    /// The embedded daemon did not stop within the shutdown bound, so the
    /// runtime aborted it. Keyed work it had accepted may still be running.
    #[error(
        "the embedded daemon did not stop within {timeout:?}; it was aborted and keyed work may still be running"
    )]
    ShutdownTimedOut {
        /// The bound that expired ([`RuntimeConfig::shutdown_timeout`]).
        timeout: Duration,
    },

    /// The embedded daemon task ended with this error (its
    /// [`source`](std::error::Error::source)), reported by
    /// [`Runtime::shutdown`]. The daemon could not start (socket bind, PID
    /// file, store) or its serve loop failed; it may have stopped before
    /// `shutdown` was called. A daemon that lost the startup race to another
    /// daemon (`AlreadyRunning`) is not reported: the runtime attached to the
    /// other daemon instead.
    #[cfg(feature = "embedded-daemon")]
    #[error("the embedded daemon failed")]
    DaemonFailed(#[source] kindling_server::ServerError),

    /// The embedded daemon task panicked, reported by [`Runtime::shutdown`].
    /// The panic itself has already gone to the panic hook; it is not resumed
    /// in the caller.
    #[cfg(feature = "embedded-daemon")]
    #[error("the embedded daemon panicked: {message}")]
    DaemonPanicked {
        /// The panic message, or a placeholder when the payload is not a
        /// string.
        message: String,
    },
}

/// Whether the daemon supports keyed generic events, from
/// [`Runtime::generic_event_support`].
#[cfg(feature = "client")]
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenericEventSupport {
    /// The daemon advertises `generic-event@1` with these limits.
    Supported {
        /// The limits the daemon advertises.
        limits: GenericEventLimits,
        /// Whether the runtime's [`GenericEventSettings`] hold for the daemon
        /// that answered: the answer came from this runtime's own embedded
        /// daemon instance, or the daemon advertises the requested quota and
        /// no floor was requested (a floor cannot be compared). Recomputed on
        /// every call.
        settings_applied: bool,
    },
    /// The daemon does not advertise `generic-event@1` (0.4.x, or 0.5.x
    /// before the feature is enabled).
    Unsupported {
        /// Why the feature is considered unsupported.
        detail: String,
    },
}

/// The daemon's per-project id for `project_root`: the first 12 hex
/// characters of its SHA-256, byte for byte, as `kindling-store` derives it.
#[cfg(feature = "client")]
fn project_id_for(project_root: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let digest = Sha256::digest(project_root.as_bytes());
    let mut id = String::with_capacity(12);
    for byte in digest.iter().take(6) {
        let _ = write!(id, "{byte:02x}");
    }
    id
}

/// The schema version this runtime expects the daemon to report, taken from the
/// client's compiled-in constant.
#[cfg(feature = "client")]
fn expected_schema_version() -> u32 {
    kindling_client::EXPECTED_SCHEMA_VERSION
}

/// Resolve `~/.kindling` from the environment without depending on
/// `kindling-store` (which pulls rusqlite). Mirrors the client's HOME logic.
fn default_kindling_home() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))?;
    Some(PathBuf::from(home).join(".kindling"))
}

/// A composed kindling integration: a client (and durable-emit spooled client)
/// over a daemon the runtime either started in-process or attached to.
///
/// Owns the embedded server task handle (when [`SpawnStrategy::Embedded`]), so
/// [`shutdown`](Self::shutdown) can stop it.
///
/// Dropping a `Runtime` **without** calling [`shutdown`](Self::shutdown) does
/// not stop an embedded daemon: the `serve` task was spawned onto the tokio
/// runtime and keeps running until the runtime itself shuts down (or the daemon
/// idles out). Call [`shutdown`](Self::shutdown) for deterministic teardown.
#[cfg(feature = "client")]
#[derive(Debug)]
pub struct Runtime {
    client: Client,
    #[cfg(feature = "spool")]
    spooled: SpooledClient,
    /// The strategy this runtime was started with (for diagnostics).
    strategy: SpawnStrategy,
    /// Slot holding the embedded daemon's task handle, if one was started.
    #[cfg(feature = "embedded-daemon")]
    server_handle: spawn::ServerHandleSlot,
    /// Whether the embedded spawner actually ran (false ⇒ attached to a
    /// pre-existing daemon).
    spawn_flag: spawn::SpawnFlag,
    /// The daemon's id for this runtime's project root.
    project_id: String,
    /// The requested settings, compared with the daemon's on every check.
    generic_events: GenericEventSettings,
    /// Limits from the last supported answer, valid only while the client's
    /// daemon generation is the one that answer was recorded at. An
    /// unsupported answer is not cached, so a later daemon that supports the
    /// feature is seen.
    generic_event_limits: std::sync::Mutex<Option<CachedLimits>>,
    /// Support checks made after start, counted for tests.
    #[cfg(test)]
    support_checks: std::sync::atomic::AtomicUsize,
    /// Bound on [`shutdown`](Self::shutdown)'s wait for the embedded daemon.
    #[cfg(feature = "embedded-daemon")]
    shutdown_timeout: Duration,
}

#[cfg(feature = "client")]
impl Runtime {
    /// Start the runtime: build a client for the configured socket and wire the
    /// [`SpawnStrategy`]. Probes the daemon with a `health` call (which triggers
    /// attach-or-spawn) so a started runtime is immediately usable. The
    /// probe's `generic-event@1` answer is kept for the daemon instance that
    /// gave it, so the first keyed write to that daemon needs no extra call.
    ///
    /// If the probe fails or this future is cancelled after the embedded
    /// spawner has run, the spawned task is aborted rather than detached.
    pub async fn start(config: RuntimeConfig) -> Result<Self, RuntimeError> {
        let spawn_flag = spawn::SpawnFlag::new();

        #[cfg(feature = "embedded-daemon")]
        let server_handle = spawn::ServerHandleSlot::new();

        let spawner = build_spawner(&config, spawn_flag.clone(), {
            #[cfg(feature = "embedded-daemon")]
            {
                server_handle.clone()
            }
            #[cfg(not(feature = "embedded-daemon"))]
            {
                ()
            }
        })?;

        let client_config = ClientConfig {
            socket_path: config.socket_path(),
            port_path: config.port_path(),
            project_root: config.project_root.clone(),
            expected_schema_version: expected_schema_version(),
            connect_timeout: Duration::from_secs(5),
            poll_interval: Duration::from_millis(10),
            spawn: spawner,
            transport: Transport::default(),
            spawn_log_path: None,
        };

        let client =
            Client::with_config(client_config).with_request_timeout(config.request_timeout);

        // Probe: this triggers attach-or-spawn. A running daemon answers without
        // the spawner firing; otherwise the strategy decides what happens.
        // AbortOnDrop covers cancellation; the error path joins the aborted
        // task so a failed start does not leave a listener behind.
        #[cfg(feature = "embedded-daemon")]
        let abort_guard = spawn::AbortOnDrop::new(server_handle.clone());
        let probe = match client.generic_event_support_observed().await {
            Ok(probe) => probe,
            Err(e) => {
                #[cfg(feature = "embedded-daemon")]
                {
                    abort_guard.defuse();
                    server_handle.abort_and_join().await;
                }
                return Err(e.into());
            }
        };
        #[cfg(feature = "embedded-daemon")]
        abort_guard.defuse();

        #[cfg(feature = "spool")]
        let spooled = SpooledClient::new(client.clone(), config.effective_spool_path());

        Ok(Self {
            client,
            #[cfg(feature = "spool")]
            spooled,
            strategy: config.spawn,
            #[cfg(feature = "embedded-daemon")]
            server_handle,
            spawn_flag,
            project_id: project_id_for(&config.project_root),
            generic_events: config.generic_events,
            generic_event_limits: std::sync::Mutex::new(CachedLimits::from_answer(
                probe.0.as_ref(),
                &probe.1,
            )),
            #[cfg(test)]
            support_checks: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "embedded-daemon")]
            shutdown_timeout: config.shutdown_timeout,
        })
    }

    /// The daemon's id for this runtime's project root. It is the
    /// `scope.project_id` of every receipt this runtime's writes return.
    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    /// Ask the daemon whether it supports keyed generic events, and whether
    /// this runtime's [`GenericEventSettings`] hold for it.
    pub async fn generic_event_support(&self) -> Result<GenericEventSupport, RuntimeError> {
        let (limits, observation) = self.ask_support().await?;
        let Some(limits) = limits else {
            return Ok(GenericEventSupport::Unsupported {
                detail: "the daemon does not advertise generic-event@1".into(),
            });
        };
        let settings_applied = self.answered_by_own_daemon(&observation)
            || (limits.project_quota_bytes == self.generic_events.project_quota_bytes
                && self.generic_events.low_disk_floor_bytes.is_none());
        Ok(GenericEventSupport::Supported {
            limits,
            settings_applied,
        })
    }

    /// Append a keyed generic event. Same contract as
    /// [`Client::append_generic_event`], after a feature check: the daemon
    /// must support the feature, and an event over its advertised limits is
    /// rejected without being sent. The check reuses the last answer while the
    /// same daemon instance is answering ([`Client::daemon_observation`]), so
    /// steady state costs no extra call; after a different daemon answers, the
    /// next keyed write asks once. A limit cached from an earlier answer never
    /// rejects on its own: the runtime asks the daemon again first. Never
    /// spools.
    #[allow(clippy::result_large_err)] // Same error type as the client method.
    pub async fn append_generic_event(
        &self,
        event: &GenericEvent,
        opts: &GenericEventOptions,
    ) -> Result<GenericEventReceipt, AppendEventError> {
        let refused = self
            .check_limits(|limits| {
                // Same order as the daemon: the envelope, then the payload size.
                if let Some((field, message)) =
                    over_key_limits(limits, &event.schema_name, &event.key)
                {
                    return Some(RejectReason::InvalidEnvelope { field, message });
                }
                let actual = event.payload.len() as u64;
                (actual > limits.max_payload_bytes).then_some(RejectReason::TooLarge {
                    limit: limits.max_payload_bytes,
                    actual,
                })
            })
            .await
            .map_err(|refusal| match refusal {
                WriteRefusal::Unsupported(detail) => AppendEventError::Unsupported { detail },
                WriteRefusal::Unavailable(message) => AppendEventError::Unavailable { message },
            })?;
        if let Some(reason) = refused {
            return Err(AppendEventError::RejectedPayload(reason));
        }
        self.client.append_generic_event(event, opts).await
    }

    /// Look up a keyed generic event. Same contract as
    /// [`Client::lookup_generic_event`]; a daemon without the feature answers
    /// [`LookupEventError::Unsupported`].
    pub async fn lookup_generic_event(
        &self,
        schema_name: &str,
        key: &str,
        opts: &GenericEventOptions,
    ) -> Result<GenericEventLookup, LookupEventError> {
        self.client
            .lookup_generic_event(schema_name, key, opts)
            .await
    }

    /// Forget a keyed generic event. Same contract as
    /// [`Client::forget_generic_event`], after the same feature check as
    /// [`append_generic_event`](Self::append_generic_event).
    pub async fn forget_generic_event(
        &self,
        schema_name: &str,
        key: &str,
        opts: &GenericEventOptions,
    ) -> Result<GenericEventForget, ForgetEventError> {
        let refused = self
            .check_limits(|limits| over_key_limits(limits, schema_name, key))
            .await
            .map_err(|refusal| match refusal {
                WriteRefusal::Unsupported(detail) => ForgetEventError::Unsupported { detail },
                WriteRefusal::Unavailable(message) => ForgetEventError::Unavailable { message },
            })?;
        if let Some((_, message)) = refused {
            return Err(ForgetEventError::InvalidRequest {
                code: "invalid_envelope".into(),
                message,
            });
        }
        self.client
            .forget_generic_event(schema_name, key, opts)
            .await
    }

    /// Check a write against the daemon's limits; `refuse` returns why the
    /// limits forbid it. Cached limits are used when they are still valid
    /// (no other daemon has answered since) and allow the write, so steady
    /// state costs no health call. Otherwise one support check runs; it never
    /// loops. A cached limit never rejects a write on its own: the runtime
    /// asks the daemon again first and rejects only if its current limits
    /// still forbid the write, so a replacement daemon with wider limits is
    /// found.
    async fn check_limits<R>(
        &self,
        refuse: impl Fn(&GenericEventLimits) -> Option<R>,
    ) -> Result<Option<R>, WriteRefusal> {
        if let Some(cached) = self.valid_cached_limits() {
            if refuse(&cached).is_none() {
                return Ok(None);
            }
        }
        let current = self.fetch_limits().await?;
        Ok(refuse(&current))
    }

    /// Ask the daemon for its limits now. A supported answer is cached for the
    /// generation it was recorded at; an unsupported one clears the cache.
    async fn fetch_limits(&self) -> Result<GenericEventLimits, WriteRefusal> {
        let (limits, _) = self
            .ask_support()
            .await
            .map_err(|err| WriteRefusal::Unavailable(err.to_string()))?;
        limits.ok_or_else(|| {
            WriteRefusal::Unsupported("the daemon does not advertise generic-event@1".into())
        })
    }

    /// One support check: the daemon's `generic-event@1` answer and the
    /// observation of the response that carried it, cached for that
    /// response's generation unless another daemon answered while it was in
    /// flight.
    async fn ask_support(
        &self,
    ) -> Result<(Option<GenericEventLimits>, DaemonObservation), ClientError> {
        #[cfg(test)]
        self.support_checks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let before = self.client.daemon_observation().generation;
        let (limits, observation) = self.client.generic_event_support_observed().await?;
        // The check's own response moves the generation by at most one. More
        // means another identity was recorded while it was in flight, so this
        // answer may come from a daemon that has since been replaced: the
        // observations conflict, so invalidate rather than cache it.
        let settled = observation.generation <= before.wrapping_add(1);
        self.cache_answer(limits.as_ref().filter(|_| settled), &observation);
        Ok((limits, observation))
    }

    /// The cached limits, if no response from another daemon (or one that
    /// named none) has been recorded since they were.
    fn valid_cached_limits(&self) -> Option<GenericEventLimits> {
        let current = self.client.daemon_observation().generation;
        let guard = self.generic_event_limits.lock().ok()?;
        guard
            .as_ref()
            .filter(|cached| cached.generation == current)
            .map(|cached| cached.limits.clone())
    }

    /// Cache one support answer for the generation it was recorded at. An
    /// answer older than the cached one is ignored: a delayed response never
    /// replaces a newer daemon's answer. `None` (unsupported, or an answer
    /// that conflicts with another observation) clears the cache.
    fn cache_answer(&self, limits: Option<&GenericEventLimits>, observation: &DaemonObservation) {
        if let Ok(mut guard) = self.generic_event_limits.lock() {
            if guard
                .as_ref()
                .is_some_and(|cached| cached.generation > observation.generation)
            {
                return;
            }
            *guard = CachedLimits::from_answer(limits, observation);
        }
    }

    /// Whether `observation` names this runtime's own embedded daemon
    /// instance. Identity only: it says who answered, not what they answered.
    fn answered_by_own_daemon(&self, observation: &DaemonObservation) -> bool {
        #[cfg(feature = "embedded-daemon")]
        {
            match (&observation.instance, self.server_handle.instance_id()) {
                (Some(answered), Some(own)) => answered.as_str() == own,
                _ => false,
            }
        }
        #[cfg(not(feature = "embedded-daemon"))]
        {
            let _ = observation;
            false
        }
    }

    /// Borrow the underlying daemon client for reads and non-spooled ops
    /// (health, retrieve, capsules, pins, …).
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Borrow the durable-emit spooled client. Append through this for
    /// outage-resilient writes.
    #[cfg(feature = "spool")]
    pub fn spooled_client(&self) -> &SpooledClient {
        &self.spooled
    }

    /// The [`SpawnStrategy`] this runtime was started with.
    pub fn strategy(&self) -> &SpawnStrategy {
        &self.strategy
    }

    /// Whether this runtime started an embedded daemon (`true`) or attached to a
    /// pre-existing one (`false`). Only meaningful for
    /// [`SpawnStrategy::Embedded`].
    pub fn spawned_embedded_daemon(&self) -> bool {
        self.spawn_flag.fired()
    }

    /// Stop the runtime and the embedded daemon, if this runtime started one.
    /// Attached daemons (started elsewhere) are left running.
    ///
    /// With [`SpawnStrategy::Embedded`], the runtime first stops its embedded
    /// spawner, so a clone of [`client`](Self::client) cannot start a daemon
    /// nobody owns. A daemon started by [`SpawnStrategy::External`] is a
    /// separate process: it is not stopped here, and a clone of the client
    /// can still start one. Then the runtime asks its embedded daemon to stop
    /// and waits, up to [`RuntimeConfig::shutdown_timeout`], for it to finish
    /// in-flight requests and keyed database work and release its socket and
    /// lock. If the bound expires, the daemon task is aborted and
    /// [`RuntimeError::ShutdownTimedOut`] is returned: keyed work may still be
    /// running. The bound covers the whole call: past it, `shutdown` does not
    /// wait for the aborted task to unwind. A task busy in synchronous work
    /// stops at its next `.await`, and the daemon releases its socket and
    /// lock once the work it had accepted finishes.
    ///
    /// When the embedded daemon task has ended, `shutdown` reports how: a
    /// task that returned an error gives [`RuntimeError::DaemonFailed`], and
    /// one that panicked gives [`RuntimeError::DaemonPanicked`]. Either way the
    /// daemon has stopped. A daemon that lost the startup race to another
    /// daemon is not an error, because the runtime attached to that daemon
    /// instead.
    ///
    /// Dropping this future before it completes (for example under an outer
    /// timeout) does not cut the embedded daemon short: it has already been
    /// asked to stop and keeps draining until it exits on its own, and the
    /// spawner stays closed, so a clone of the client cannot start another.
    pub async fn shutdown(self) -> Result<(), RuntimeError> {
        #[cfg(feature = "embedded-daemon")]
        {
            use spawn::ShutdownError;
            match self.server_handle.shutdown(self.shutdown_timeout).await {
                Ok(()) => {}
                Err(ShutdownError::Aborted) => {
                    return Err(RuntimeError::ShutdownTimedOut {
                        timeout: self.shutdown_timeout,
                    })
                }
                Err(ShutdownError::Failed(error)) => return Err(RuntimeError::DaemonFailed(error)),
                Err(ShutdownError::Panicked(message)) => {
                    return Err(RuntimeError::DaemonPanicked { message })
                }
            }
        }
        Ok(())
    }
}

/// Limits from a supported answer and the client generation of the response
/// that carried them.
#[cfg(feature = "client")]
#[derive(Debug, Clone)]
struct CachedLimits {
    limits: GenericEventLimits,
    generation: u64,
}

#[cfg(feature = "client")]
impl CachedLimits {
    fn from_answer(
        limits: Option<&GenericEventLimits>,
        observation: &DaemonObservation,
    ) -> Option<Self> {
        limits.map(|limits| Self {
            limits: limits.clone(),
            generation: observation.generation,
        })
    }
}

/// Why a runtime write did not reach the daemon.
#[cfg(feature = "client")]
enum WriteRefusal {
    Unsupported(String),
    Unavailable(String),
}

/// The field and message for a schema name or key over the advertised byte
/// limits, as the daemon would report it (`invalid_envelope`).
#[cfg(feature = "client")]
fn over_key_limits(
    limits: &GenericEventLimits,
    schema_name: &str,
    key: &str,
) -> Option<(String, String)> {
    if schema_name.len() > limits.max_schema_name_bytes as usize {
        return Some((
            "schemaName".into(),
            format!(
                "schemaName is longer than {} bytes",
                limits.max_schema_name_bytes
            ),
        ));
    }
    if key.len() > limits.max_key_bytes as usize {
        return Some((
            "key".into(),
            format!("key is longer than {} bytes", limits.max_key_bytes),
        ));
    }
    None
}

/// Build the [`Spawner`] for `config`'s [`SpawnStrategy`], honouring the
/// compiled feature set.
#[cfg(feature = "client")]
fn build_spawner(
    config: &RuntimeConfig,
    spawn_flag: spawn::SpawnFlag,
    #[cfg(feature = "embedded-daemon")] server_handle: spawn::ServerHandleSlot,
    #[cfg(not(feature = "embedded-daemon"))] _server_handle: (),
) -> Result<Spawner, RuntimeError> {
    match config.spawn {
        SpawnStrategy::Embedded => {
            #[cfg(feature = "embedded-daemon")]
            {
                let server_config = kindling_server::ServerConfig {
                    socket_path: config.socket_path(),
                    kindling_home: config.kindling_home.clone(),
                    pid_path: config.kindling_home.join("kindling.pid"),
                    port_path: config.port_path(),
                    // Long idle timeout: the runtime owns the lifecycle and
                    // stops the daemon on shutdown, so it must not idle out
                    // underneath a live Runtime.
                    idle_timeout: Duration::from_secs(60 * 60),
                    transport: kindling_server::Transport::default(),
                };
                let mut options = kindling_server::ServeOptions::default();
                options.generic_events.project_quota_bytes =
                    config.generic_events.project_quota_bytes;
                options.generic_events.low_disk_floor_bytes =
                    config.generic_events.low_disk_floor_bytes;
                Ok(spawn::embedded_spawner(
                    server_config,
                    options,
                    server_handle,
                    spawn_flag,
                ))
            }
            #[cfg(not(feature = "embedded-daemon"))]
            {
                let _ = spawn_flag;
                Err(RuntimeError::Feature(
                    "SpawnStrategy::Embedded requires the `embedded-daemon` feature".into(),
                ))
            }
        }
        SpawnStrategy::External => {
            #[cfg(feature = "external-spawn")]
            {
                let _ = spawn_flag;
                Ok(Spawner::Command)
            }
            #[cfg(not(feature = "external-spawn"))]
            {
                let _ = spawn_flag;
                Err(RuntimeError::Feature(
                    "SpawnStrategy::External requires the `external-spawn` feature".into(),
                ))
            }
        }
        SpawnStrategy::AttachOnly => Ok(spawn::attach_only_spawner(spawn_flag)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_event_settings_and_the_shutdown_bound_need_no_features() {
        let mut config =
            RuntimeConfig::with_home("/tmp/home", "/tmp/project", SpawnStrategy::AttachOnly)
                .with_shutdown_timeout(Duration::from_secs(2));
        config.generic_events.project_quota_bytes = Some(1);
        config.generic_events.low_disk_floor_bytes = Some(0);
        assert_eq!(config.shutdown_timeout(), Duration::from_secs(2));
        assert_eq!(
            RuntimeConfig::embedded("/tmp/project").shutdown_timeout(),
            DEFAULT_SHUTDOWN_TIMEOUT
        );
        assert_eq!(
            RuntimeConfig::embedded("/tmp/project").generic_events,
            GenericEventSettings::default()
        );
    }

    #[cfg(feature = "client")]
    #[test]
    fn project_id_matches_the_store() {
        for root in ["/tmp/project", "", "C:\\work\\repo", "/home/ü/repo"] {
            assert_eq!(
                project_id_for(root),
                kindling_store::project_id(root),
                "{root:?}"
            );
        }
    }

    /// Surrounding whitespace is preserved byte for byte, matching the store
    /// and daemon routing so distinct project names never share an id.
    #[cfg(feature = "client")]
    #[test]
    fn project_id_preserves_surrounding_whitespace_like_the_store_and_daemon() {
        assert_eq!(
            project_id_for(" /tmp/project \t"),
            kindling_store::project_id(" /tmp/project \t")
        );
        assert_ne!(
            project_id_for(" /tmp/project \t"),
            kindling_store::project_id("/tmp/project")
        );
    }

    /// KINTEG-016: the runtime's own embedded daemon stops and the next
    /// request starts another in the same process. The new instance is
    /// revealed by the first write's own response, the next keyed write
    /// re-checks once, and writes are steady again after that. The new
    /// daemon's answer counts as the runtime's own.
    #[cfg(all(unix, feature = "embedded-daemon"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_embedded_restart_is_rechecked_once_and_is_still_its_own_daemon() {
        use std::sync::atomic::Ordering;

        const PROJECT: &str = "/tmp/kindling-runtime-test/embedded-restart";
        let event = |key: &str| GenericEvent {
            envelope_version: 1,
            schema_name: "example.audit".into(),
            schema_version: 1,
            key: key.into(),
            scope_ids: ScopeIds::default(),
            payload: b"{}".to_vec(),
        };
        let opts = GenericEventOptions::default();
        let home = tempfile::tempdir().unwrap();
        let mut config = RuntimeConfig::with_home(home.path(), PROJECT, SpawnStrategy::Embedded);
        // A floor is never comparable, so only the own-daemon ground applies.
        config.generic_events.project_quota_bytes = Some(1 << 20);
        config.generic_events.low_disk_floor_bytes = Some(0);
        let runtime = Runtime::start(config).await.unwrap();
        let first = runtime.server_handle.instance_id().unwrap();

        runtime
            .append_generic_event(&event("k1"), &opts)
            .await
            .unwrap();
        assert_eq!(runtime.support_checks.load(Ordering::SeqCst), 0);

        runtime.server_handle.stop_for_restart().await;
        for key in ["k2", "k3", "k4"] {
            runtime
                .append_generic_event(&event(key), &opts)
                .await
                .unwrap();
        }
        assert_eq!(
            runtime.support_checks.load(Ordering::SeqCst),
            1,
            "exactly one re-check after the restart"
        );
        let second = runtime.server_handle.instance_id().unwrap();
        assert_ne!(first, second, "a restart is a new instance");

        match runtime.generic_event_support().await.unwrap() {
            GenericEventSupport::Supported {
                settings_applied, ..
            } => assert!(settings_applied, "the restarted daemon is its own"),
            other => panic!("expected Supported, got {other:?}"),
        }
        for key in ["k1", "k2", "k3", "k4"] {
            let found = runtime
                .lookup_generic_event("example.audit", key, &opts)
                .await
                .unwrap();
            assert!(
                matches!(found, GenericEventLookup::Found { .. }),
                "{key}: {found:?}"
            );
        }
        runtime.shutdown().await.unwrap();
    }

    /// GH-513: `Runtime::shutdown` reports how its embedded daemon task
    /// ended. The real daemon is stopped and a task with a known outcome
    /// takes its place in the slot.
    #[cfg(all(unix, feature = "embedded-daemon"))]
    #[tokio::test]
    async fn shutdown_reports_how_the_embedded_daemon_task_ended() {
        async fn shutdown_with(
            name: &str,
            task: spawn::ServerJoinHandle,
        ) -> Result<(), RuntimeError> {
            let home = tempfile::tempdir().unwrap();
            let project = format!("/tmp/kindling-runtime-test/gh-513-{name}");
            let runtime = Runtime::start(RuntimeConfig::with_home(
                home.path(),
                project,
                SpawnStrategy::Embedded,
            ))
            .await
            .unwrap();
            runtime.server_handle.stop_for_restart().await;
            assert!(runtime.server_handle.record(task).is_none());
            runtime.shutdown().await
        }
        fn panicking_serve() -> Result<(), kindling_server::ServerError> {
            panic!("serve task panicked")
        }

        let failed = shutdown_with(
            "failed",
            tokio::spawn(async { Err(kindling_server::ServerError::Pid("lock lost".into())) }),
        )
        .await;
        let failed = failed.expect_err("a failed daemon is reported");
        // The daemon's error is the source, not repeated in the message, so
        // an error-chain reporter prints it once.
        assert_eq!(failed.to_string(), "the embedded daemon failed");
        assert_eq!(
            std::error::Error::source(&failed).map(ToString::to_string),
            Some("pid file error: lock lost".to_owned())
        );
        match failed {
            RuntimeError::DaemonFailed(kindling_server::ServerError::Pid(message)) => {
                assert_eq!(message, "lock lost");
            }
            other => panic!("expected DaemonFailed, got {other:?}"),
        }

        let panicked = shutdown_with("panicked", tokio::spawn(async { panicking_serve() })).await;
        match panicked {
            Err(RuntimeError::DaemonPanicked { message }) => {
                assert_eq!(message, "serve task panicked");
            }
            other => panic!("expected DaemonPanicked, got {other:?}"),
        }

        let lost_race = shutdown_with(
            "lost-race",
            tokio::spawn(async { Err(kindling_server::ServerError::AlreadyRunning(None)) }),
        )
        .await;
        assert!(
            lost_race.is_ok(),
            "a lost lock race is not a failure: {lost_race:?}"
        );
    }

    /// GH-519: a caller that drops `Runtime::shutdown` while the embedded
    /// daemon is still draining (an outer timeout here) must not detach the
    /// daemon. Its task stays in the slot, the slot stays closed, and a later
    /// shutdown on the slot waits for the drain and stops it.
    #[cfg(all(unix, feature = "embedded-daemon"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_shutdown_leaves_the_embedded_daemon_owned() {
        use std::io::Write;

        const PROJECT: &str = "/tmp/kindling-runtime-test/cancelled-shutdown";
        let home = tempfile::tempdir().unwrap();
        let socket = home.path().join("kindling.sock");
        let runtime = Runtime::start(RuntimeConfig::with_home(
            home.path(),
            PROJECT,
            SpawnStrategy::Embedded,
        ))
        .await
        .unwrap();
        let slot = runtime.server_handle.clone();

        // A request whose body never arrives holds the daemon's drain open.
        let mut stalled = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        stalled
            .write_all(
                format!(
                    "POST /v1/generic-events HTTP/1.1\r\nHost: kindling\r\nX-Kindling-Project: {PROJECT}\r\n\
                     Content-Type: application/json\r\nContent-Length: 64\r\n\r\n{{"
                )
                .as_bytes(),
            )
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;

        let outer = tokio::time::timeout(Duration::from_millis(300), runtime.shutdown()).await;
        assert!(
            outer.is_err(),
            "the caller gave up while the daemon drained"
        );

        assert_eq!(
            slot.closed_and_owns_live_daemon(),
            (true, true),
            "the slot stays closed and still owns the draining daemon"
        );

        // Once the stalled request goes away the drain ends; the slot can
        // still wait for the daemon it owns.
        drop(stalled);
        slot.shutdown(Duration::from_secs(10))
            .await
            .expect("the daemon finished draining");
        assert!(slot.take().is_none());
        assert!(!socket.exists(), "the daemon released its socket");
    }
}
