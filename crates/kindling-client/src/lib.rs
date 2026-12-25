//! Rust client for the kindling daemon.
//!
//! A thin, async HTTP/1-over-Unix-domain-socket client for the
//! [`kindling-server`](../kindling_server/index.html) daemon. It speaks the v1
//! wire contract exactly, sending the `X-Kindling-Project` header on every data
//! endpoint, and auto-spawns `kindling serve --daemonize` on first call if the
//! daemon is not running.
//!
//! The method surface mirrors `kindling-service` for ergonomic
//! in-process / via-daemon interchangeability. To stay thin, the crate depends
//! only on [`kindling_types`] for domain shapes — never on `kindling-service`
//! or `kindling-store` (which pull `rusqlite`).
//!
//! # v1 wire contract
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
//! # Schema version
//!
//! [`Client::health`] checks the daemon's reported `schemaVersion` against
//! [`ClientConfig::expected_schema_version`] (default
//! [`EXPECTED_SCHEMA_VERSION`], sourced at compile time from the repo-root
//! `schema/version.json`) and returns [`ClientError::SchemaMismatch`] on
//! disagreement. See [`Spawner`] and the `config` notes for the `cargo publish`
//! copy-step caveat.
//!
//! # Timeouts
//!
//! Every call is bounded in two stages:
//!
//! - [`ClientConfig::connect_timeout`] (default 1 s) covers reaching the daemon,
//!   including an auto-spawn.
//! - The request timeout ([`Client::with_request_timeout`], default
//!   [`DEFAULT_REQUEST_TIMEOUT`], 30 s) covers the HTTP exchange once
//!   connected: sending the request and reading the whole response.
//!
//! So a call returns within `connect_timeout + request_timeout`. A daemon that
//! accepts the connection but never answers yields [`ClientError::Http`], which
//! `SpooledClient` (feature `spool`) treats as a connectivity failure and
//! spools. Hot-path callers should set a tighter budget; the Claude Code hooks
//! use 3 s.
//!
//! A short budget can give up before the daemon finishes. Under SQLite lock
//! contention the daemon may wait up to its 5 s busy timeout, so a 3 s client
//! budget can time out while the write still commits afterwards. Callers that
//! need confirmation that a write landed should use a longer budget or
//! `SpooledClient`, whose replay is deduplicated by id.
//!
//! # Example
//!
//! ```no_run
//! # async fn run() -> Result<(), kindling_client::ClientError> {
//! // Everything you need is re-exported here — no need to depend on
//! // `kindling-types` directly.
//! use kindling_client::{Client, CapsuleType, ScopeIds};
//!
//! let client = Client::new()?;
//! let health = client.health().await?;
//! println!("daemon schema v{}", health.schema_version);
//!
//! let capsule = client
//!     .open_capsule(CapsuleType::Session, "investigate bug", ScopeIds::default(), None)
//!     .await?;
//! # let _ = capsule;
//! # Ok(())
//! # }
//! ```

mod body;
mod config;
mod context;
mod error;
mod generic_event;
mod instance;
mod project;
#[cfg(feature = "spool")]
pub mod spool;
mod transport;

pub use project::resolve_project_root;

pub use body::{CloseCapsuleBody, CreatePinBody};
pub use config::{
    default_port_path, default_socket_path, default_spawn_log_path, is_supported_wire_version,
    ClientConfig, Spawner, Transport, EXPECTED_SCHEMA_VERSION, KNOWN_SCHEMA_REVISION,
    MAX_WIRE_VERSION,
};
pub use context::{PreCompactContextOptions, SessionStartContextOptions};

pub use error::ClientError;
pub use generic_event::{
    AppendEventError, ForgetEventError, GenericEventOptions, LookupEventError,
};
pub use instance::{DaemonInstance, DaemonObservation};
#[cfg(feature = "spool")]
pub use spool::{SpoolConfig, SpoolError, SpoolStatus, SpooledClient};

use std::sync::Arc;
use std::time::Duration;

use hyper::StatusCode;
use serde::de::DeserializeOwned;
use serde::Deserialize;

/// Domain types re-exported from [`kindling_types`] so the daemon client is a
/// self-contained SDK: depend on `kindling-client` alone and reach every type
/// the API sends or returns as `kindling_client::<Type>`. `kindling-types`
/// stays an internal transitive dependency you never have to name.
pub use kindling_types::{
    build_capability, kind_registry, supported_kind_names, CandidateResult, Capability,
    CapabilityFeature, Capsule, CapsuleStatus, CapsuleType, CommitFailure, ConflictKind,
    GenericEvent, GenericEventForget, GenericEventLimits, GenericEventLookup, GenericEventReceipt,
    GenericEventScope, Id, KindRegistryEntry, ListObservationsRequest, ListObservationsResult,
    Observation, ObservationInput, ObservationKind, Pin, PinResult, PinTargetType,
    ProviderSearchOptions, ProviderSearchResult, RedactionEvidence, RejectReason, RetrieveOptions,
    RetrieveProvenance, RetrieveResult, RetrievedEntity, ScopeIds, Summary, Timestamp,
    DAEMON_INSTANCE_HEADER,
};

use body::{
    AppendObservationBody, AppendObservationResponseBody, OpenCapsuleBody, PreCompactContextBody,
    SessionStartContextBody,
};

/// Outcome of [`Client::append_observation`].
///
/// Carries the stored observation plus whether the daemon deduplicated the
/// write. `deduplicated` is `true` when an observation with the same id already
/// existed: `observation` is then the pre-existing stored row (the daemon did
/// not overwrite it or re-run masking), making spool replay exactly-once-ish on
/// id. When `false`, a new row was written and `observation` is it.
/// `redaction` reports the secret masking the daemon applied to this request's
/// incoming content (count + classes, never values), even on a dedup hit. It
/// lets callers prove sensitive data was handled.
#[derive(Debug, Clone, PartialEq)]
pub struct AppendResult {
    /// The stored observation. On a dedup hit this is the pre-existing row.
    pub observation: Observation,
    /// `true` when the id already existed and the daemon ignored the write.
    pub deduplicated: bool,
    /// Redaction evidence for the request's incoming content (KINTEG-006).
    pub redaction: RedactionEvidence,
}

/// Default per-request timeout for [`Client`]: 30 seconds.
///
/// It bounds the HTTP exchange after the connection is made (see
/// [Timeouts](crate#timeouts)). It is a backstop against a stalled daemon, not a
/// latency budget: it is six times the daemon's 5 s SQLite busy timeout, and
/// leaves room for a slow first open of a project database (migrations) or a
/// large retrieval. Callers on a latency-sensitive path should set their own
/// budget with [`Client::with_request_timeout`].
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Header carrying the project root string for per-project DB routing. Mirrors
/// `kindling_server::PROJECT_HEADER`.
pub const PROJECT_HEADER: &str = "x-kindling-project";

/// Result of `GET /v1/health`.
#[derive(Debug, Clone, PartialEq)]
pub struct Health {
    /// Daemon package version (`CARGO_PKG_VERSION` of `kindling-server`).
    pub version: String,
    /// Wire contract version (`wireVersion`) the daemon reports.
    pub schema_version: u32,
    /// Latest additive schema revision (`MAX(schema_migrations.version)`), if reported.
    pub schema_revision: Option<u32>,
    /// Snake-case observation kinds the daemon supports.
    pub supported_kinds: Vec<String>,
    /// Daemon kindling home root (global storage path).
    pub storage_path: String,
    /// Machine-readable kind registry (kinds + required fields).
    pub kind_registry: Vec<KindRegistryEntry>,
    /// Optional capability features advertised by the daemon.
    pub features: Vec<CapabilityFeature>,
    /// Project ids the daemon has touched this session.
    pub projects: Vec<String>,
}

/// Raw `/v1/health` JSON shape.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HealthBody {
    version: String,
    schema_version: u32,
    #[serde(default)]
    schema_revision: Option<u32>,
    supported_kinds: Vec<String>,
    storage_path: String,
    kind_registry: Vec<KindRegistryEntry>,
    #[serde(default, deserialize_with = "deserialize_features")]
    features: Vec<CapabilityFeature>,
    #[serde(default)]
    projects: Vec<String>,
}

/// Retain well-formed feature entries without coupling health to extensions.
fn deserialize_features<'de, D>(deserializer: D) -> Result<Vec<CapabilityFeature>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    let serde_json::Value::Array(features) = value else {
        return Ok(Vec::new());
    };
    Ok(features
        .into_iter()
        .filter_map(|feature| serde_json::from_value(feature).ok())
        .collect())
}

/// Daemon error body shape: `{ "error": "<msg>" }`.
#[derive(Debug, Deserialize)]
struct ErrorBody {
    error: String,
}

/// `/v1/context/*` response shape: `{ "additionalContext": string | null }`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextBody {
    #[serde(default)]
    additional_context: Option<String>,
}

/// A thin async client for the kindling daemon.
///
/// Cheap to clone-by-config; construct once and share a reference. Each call
/// opens a fresh connection (no pooling), so the client itself holds no live
/// socket and is `Send + Sync`. Clones share one record of which daemon
/// instance answered last (see [`daemon_observation`](Self::daemon_observation)).
#[derive(Debug, Clone)]
pub struct Client {
    config: ClientConfig,
    request_timeout: Duration,
    tracker: Arc<instance::DaemonTracker>,
    #[cfg(feature = "local-connector")]
    connector: Option<transport::LocalConnector>,
}

impl Client {
    /// Build a client from the default [`ClientConfig`]: socket at
    /// `~/.kindling/kindling.sock`, project root from the current directory,
    /// the compiled schema version, a 1s connect budget, the real binary
    /// spawner, and the [`DEFAULT_REQUEST_TIMEOUT`].
    pub fn new() -> Result<Self, ClientError> {
        Ok(Self::with_config(ClientConfig::defaults()?))
    }

    /// Build a client from an explicit [`ClientConfig`], with the
    /// [`DEFAULT_REQUEST_TIMEOUT`].
    pub fn with_config(config: ClientConfig) -> Self {
        Self {
            config,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            tracker: Arc::default(),
            #[cfg(feature = "local-connector")]
            connector: None,
        }
    }

    /// Supply an authenticated local stream for each HTTP request.
    ///
    /// This replaces transport discovery and spawning, including on retries.
    /// The connector must authenticate the peer before returning the stream.
    /// A failed connection never falls back to the configured socket or TCP.
    #[cfg(feature = "local-connector")]
    #[must_use]
    pub fn with_local_connector<F, Fut, S>(mut self, connect: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = std::io::Result<S>> + Send + 'static,
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static,
    {
        self.connector = Some(transport::LocalConnector::new(connect));
        self
    }

    /// Set the per-request timeout: the longest one call may spend on the HTTP
    /// exchange after connecting (sending the request and reading the whole
    /// response). Connecting and auto-spawning are bounded separately by
    /// [`ClientConfig::connect_timeout`].
    ///
    /// On expiry the call returns [`ClientError::Http`]. The request may already
    /// have reached the daemon, so a timed-out write can still be applied; an
    /// append retried with the same observation id is deduplicated.
    ///
    /// ```
    /// # fn run() -> Result<(), kindling_client::ClientError> {
    /// use std::time::Duration;
    ///
    /// let client = kindling_client::Client::new()?
    ///     .with_request_timeout(Duration::from_secs(3));
    /// assert_eq!(client.request_timeout(), Duration::from_secs(3));
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// The per-request timeout (see [`with_request_timeout`](Self::with_request_timeout)).
    pub fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    /// The configuration this client was built with.
    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    /// Which daemon instance answered the latest response this client, or any
    /// clone of it, received (KINTEG-016).
    ///
    /// Every response's `X-Kindling-Instance` header is recorded when its head
    /// arrives, even if the body then fails. The generation rises whenever the
    /// instance differs from the previous response's, and whenever a response
    /// names no valid instance, so an unchanged generation means the same
    /// known daemon answered. A request that got no response records nothing.
    /// Identity is not proof of settings or capabilities.
    pub fn daemon_observation(&self) -> DaemonObservation {
        self.tracker.current()
    }

    /// `GET /v1/health` — version, schema version, and touched project ids.
    ///
    /// Verifies the daemon's `schemaVersion` matches
    /// [`ClientConfig::expected_schema_version`]; returns
    /// [`ClientError::SchemaMismatch`] if not (fail loud).
    pub async fn health(&self) -> Result<Health, ClientError> {
        Ok(self.health_observed().await?.0)
    }

    /// [`health`](Self::health) with the observation recorded from that same
    /// response.
    pub(crate) async fn health_observed(&self) -> Result<(Health, DaemonObservation), ClientError> {
        let raw = self
            .send("GET", "/v1/health", /* project */ false, None::<&()>)
            .await?;
        ensure_status(&raw, &[StatusCode::OK])?;
        let body: HealthBody = decode(&raw)?;

        let expected = self.config.expected_schema_version;
        if !is_supported_wire_version(body.schema_version, expected) {
            return Err(ClientError::SchemaMismatch {
                expected,
                actual: body.schema_version,
            });
        }
        let health = Health {
            version: body.version,
            schema_version: body.schema_version,
            schema_revision: body.schema_revision,
            supported_kinds: body.supported_kinds,
            storage_path: body.storage_path,
            kind_registry: body.kind_registry,
            features: body.features,
            projects: body.projects,
        };
        Ok((health, raw.observation))
    }

    /// `POST /v1/capsules` — open a capsule.
    pub async fn open_capsule(
        &self,
        kind: CapsuleType,
        intent: impl Into<String>,
        scope_ids: ScopeIds,
        id: Option<Id>,
    ) -> Result<Capsule, ClientError> {
        let body = OpenCapsuleBody {
            kind,
            intent: intent.into(),
            scope_ids,
            id,
        };
        self.call(
            "POST",
            "/v1/capsules",
            true,
            Some(&body),
            &[StatusCode::CREATED],
        )
        .await
    }

    /// `GET /v1/capsules/open?sessionId=…` — the open session capsule for
    /// `session_id`, or `None` when none is open.
    ///
    /// Each Claude Code hook is a fresh process holding only the session id, so
    /// the SessionEnd hook resolves the capsule it must close through this endpoint
    /// rather than tracking it in-process.
    pub async fn get_open_capsule(&self, session_id: &str) -> Result<Option<Capsule>, ClientError> {
        let path = format!("/v1/capsules/open?sessionId={}", percent_encode(session_id));
        self.call("GET", &path, true, None::<&()>, &[StatusCode::OK])
            .await
    }

    /// `PATCH /v1/capsules/:id/close` — close a capsule.
    pub async fn close_capsule(
        &self,
        capsule_id: &str,
        body: CloseCapsuleBody,
    ) -> Result<Capsule, ClientError> {
        let path = format!("/v1/capsules/{}/close", percent_encode(capsule_id));
        self.call("PATCH", &path, true, Some(&body), &[StatusCode::OK])
            .await
    }

    /// `POST /v1/observations` — append an observation, optionally attaching it
    /// to `capsule_id` and toggling service-side `validate` (default true).
    ///
    /// Returns an [`AppendResult`] carrying the stored observation and the
    /// daemon's `deduplicated` flag. A duplicate id is **not** an error: the
    /// daemon ignores the write and returns the pre-existing row with
    /// `deduplicated: true`, so replaying an already-delivered observation is a
    /// no-op.
    pub async fn append_observation(
        &self,
        input: ObservationInput,
        capsule_id: Option<Id>,
        validate: Option<bool>,
    ) -> Result<AppendResult, ClientError> {
        let body = AppendObservationBody {
            input,
            capsule_id,
            validate,
        };
        let resp: AppendObservationResponseBody = self
            .call(
                "POST",
                "/v1/observations",
                true,
                Some(&body),
                &[StatusCode::CREATED],
            )
            .await?;
        Ok(AppendResult {
            observation: resp.observation,
            deduplicated: resp.deduplicated,
            redaction: resp.redaction,
        })
    }

    /// `POST /v1/retrieve` — deterministic ranked retrieval.
    pub async fn retrieve(&self, options: RetrieveOptions) -> Result<RetrieveResult, ClientError> {
        self.call(
            "POST",
            "/v1/retrieve",
            true,
            Some(&options),
            &[StatusCode::OK],
        )
        .await
    }

    /// `POST /v1/observations/list` — exhaustive, deterministically-paginated
    /// observation list (FTS-independent; kind / scope / half-open time-range
    /// filters with a keyset cursor). Returns one page; pass back
    /// [`ListObservationsResult::next_cursor`] as
    /// [`ListObservationsRequest::cursor`] until it is `None`.
    ///
    /// The cursor has snapshot-keyset semantics: an observation appended during
    /// the traversal is returned only if its `(ts, id)` sorts after the cursor.
    /// One written with an earlier, caller-supplied `ts` is seen by the next
    /// fresh traversal, not by later pages of this one.
    pub async fn list_observations(
        &self,
        request: ListObservationsRequest,
    ) -> Result<ListObservationsResult, ClientError> {
        self.call(
            "POST",
            "/v1/observations/list",
            true,
            Some(&request),
            &[StatusCode::OK],
        )
        .await
    }

    /// `POST /v1/pins` — create a pin.
    pub async fn pin(&self, body: CreatePinBody) -> Result<Pin, ClientError> {
        self.call(
            "POST",
            "/v1/pins",
            true,
            Some(&body),
            &[StatusCode::CREATED],
        )
        .await
    }

    /// `DELETE /v1/pins/:id` — remove a pin.
    pub async fn unpin(&self, pin_id: &str) -> Result<(), ClientError> {
        let path = format!("/v1/pins/{}", percent_encode(pin_id));
        self.call_no_content("DELETE", &path, true, &[StatusCode::NO_CONTENT])
            .await
    }

    /// `POST /v1/observations/:id/forget` — redact an observation (content
    /// replaced with `[redacted]`, `redacted` flag set). Succeeds on `204`.
    ///
    /// A missing id surfaces as [`ClientError::Api`] with status `404` (the
    /// daemon maps the store's `ObservationNotFound`). The `observation_id` must
    /// be exact — prefix resolution is a higher-layer concern.
    pub async fn forget(&self, observation_id: &str) -> Result<(), ClientError> {
        let path = format!("/v1/observations/{}/forget", percent_encode(observation_id));
        self.call_no_content("POST", &path, true, &[StatusCode::NO_CONTENT])
            .await
    }

    /// `POST /v1/context/session-start` — the assembled + formatted SessionStart
    /// injection markdown, or `None` when there is nothing to inject.
    ///
    /// The daemon owns the formatting (recency-ordered observations, pin
    /// previews, and the `toLocaleString`-parity dates). `max_results` caps the
    /// recent-observation count (default 10 when `None`). The project scope is
    /// derived from this client's project root, reproducing the Node hook's
    /// `{ repoId: <project root> }` filter within the project database.
    ///
    /// Equivalent to [`Client::session_start_context_with`] with only
    /// `max_results` set; that method can also replace the scope.
    pub async fn session_start_context(
        &self,
        max_results: Option<u32>,
    ) -> Result<Option<String>, ClientError> {
        let mut options = SessionStartContextOptions::default();
        if let Some(max_results) = max_results {
            options = options.max_results(max_results);
        }
        self.session_start_context_with(&options).await
    }

    /// [`Client::session_start_context`] with options.
    ///
    /// Without a `scope_ids` option the scope is `{ repoId: <project root> }`;
    /// `scope_ids(ScopeIds::default())` reads the whole project database,
    /// whatever `repoId` its rows carry.
    ///
    /// [`SessionStartContextOptions::source`] passes the Claude Code
    /// SessionStart `source`. With `"compact"` or `"resume"` the daemon appends
    /// the latest session summary to the block (`## Session Summary`); any
    /// other value gives the same output as no source. A daemon older than
    /// this client ignores `source` and returns the block without the summary.
    pub async fn session_start_context_with(
        &self,
        options: &SessionStartContextOptions,
    ) -> Result<Option<String>, ClientError> {
        let body = SessionStartContextBody {
            max_results: options.max_results_value(),
            scope_ids: self.scope_or_project(options.scope_ids_value()),
            source: options.source_value().map(str::to_owned),
        };
        let resp: ContextBody = self
            .call(
                "POST",
                "/v1/context/session-start",
                true,
                Some(&body),
                &[StatusCode::OK],
            )
            .await?;
        Ok(resp.additional_context)
    }

    /// `POST /v1/context/pre-compact` — the assembled + formatted PreCompact
    /// injection markdown (pinned items + latest session summary), or `None`
    /// when there is nothing to inject.
    ///
    /// As with [`Self::session_start_context`], the project scope is derived
    /// from this client's project root. [`Self::pre_compact_context_with`] can
    /// replace it.
    pub async fn pre_compact_context(&self) -> Result<Option<String>, ClientError> {
        self.pre_compact_context_with(&PreCompactContextOptions::default())
            .await
    }

    /// [`Self::pre_compact_context`] with [`PreCompactContextOptions`]. Without
    /// a `scope_ids` option the scope is `{ repoId: <project root> }`;
    /// `scope_ids(ScopeIds::default())` reads the whole project database.
    pub async fn pre_compact_context_with(
        &self,
        options: &PreCompactContextOptions,
    ) -> Result<Option<String>, ClientError> {
        let body = PreCompactContextBody {
            scope_ids: self.scope_or_project(options.scope_ids_value()),
        };
        let resp: ContextBody = self
            .call(
                "POST",
                "/v1/context/pre-compact",
                true,
                Some(&body),
                &[StatusCode::OK],
            )
            .await?;
        Ok(resp.additional_context)
    }

    /// `scope`, or else a repo scope built from this client's project root,
    /// mirroring the Node hook's `{ repoId: getProjectRoot(cwd) }`.
    fn scope_or_project(&self, scope: Option<&ScopeIds>) -> ScopeIds {
        match scope {
            Some(scope) => scope.clone(),
            None => ScopeIds {
                repo_id: Some(self.config.project_root.clone()),
                ..Default::default()
            },
        }
    }

    // ---- internal request plumbing ------------------------------------------

    /// Send a request and decode a 2xx JSON body into `T`.
    async fn call<B, T>(
        &self,
        method: &str,
        path: &str,
        project: bool,
        body: Option<&B>,
        expected: &[StatusCode],
    ) -> Result<T, ClientError>
    where
        B: serde::Serialize,
        T: DeserializeOwned,
    {
        let raw = self.send(method, path, project, body).await?;
        ensure_status(&raw, expected)?;
        decode(&raw)
    }

    /// Send a request that returns no body on success.
    async fn call_no_content(
        &self,
        method: &str,
        path: &str,
        project: bool,
        expected: &[StatusCode],
    ) -> Result<(), ClientError> {
        let raw = self.send(method, path, project, None::<&()>).await?;
        ensure_status(&raw, expected)?;
        Ok(())
    }

    /// Serialize the body and dispatch through the transport.
    async fn send<B>(
        &self,
        method: &str,
        path: &str,
        project: bool,
        body: Option<&B>,
    ) -> Result<transport::RawResponse, ClientError>
    where
        B: serde::Serialize,
    {
        let body_str = match body {
            Some(b) => serde_json::to_string(b)
                .map_err(|e| ClientError::Decode(format!("serializing request body: {e}")))?,
            None => String::new(),
        };
        let project_header = if project {
            Some(self.config.project_root.as_str())
        } else {
            None
        };
        transport::request(
            self,
            self.request_timeout,
            transport::OutgoingRequest {
                method,
                path,
                project: project_header,
                body: body_str,
            },
        )
        .await
    }
}

/// Decode a JSON response body into `T`.
fn decode<T: DeserializeOwned>(raw: &transport::RawResponse) -> Result<T, ClientError> {
    serde_json::from_slice(&raw.body)
        .map_err(|e| ClientError::Decode(format!("{e}: body was {:?}", raw.body)))
}

/// Percent-encode a URI component, escaping everything outside the RFC 3986
/// unreserved set (`A-Z a-z 0-9 - . _ ~`). Used for both query values and
/// single path segments so caller-supplied ids cannot change routing or query
/// interpretation. UUIDs pass through unchanged.
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            other => {
                out.push('%');
                out.push(
                    char::from_digit((other >> 4) as u32, 16)
                        .unwrap()
                        .to_ascii_uppercase(),
                );
                out.push(
                    char::from_digit((other & 0xf) as u32, 16)
                        .unwrap()
                        .to_ascii_uppercase(),
                );
            }
        }
    }
    out
}

/// Map a response to an error if its status is not in `expected`, extracting the
/// daemon's `{ "error": "<msg>" }` message when present.
fn ensure_status(raw: &transport::RawResponse, expected: &[StatusCode]) -> Result<(), ClientError> {
    if expected.contains(&raw.status) {
        return Ok(());
    }
    let message = serde_json::from_slice::<ErrorBody>(&raw.body)
        .map(|b| b.error)
        .unwrap_or_else(|_| {
            if raw.body.is_empty() {
                raw.status
                    .canonical_reason()
                    .unwrap_or("unknown error")
                    .to_string()
            } else {
                String::from_utf8_lossy(&raw.body).into_owned()
            }
        });
    Err(ClientError::Api {
        status: raw.status.as_u16(),
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::percent_encode;
    use super::{ensure_status, ClientError, StatusCode};
    use super::{ScopeIds, SessionStartContextBody};
    use crate::instance::DaemonObservation;
    use crate::transport::RawResponse;

    fn api_error(status: StatusCode, body: &'static [u8]) -> (u16, String) {
        let raw = RawResponse {
            status,
            body: body.into(),
            observation: DaemonObservation {
                instance: None,
                generation: 0,
            },
        };
        match ensure_status(&raw, &[StatusCode::OK]) {
            Err(ClientError::Api { status, message }) => (status, message),
            other => panic!("expected ClientError::Api, got {other:?}"),
        }
    }

    /// GH-677: the daemon answers extractor rejections with `{ "error": … }`;
    /// an older daemon answered them in text/plain. Both read as the message.
    #[test]
    fn ensure_status_reads_json_and_text_error_bodies() {
        assert_eq!(
            api_error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                br#"{"error":"Expected request with `Content-Type: application/json`"}"#,
            ),
            (
                415,
                "Expected request with `Content-Type: application/json`".to_string()
            )
        );
        assert_eq!(
            api_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                b"Failed to deserialize the JSON body",
            ),
            (422, "Failed to deserialize the JSON body".to_string())
        );
        assert_eq!(
            api_error(StatusCode::NOT_FOUND, b""),
            (404, "Not Found".to_string())
        );
        let raw = RawResponse {
            status: StatusCode::OK,
            body: b"{}"[..].into(),
            observation: DaemonObservation {
                instance: None,
                generation: 0,
            },
        };
        assert!(ensure_status(&raw, &[StatusCode::OK]).is_ok());
    }

    #[test]
    fn session_start_body_omits_an_unset_source() {
        let scope = ScopeIds {
            repo_id: Some("/r".to_string()),
            ..Default::default()
        };
        let without = SessionStartContextBody {
            max_results: Some(5),
            scope_ids: scope.clone(),
            source: None,
        };
        assert_eq!(
            serde_json::to_string(&without).unwrap(),
            r#"{"maxResults":5,"scopeIds":{"repoId":"/r"}}"#
        );
        let with = SessionStartContextBody {
            source: Some("compact".to_string()),
            ..without
        };
        assert_eq!(
            serde_json::to_string(&with).unwrap(),
            r#"{"maxResults":5,"scopeIds":{"repoId":"/r"},"source":"compact"}"#
        );
    }

    #[test]
    fn percent_encode_leaves_unreserved_and_uuids_unchanged() {
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(percent_encode(uuid), uuid);
        assert_eq!(percent_encode("abcXYZ09-._~"), "abcXYZ09-._~");
        assert_eq!(percent_encode(""), "");
    }

    #[test]
    fn percent_encode_escapes_reserved_path_and_query_characters() {
        // Characters that would change routing (`/`), start a query (`?`),
        // start a fragment (`#`), or break query parsing (`&`, `=`, `+`),
        // plus space and `%` which make the URI ill-formed if left raw.
        assert_eq!(
            percent_encode("a/b?c#d&e=f g%+"),
            "a%2Fb%3Fc%23d%26e%3Df%20g%25%2B"
        );
    }
}
