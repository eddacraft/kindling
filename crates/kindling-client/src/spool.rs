//! A thin, opt-in **durable-emit** layer over [`crate`].
//!
//! [`crate::Client::append_observation`] returns
//! [`ClientError::Unavailable`](crate::ClientError::Unavailable) when
//! the daemon is down. A producer that wants its observations to survive a
//! daemon outage therefore has to reinvent a local fallback (this is exactly
//! why anvil grew a `usage.ndjson`). [`SpooledClient`] centralizes that once.
//!
//! # The contract
//!
//! **The daemon (SQLite) is always the authoritative store. The spool is a
//! transient, append-only write buffer — never a parallel source of truth.**
//!
//! [`SpooledClient::append_observation`] tries the socket; on a connectivity
//! failure it appends the observation to a local NDJSON spool file. The spool
//! is drained into the daemon by [`SpooledClient::flush`] (and opportunistically
//! at the start of the next *successful* `append_observation`). NDJSON exists
//! only as a fallback buffer and a debuggable / importable wire format.
//!
//! # Delivery semantics
//!
//! Delivery is **exactly-once-ish on id**. Before trying or spooling,
//! `append_observation` assigns a stable [`uuid::Uuid`] v4 to the observation
//! when the caller left `input.id` as `None`, so a spooled entry and any later
//! replay carry the *same* id. A crash after the daemon commits but before the
//! spool is rewritten can therefore replay an already-stored observation — but
//! the daemon now **deduplicates** on id: a write whose id already exists is
//! ignored (the stored row is returned untouched, never overwritten or
//! re-masked), surfaced via [`AppendResult::deduplicated`](crate::AppendResult).
//! So a replay is an observable no-op rather than a duplicate row.
//!
//! Dedup only protects the **committed-but-not-yet-drained** window: an id was
//! already assigned, the daemon stored the row, and a crash left a stale spool
//! entry to replay. It does **not** make delivery durable end-to-end. In
//! particular, an observation that is lost *before* its id reaches durable
//! state — e.g. a crash between id assignment and the spool append, or a write
//! the caller never spooled — is simply lost: there is nothing to replay, so
//! nothing to dedup. So this is "at-most-once delivery of each *attempt*, with
//! exactly-once *application* of whatever does reach the daemon", not
//! at-least-once durability. ("-ish" also because the dedup key is the
//! observation id; two genuinely distinct writes that reuse an id would
//! collapse to one.)
//!
//! # Which failures spool vs propagate
//!
//! Only *connectivity* failures buffer to the spool:
//!
//! - [`ClientError::Unavailable`](crate::ClientError::Unavailable) and
//!   [`ClientError::Http`](crate::ClientError::Http) → spool
//!   ([`AppendOutcome::Spooled`]). This includes a daemon that accepts the
//!   connection but does not answer within the client's
//!   [request timeout](crate::Client::with_request_timeout). The daemon may
//!   still have committed that append; its replay carries the same id and is
//!   deduplicated.
//! - [`ClientError::Api`](crate::ClientError::Api),
//!   [`ClientError::SchemaMismatch`](crate::ClientError::SchemaMismatch),
//!   [`ClientError::Decode`](crate::ClientError::Decode),
//!   [`ClientError::Io`](crate::ClientError::Io), and
//!   [`ClientError::InvalidRequest`](crate::ClientError::InvalidRequest) →
//!   propagate ([`SpoolError::Client`]). A rejected or locally invalid
//!   observation must never be spooled or it would loop forever on every flush.
//!
//! # Concurrency
//!
//! A spool file is meant to have **one producer**: one [`SpooledClient`] per
//! spool path, mirroring the daemon's single-writer rule. All read/append/rewrite
//! file ops are serialized by an in-process [`tokio::sync::Mutex`]. There is no
//! cross-process lock yet.
//!
//! Without that lock the file ops are still written so a second writer on the
//! same path loses nothing it appended:
//!
//! - An append is a single `write_all` of the whole line in append mode. If a
//!   crash left a torn last line with no newline, the append starts with one, so
//!   a new entry never merges with the fragment.
//! - [`SpooledClient::flush`] commits by id: after replaying, it re-reads the
//!   spool and removes only the entries it delivered. Anything appended while it
//!   was replaying is kept, in order.
//! - The `.status.json` counters are re-read and merged with this client's
//!   increments before every write, so two clients do not overwrite each other's
//!   counts.
//!
//! Two clients can still replay the same entry twice when they flush at once;
//! the daemon deduplicates it by id.
//!
//! # Corruption
//!
//! A line that does not parse as a [`SpoolEntry`] (a torn write, a truncated
//! file, hand edits) is **skipped** wherever it is, not just at the end. It never
//! makes [`SpooledClient::pending_count`], `append_observation`, `flush` or the
//! status calls fail, and the healthy entries around it still replay. The next
//! rewrite of the spool (a flush, or a retention trim) drops skipped lines, since
//! they cannot be replayed; the count is kept in the `.status.json` sidecar as
//! `malformedDropped`.
//!
//! # Files and permissions
//!
//! The spool's parent directory is created on first use (mode `0700` on unix).
//! The spool, its `.status.json` sidecar and their temp files are created with
//! mode `0600` on unix. A temp file is removed if its write or rename fails.
//!
//! # Retention
//!
//! By default the spool is **unbounded**. A caller that wants a bounded buffer
//! (e.g. one replacing a rolling size/age-capped sidecar) opts into a cap via
//! [`SpoolConfig::with_max_bytes`] / [`SpoolConfig::with_max_age_ms`]. When a cap
//! is set, [`SpooledClient::flush`] trims the **oldest** entries from the
//! retained remainder — age first, then bytes — under the same file lock as the
//! rewrite, so trimming never races a drain. Because only a contiguous oldest
//! prefix is dropped, drain ordering is preserved and an un-drained entry is
//! never dropped while a strictly newer one is kept ahead of it.
//!
//! Trimming is **intentional, bounded retention loss** and is a *different*
//! contract from the delivery semantics above: under an outage that outlasts the
//! cap, the oldest un-drained entries are discarded (exactly what the capped
//! sidecar it replaces did). "Respect at-least-once" here means *do not reorder
//! and do not drop a newer entry while keeping an older one* — not infinite
//! retention. Shed entries are counted in
//! [`SpoolStatus::dropped_count`](crate::SpoolStatus). The append-under-outage
//! path checks the physical byte cap before appending and age retention at most
//! once per second. Byte compaction trims to a 90% low-water mark so writes near
//! the cap remain amortized rather than rewriting the spool for every row; the
//! file can exceed the configured target by at most the newest appended entry.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::{AppendResult, Client, ClientError};
use kindling_types::{Id, ObservationInput};

const PENDING_COUNT_UNKNOWN: usize = usize::MAX;
const CONNECTIVITY_RETRY_BACKOFF_MS: i64 = 1_000;

/// Live + on-disk spool observability snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpoolStatus {
    /// Count of buffered NDJSON entries not yet replayed into the daemon.
    pub pending_count: usize,
    /// Path to the NDJSON spool file this status describes.
    pub spool_path: PathBuf,
    /// Epoch milliseconds of the last successful flush.
    #[serde(default)]
    pub last_flush_time_ms: Option<i64>,
    /// Last connectivity or flush error observed for this spool file.
    #[serde(default)]
    pub last_error: Option<String>,
    /// Cumulative replay attempts (each flush try per spooled entry).
    pub replay_attempts: u64,
    /// Cumulative entries dropped by retention trimming (size/age caps). Always
    /// `0` when no cap is configured.
    #[serde(default)]
    pub dropped_count: u64,
}

/// Flush/error/replay counters for a spool file (in-memory + sidecar).
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpoolRuntime {
    last_flush_time_ms: Option<i64>,
    last_error: Option<String>,
    replay_attempts: u64,
    #[serde(default)]
    dropped_count: u64,
    /// Cumulative malformed lines dropped when the spool was rewritten.
    #[serde(default)]
    malformed_dropped: u64,
    /// Epoch milliseconds of the last age-retention check, so a fresh process
    /// does not re-read the spool on its first outage append.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_retention_check_ms: Option<i64>,
}

/// Counter increments this client has made but not yet written to the sidecar.
#[derive(Debug, Default, Clone, Copy)]
struct RuntimeDelta {
    replay_attempts: u64,
    dropped_count: u64,
    malformed_dropped: u64,
}

impl RuntimeDelta {
    /// `base` plus these increments.
    fn applied_to(self, base: &SpoolRuntime) -> SpoolRuntime {
        let mut merged = base.clone();
        merged.replay_attempts = merged.replay_attempts.saturating_add(self.replay_attempts);
        merged.dropped_count = merged.dropped_count.saturating_add(self.dropped_count);
        merged.malformed_dropped = merged
            .malformed_dropped
            .saturating_add(self.malformed_dropped);
        merged
    }
}

/// In-process view of the sidecar: the last state read from or written to
/// disk, plus the increments not yet written.
#[derive(Debug, Default)]
struct RuntimeState {
    /// Last sidecar state this client read or wrote (no unwritten increments).
    base: SpoolRuntime,
    /// Increments not yet persisted (kept when a sidecar write fails).
    delta: RuntimeDelta,
}

/// Configuration for a [`SpooledClient`].
///
/// `#[non_exhaustive]` so future knobs can be added without breaking callers;
/// construct via [`SpoolConfig::new`] plus the `with_*` builders rather than a
/// struct literal.
///
/// # Retention
///
/// By default the spool is **unbounded** (`max_bytes` and `max_age_ms` are
/// `None`) — existing behaviour, no surprise eviction on upgrade. Opt into a
/// rolling cap with [`with_max_bytes`](Self::with_max_bytes) /
/// [`with_max_age_ms`](Self::with_max_age_ms); see [`SpooledClient::flush`] for
/// the trim semantics. The cap *values* are the caller's policy (e.g. a
/// downstream replacing a 7-day / 64 MiB sidecar wires those numbers here);
/// kindling only provides the mechanism.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SpoolConfig {
    /// Path to the append-only NDJSON spool file. Created on first spool.
    pub spool_path: PathBuf,
    /// Rolling byte cap; `None` = unbounded. When set, [`SpooledClient::flush`]
    /// trims the oldest entries until the retained spool fits (a lone entry
    /// larger than the cap is kept — the cap is a high-water target).
    pub max_bytes: Option<u64>,
    /// Rolling age cap in milliseconds; `None` = unbounded. Entries whose
    /// `spooled_at` is older than `now - max_age_ms` are trimmed from the front.
    pub max_age_ms: Option<i64>,
}

impl SpoolConfig {
    /// Build an unbounded config from a spool path.
    pub fn new(spool_path: impl Into<PathBuf>) -> Self {
        Self {
            spool_path: spool_path.into(),
            max_bytes: None,
            max_age_ms: None,
        }
    }

    /// Set the rolling byte cap (high-water target; oldest entries trimmed first).
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = Some(max_bytes);
        self
    }

    /// Set the rolling age cap in milliseconds (oldest entries trimmed first).
    pub fn with_max_age_ms(mut self, max_age_ms: i64) -> Self {
        self.max_age_ms = Some(max_age_ms);
        self
    }
}

/// A single buffered observation request, one per NDJSON line.
///
/// Field names are camelCase to match the wire shapes of the wrapped
/// `append_observation` arguments, so a spool file doubles as a debuggable /
/// importable record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpoolEntry {
    /// The observation input (its `id` is always populated by the time it is
    /// spooled, so replay is idempotent on id).
    pub input: ObservationInput,
    /// Optional capsule to attach the observation to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capsule_id: Option<Id>,
    /// Optional service-side validation toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validate: Option<bool>,
    /// Epoch milliseconds when this entry was written to the spool. Used as the
    /// basis for the age retention cap — distinct from `input.ts` (the
    /// *observation* time, which can be far in the past for historical replays).
    /// Legacy entries written before this field existed deserialize to `None`
    /// and are byte-trimmable but never age-trimmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spooled_at: Option<i64>,
}

/// Outcome of [`SpooledClient::append_observation`].
#[derive(Debug)]
pub enum AppendOutcome {
    /// Reached the daemon; carries the [`AppendResult`] (stored observation +
    /// the daemon's `deduplicated` marker). `deduplicated` is `true` when this
    /// id was already stored (e.g. a replay of an entry the daemon had already
    /// committed before a crash) — the stored row is returned unchanged.
    ///
    /// The result is boxed so the enum stays small (the `Spooled` variant
    /// carries no data).
    Delivered(Box<AppendResult>),
    /// Daemon unreachable — the request was buffered to the spool.
    Spooled,
}

/// Result of [`SpooledClient::flush`].
#[derive(Debug, PartialEq, Eq)]
pub struct FlushReport {
    /// Number of spooled entries successfully replayed into the daemon.
    pub replayed: usize,
    /// Number of entries still buffered (kept) after the flush stopped.
    pub remaining: usize,
}

/// Errors from [`SpooledClient`] operations.
///
/// Note that a daemon *outage* is **not** an error from
/// [`SpooledClient::append_observation`] — it returns [`AppendOutcome::Spooled`].
/// [`SpoolError::Client`] only carries the *propagated* client errors (the
/// daemon responded and rejected the request).
#[derive(Debug, thiserror::Error)]
pub enum SpoolError {
    /// A spool-file I/O failure (open, read, append, temp-write, rename).
    #[error("spool io error: {0}")]
    Io(#[from] std::io::Error),

    /// A spool entry could not be (de)serialized.
    #[error("spool serde error: {0}")]
    Serde(#[from] serde_json::Error),

    /// A non-connectivity client error that must not be spooled (`Api`,
    /// `SchemaMismatch`, `Decode`, `Io`, `InvalidRequest`).
    #[error("client error: {0}")]
    Client(#[from] ClientError),
}

/// A durable-emit wrapper around a [`crate::Client`].
///
/// Holds the client, the spool path, and an in-process [`Mutex`] that serializes
/// every spool-file operation (single-producer-per-spool-file).
#[derive(Debug)]
pub struct SpooledClient {
    client: Client,
    spool_path: PathBuf,
    /// Rolling byte cap; `None` = unbounded. See [`SpoolConfig::max_bytes`].
    max_bytes: Option<u64>,
    /// Rolling age cap (ms); `None` = unbounded. See [`SpoolConfig::max_age_ms`].
    max_age_ms: Option<i64>,
    /// Serializes read/append/rewrite of the spool file. The mutex guards the
    /// *file*, not the client (the client is internally `Send + Sync`).
    file_lock: Mutex<()>,
    /// Sidecar state as last read or written, plus unwritten increments.
    runtime: Mutex<RuntimeState>,
    /// Live count under the single-producer contract. A sentinel preserves
    /// construction's infallible API when the existing spool cannot be read.
    pending_count: AtomicUsize,
    /// Wall-clock deadline before opportunistic appends probe recovery again.
    /// Explicit [`flush`](Self::flush) calls always probe immediately.
    retry_after_ms: AtomicI64,
    /// Last time the outage fast path checked age-based retention.
    last_retention_check_ms: AtomicI64,
}

impl SpooledClient {
    /// Build an **unbounded** durable-emit client over `client`, buffering to
    /// `spool_path`. Use [`with_config`](Self::with_config) to opt into a
    /// retention cap.
    pub fn new(client: Client, spool_path: PathBuf) -> Self {
        Self::with_config(client, SpoolConfig::new(spool_path))
    }

    /// Build from a [`SpoolConfig`], carrying its retention caps.
    pub fn with_config(client: Client, config: SpoolConfig) -> Self {
        let runtime = load_runtime_sidecar(&config.spool_path);
        let pending_count = initial_pending_count(&config.spool_path);
        // A persisted time in the future (clock stepped back, edited sidecar)
        // would suppress the age check until the clock caught up: ignore it.
        let last_retention_check_ms = runtime
            .last_retention_check_ms
            .filter(|&t| t <= now_ms())
            .unwrap_or(0);
        Self {
            client,
            spool_path: config.spool_path,
            max_bytes: config.max_bytes,
            max_age_ms: config.max_age_ms,
            file_lock: Mutex::new(()),
            runtime: Mutex::new(RuntimeState {
                base: runtime,
                delta: RuntimeDelta::default(),
            }),
            pending_count: AtomicUsize::new(pending_count),
            retry_after_ms: AtomicI64::new(0),
            last_retention_check_ms: AtomicI64::new(last_retention_check_ms),
        }
    }

    /// Borrow the underlying client for reads / non-spooled ops (retrieve,
    /// health, pin, capsules, …). Only `append_observation` is durability-wrapped.
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Append an observation durably.
    ///
    /// Assigns a stable v4 id when `input.id` is `None` (so a spooled entry and
    /// any replay share one id — see the crate-level *Delivery semantics*).
    /// Then:
    ///
    /// 1. If the spool already has buffered entries, opportunistically
    ///    [`flush`](Self::flush) them **first** so the daemon observes them in
    ///    append order ahead of this new one.
    /// 2. Try the daemon. On success → [`AppendOutcome::Delivered`].
    /// 3. On a *connectivity* failure (`Unavailable` / `Http`) → buffer to the
    ///    spool and return [`AppendOutcome::Spooled`] (never an error).
    /// 4. On any other client error → propagate as [`SpoolError::Client`]; the
    ///    observation is **not** spooled.
    pub async fn append_observation(
        &self,
        mut input: ObservationInput,
        capsule_id: Option<Id>,
        validate: Option<bool>,
    ) -> Result<AppendOutcome, SpoolError> {
        // Stable id BEFORE any try/spool, so replay is idempotent on id.
        if input.id.is_none() {
            input.id = Some(Uuid::new_v4().to_string());
        }

        // Opportunistic drain: if there is a backlog, try to clear it first so
        // ordering is preserved (backlog lands before this new observation).
        // If the drain can't reach the daemon, this new entry will spool behind
        // it below, still in order.
        if self.pending_count()? > 0 {
            if self.connectivity_retry_deferred() {
                self.maintain_retention_if_due().await?;
                return self.spool_observation(input, capsule_id, validate).await;
            }
            match self.client.health().await {
                Ok(_) => {}
                Err(err) if is_connectivity_error(&err) => {
                    self.record_connectivity_error(&err).await;
                    self.maintain_retention_if_due().await?;
                    return self.spool_observation(input, capsule_id, validate).await;
                }
                Err(err) => return Err(SpoolError::Client(err)),
            }
            // Best-effort: a connectivity failure here is fine — we proceed and
            // (most likely) spool the new entry behind the backlog. A
            // *propagating* client error from a backlog entry must surface.
            let report = self.flush().await?;
            if report.remaining > 0 {
                return self.spool_observation(input, capsule_id, validate).await;
            }
        }

        match self
            .client
            .append_observation(input.clone(), capsule_id.clone(), validate)
            .await
        {
            Ok(result) => Ok(AppendOutcome::Delivered(Box::new(result))),
            Err(err) if is_connectivity_error(&err) => {
                self.record_connectivity_error(&err).await;
                self.spool_observation(input, capsule_id, validate).await
            }
            Err(err) => Err(SpoolError::Client(err)),
        }
    }

    /// Drain the spool into the daemon, in order.
    ///
    /// Replays each buffered entry via the client. Stops at the first
    /// *connectivity* failure (`Unavailable` / `Http`), keeping that entry and
    /// the remainder. A non-connectivity client error also stops the drain and
    /// is propagated, but the *un-replayed remainder (including the rejected
    /// entry) is preserved* — data is never silently dropped.
    ///
    /// After replaying, the spool is re-read and only the entries this flush
    /// delivered are removed (matched by observation id). Anything another writer
    /// appended meanwhile is kept, in order. The result is written via
    /// temp-file-then-rename, so a crash mid-flush cannot corrupt the spool.
    /// Malformed lines are skipped during replay and dropped by the rewrite.
    ///
    /// If a retention cap is configured (see [`SpoolConfig`]), the retained
    /// remainder is **trimmed** (oldest first) before the rewrite — see the
    /// crate-level *Retention* docs.
    pub async fn flush(&self) -> Result<FlushReport, SpoolError> {
        let _guard = self.file_lock.lock().await;

        let snapshot = read_spool(&self.spool_path)?;
        if snapshot.entries.is_empty() && snapshot.malformed == 0 {
            self.pending_count.store(0, Ordering::Release);
            return Ok(FlushReport {
                replayed: 0,
                remaining: 0,
            });
        }

        let mut replayed = 0usize;
        let mut replay_attempts = 0u64;
        let mut propagate: Option<ClientError> = None;
        // Entries delivered by this flush, keyed for the commit below.
        let mut delivered: HashMap<String, usize> = HashMap::new();

        for entry in &snapshot.entries {
            replay_attempts = replay_attempts.saturating_add(1);
            match self
                .client
                .append_observation(
                    entry.input.clone(),
                    entry.capsule_id.clone(),
                    entry.validate,
                )
                .await
            {
                Ok(_) => {
                    replayed += 1;
                    *delivered.entry(entry_key(entry)).or_insert(0) += 1;
                }
                Err(err) if is_connectivity_error(&err) => {
                    self.record_connectivity_error(&err).await;
                    break;
                }
                Err(err) => {
                    // Non-connectivity rejection: stop, keep this entry + the
                    // remainder, and propagate after rewriting the spool. The
                    // entry is not marked delivered, so it stays buffered.
                    propagate = Some(err);
                    break;
                }
            }
        }
        if replay_attempts > 0 {
            self.update_runtime(|_, delta| {
                delta.replay_attempts = delta.replay_attempts.saturating_add(replay_attempts);
            })
            .await;
        }

        // Commit by id against a fresh read: remove only what this flush
        // delivered, keeping anything appended since the snapshot verbatim and
        // in order.
        let current = read_spool(&self.spool_path)?;
        let malformed = current.malformed;
        let mut remainder: Vec<SpoolEntry> = current
            .entries
            .into_iter()
            .filter(|entry| match delivered.get_mut(&entry_key(entry)) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    false
                }
                _ => true,
            })
            .collect();

        // Apply the retention cap to the retained remainder, then rewrite.
        // Trimming only the oldest leading prefix keeps the survivors a
        // contiguous, in-order tail — drain always replays front-to-back, so an
        // entry is never dropped while a strictly newer one is kept ahead of it.
        // This is intentional, bounded retention loss under a sustained outage
        // (the oldest un-drained entries are shed once they exceed the cap) —
        // distinct from the "never silently drop on a reachable daemon"
        // guarantee above.
        let dropped = if self.max_bytes.is_some() || self.max_age_ms.is_some() {
            let before = remainder.len();
            remainder = trim_entries(remainder, self.max_bytes, self.max_age_ms, now_ms());
            before - remainder.len()
        } else {
            0
        };
        rewrite_spool(&self.spool_path, &remainder)?;
        self.pending_count.store(remainder.len(), Ordering::Release);

        if dropped > 0 || malformed > 0 {
            self.update_runtime(|_, delta| {
                delta.dropped_count = delta.dropped_count.saturating_add(dropped as u64);
                delta.malformed_dropped = delta.malformed_dropped.saturating_add(malformed as u64);
            })
            .await;
        }

        if let Some(err) = propagate {
            return Err(SpoolError::Client(err));
        }

        // A prefix of successes followed by a connectivity failure is not a
        // successful flush: keep the error and retry deadline so opportunistic
        // appends stay on backoff while undelivered entries remain.
        if replayed > 0 && remainder.is_empty() {
            self.record_successful_flush().await;
        }

        Ok(FlushReport {
            replayed,
            remaining: remainder.len(),
        })
    }

    /// Read-modify-write the `.status.json` sidecar.
    ///
    /// `change` sets fields on the state freshly read from disk and adds
    /// counter increments to this client's unwritten delta. The sidecar is then
    /// written as fresh state + delta, so increments from another client on the
    /// same path are kept rather than overwritten by a stale snapshot. If the
    /// write fails, the delta is kept for the next write.
    async fn update_runtime(&self, change: impl FnOnce(&mut SpoolRuntime, &mut RuntimeDelta)) {
        let mut state = self.runtime.lock().await;
        let mut fresh =
            try_load_runtime_sidecar(&self.spool_path).unwrap_or_else(|| state.base.clone());
        change(&mut fresh, &mut state.delta);
        let merged = state.delta.applied_to(&fresh);
        if persist_runtime_sidecar(&self.spool_path, &merged) {
            state.base = merged;
            state.delta = RuntimeDelta::default();
        } else {
            state.base = fresh;
        }
    }

    /// The sidecar as on disk now, plus this client's unwritten increments.
    async fn current_runtime(&self) -> SpoolRuntime {
        let mut state = self.runtime.lock().await;
        if let Some(fresh) = try_load_runtime_sidecar(&self.spool_path) {
            state.base = fresh;
        }
        state.delta.applied_to(&state.base)
    }

    async fn record_connectivity_error(&self, err: &ClientError) {
        self.retry_after_ms.store(
            now_ms().saturating_add(CONNECTIVITY_RETRY_BACKOFF_MS),
            Ordering::Release,
        );
        let message = err.to_string();
        self.update_runtime(|rt, _| rt.last_error = Some(message))
            .await;
    }

    async fn record_successful_flush(&self) {
        self.retry_after_ms.store(0, Ordering::Release);
        self.update_runtime(|rt, _| {
            rt.last_flush_time_ms = Some(now_ms());
            rt.last_error = None;
        })
        .await;
    }

    /// Count of pending (un-replayed) spool entries. Malformed lines are not
    /// counted and never make this fail.
    pub fn pending_count(&self) -> Result<usize, SpoolError> {
        let cached = self.pending_count.load(Ordering::Acquire);
        if cached != PENDING_COUNT_UNKNOWN {
            return Ok(cached);
        }

        let count = read_spool(&self.spool_path)?.entries.len();
        self.pending_count.store(count, Ordering::Release);
        Ok(count)
    }

    /// Observability snapshot for this client (pending count + live counters).
    ///
    /// Counters are read from the sidecar on disk and merged with this client's
    /// unwritten increments, so they include other clients' work on the same
    /// spool path.
    pub async fn spool_status(&self) -> Result<SpoolStatus, SpoolError> {
        let runtime = self.current_runtime().await;
        Ok(SpoolStatus {
            pending_count: self.pending_count()?,
            spool_path: self.spool_path.clone(),
            last_flush_time_ms: runtime.last_flush_time_ms,
            last_error: runtime.last_error,
            replay_attempts: runtime.replay_attempts,
            dropped_count: runtime.dropped_count,
        })
    }

    /// Passive status from an on-disk spool file and its optional `.status.json`
    /// sidecar (best-effort: a corrupt sidecar is ignored, and malformed spool
    /// lines are not counted).
    pub fn spool_status_from_path(
        spool_path: impl Into<PathBuf>,
    ) -> Result<SpoolStatus, SpoolError> {
        let spool_path = spool_path.into();
        let pending_count = read_spool(&spool_path)?.entries.len();
        let runtime = load_runtime_sidecar(&spool_path);
        Ok(SpoolStatus {
            pending_count,
            spool_path,
            last_flush_time_ms: runtime.last_flush_time_ms,
            last_error: runtime.last_error,
            replay_attempts: runtime.replay_attempts,
            dropped_count: runtime.dropped_count,
        })
    }

    /// Append one entry to the spool file, serialized by the file lock.
    ///
    /// Creates the parent directory (0700) and the file (0600) if missing. The
    /// line is written with a single `write_all` in append mode; if the file
    /// does not end in a newline (a torn write), one is written first so the new
    /// entry starts on its own line.
    async fn append_to_spool(&self, entry: &SpoolEntry) -> Result<(), SpoolError> {
        use std::io::{Read, Seek, SeekFrom, Write};

        let _guard = self.file_lock.lock().await;
        let line = serde_json::to_string(entry)?;
        ensure_parent_dir(&self.spool_path)?;
        let mut file = private_file_options()
            .create(true)
            .append(true)
            .read(true)
            .open(&self.spool_path)?;

        let mut buf = Vec::with_capacity(line.len() + 2);
        if file.metadata()?.len() > 0 {
            let mut last = [0u8; 1];
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                buf.push(b'\n');
            }
        }
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\n');
        file.write_all(&buf)?;
        file.flush()?;
        // Leave the "unknown" sentinel alone (a re-read resolves it); wrapping
        // it to 0 would hide the backlog. Appends and flushes update a known
        // count only under the file lock, so a load + store cannot race.
        let pending = self.pending_count.load(Ordering::Acquire);
        if pending != PENDING_COUNT_UNKNOWN {
            self.pending_count.store(pending + 1, Ordering::Release);
        }
        Ok(())
    }

    async fn spool_observation(
        &self,
        input: ObservationInput,
        capsule_id: Option<Id>,
        validate: Option<bool>,
    ) -> Result<AppendOutcome, SpoolError> {
        let entry = SpoolEntry {
            input,
            capsule_id,
            validate,
            spooled_at: Some(now_ms()),
        };
        self.append_to_spool(&entry).await?;
        Ok(AppendOutcome::Spooled)
    }

    fn connectivity_retry_deferred(&self) -> bool {
        now_ms() < self.retry_after_ms.load(Ordering::Acquire)
    }

    fn retention_maintenance_due(&self, now: i64) -> Result<bool, SpoolError> {
        if let Some(max_bytes) = self.max_bytes {
            match std::fs::metadata(&self.spool_path) {
                Ok(metadata) if metadata.len() > max_bytes => return Ok(true),
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(SpoolError::Io(err)),
            }
        }
        if let Some(max_age_ms) = self.max_age_ms {
            let interval = max_age_ms.clamp(1, 1_000);
            let last = self.last_retention_check_ms.load(Ordering::Acquire);
            return Ok(now.saturating_sub(last) >= interval);
        }
        Ok(false)
    }

    async fn maintain_retention_if_due(&self) -> Result<(), SpoolError> {
        let now = now_ms();
        if !self.retention_maintenance_due(now)? {
            return Ok(());
        }

        let _guard = self.file_lock.lock().await;
        let SpoolRead { entries, malformed } = read_spool(&self.spool_path)?;
        let current_bytes: u64 = entries.iter().map(entry_size).sum();
        let byte_target = self.max_bytes.map(|max_bytes| {
            if current_bytes > max_bytes {
                max_bytes.saturating_mul(9) / 10
            } else {
                max_bytes
            }
        });
        let before = entries.len();
        let remainder = trim_entries(entries, byte_target, self.max_age_ms, now);
        let dropped = before - remainder.len();
        // A rewrite also drops any malformed lines; count them only then.
        let malformed_dropped = if dropped > 0 { malformed } else { 0 };
        if dropped > 0 {
            rewrite_spool(&self.spool_path, &remainder)?;
            self.pending_count.store(remainder.len(), Ordering::Release);
        }
        self.last_retention_check_ms.store(now, Ordering::Release);
        self.update_runtime(|rt, delta| {
            delta.dropped_count = delta.dropped_count.saturating_add(dropped as u64);
            delta.malformed_dropped = delta
                .malformed_dropped
                .saturating_add(malformed_dropped as u64);
            rt.last_retention_check_ms = Some(now);
        })
        .await;
        Ok(())
    }
}

fn initial_pending_count(spool_path: &Path) -> usize {
    read_spool(spool_path)
        .map(|read| read.entries.len())
        .unwrap_or(PENDING_COUNT_UNKNOWN)
}

/// Sidecar path for flush/error/replay metadata: `{spool_path}.status.json`.
fn status_sidecar_path(spool_path: &Path) -> PathBuf {
    let name = format!(
        "{}.status.json",
        spool_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "spool".to_string())
    );
    match spool_path.parent() {
        Some(dir) => dir.join(name),
        None => PathBuf::from(name),
    }
}

/// Load sidecar metadata, or `None` if it is missing, unreadable or corrupt.
fn try_load_runtime_sidecar(spool_path: &Path) -> Option<SpoolRuntime> {
    let contents = std::fs::read_to_string(status_sidecar_path(spool_path)).ok()?;
    serde_json::from_str(&contents).ok()
}

/// Load sidecar metadata. Best-effort: any I/O or parse failure yields defaults.
fn load_runtime_sidecar(spool_path: &Path) -> SpoolRuntime {
    try_load_runtime_sidecar(spool_path).unwrap_or_default()
}

/// Persist sidecar metadata, returning whether it was written. Best-effort:
/// callers never fail on an error, so observability never masks spool delivery
/// or flush progress.
fn persist_runtime_sidecar(spool_path: &Path, runtime: &SpoolRuntime) -> bool {
    (|| -> Result<(), SpoolError> {
        let line = serde_json::to_string(runtime)?;
        ensure_parent_dir(spool_path)?;
        replace_file(
            &status_sidecar_path(spool_path),
            format!("{line}\n").as_bytes(),
        )
    })()
    .is_ok()
}

/// Create `path`'s parent directory if missing, private to the user (0700 on
/// unix) at every level it creates.
fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    if dir.as_os_str().is_empty() || dir.is_dir() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// `OpenOptions` that create files readable only by the user (0600 on unix).
fn private_file_options() -> std::fs::OpenOptions {
    #[allow(unused_mut)]
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Atomically replace `path` with `bytes` via a private temp sibling + rename.
/// The temp file is removed if the write or rename fails.
fn replace_file(path: &Path, bytes: &[u8]) -> Result<(), SpoolError> {
    use std::io::Write;

    let tmp = temp_sibling(path);
    let result = (|| -> std::io::Result<()> {
        let mut file = private_file_options()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.flush()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(SpoolError::Io)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Connectivity failures buffer to the spool; everything else propagates.
fn is_connectivity_error(err: &ClientError) -> bool {
    matches!(err, ClientError::Unavailable(_) | ClientError::Http(_))
}

/// Serialized on-disk size of one entry: its NDJSON line plus the newline.
/// Matches exactly what [`rewrite_spool`] writes, so the byte cap is measured
/// against real file bytes. A non-serializable entry counts as 0 (it cannot
/// occur for a valid entry that round-tripped through `read_spool`).
fn entry_size(entry: &SpoolEntry) -> u64 {
    serde_json::to_string(entry)
        .map(|s| s.len() as u64 + 1)
        .unwrap_or(0)
}

/// Apply the retention caps by dropping the **oldest leading prefix** only.
///
/// Age first, then bytes. Both drop strictly from the front, so the result is
/// always a contiguous, in-order *suffix* of the input — which is exactly what
/// preserves drain ordering and the "never drop an un-drained entry ahead of a
/// kept newer one" invariant.
///
/// - **Age:** drop a leading run whose `spooled_at` is `< now - max_age_ms`.
///   Stop at the first entry that is not age-expired *or* has no `spooled_at`
///   stamp (legacy entries are never age-trimmed).
/// - **Bytes:** if the serialized remainder still exceeds `max_bytes`, keep
///   dropping from the front until it fits — but always keep at least one entry.
///   A lone entry larger than `max_bytes` is therefore retained: the byte cap is
///   a high-water target, not a hard ceiling, and a single un-delivered record
///   is never dropped purely for size (it will still age out).
fn trim_entries(
    mut entries: Vec<SpoolEntry>,
    max_bytes: Option<u64>,
    max_age_ms: Option<i64>,
    now: i64,
) -> Vec<SpoolEntry> {
    // Age: count the leading expired prefix, then drain it in one shot.
    if let Some(max_age) = max_age_ms {
        let cutoff = now.saturating_sub(max_age);
        let mut drop_n = 0;
        for entry in &entries {
            match entry.spooled_at {
                Some(t) if t < cutoff => drop_n += 1,
                _ => break,
            }
        }
        entries.drain(0..drop_n);
    }

    // Bytes: drop oldest until the remainder fits, keeping at least one entry.
    if let Some(max_bytes) = max_bytes {
        let sizes: Vec<u64> = entries.iter().map(entry_size).collect();
        let mut total: u64 = sizes.iter().sum();
        let mut drop_n = 0;
        while total > max_bytes && entries.len() - drop_n > 1 {
            total -= sizes[drop_n];
            drop_n += 1;
        }
        entries.drain(0..drop_n);
    }

    entries
}

/// The parseable entries of a spool file, plus how many lines were skipped.
struct SpoolRead {
    entries: Vec<SpoolEntry>,
    /// Non-empty lines that did not parse as a [`SpoolEntry`].
    malformed: usize,
}

/// Read all parseable spool entries in order.
///
/// A missing file is an empty spool. A line that does not parse (a torn write,
/// truncation, invalid UTF-8, hand edits) is skipped and counted, wherever it
/// is in the file, so one bad line never blocks the healthy entries around it.
/// Only an I/O error reading the file is returned as an error.
fn read_spool(path: &Path) -> Result<SpoolRead, SpoolError> {
    let contents = match std::fs::read(path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SpoolRead {
                entries: Vec::new(),
                malformed: 0,
            })
        }
        Err(e) => return Err(SpoolError::Io(e)),
    };

    let mut entries = Vec::new();
    let mut malformed = 0usize;
    for raw in contents.split(|&b| b == b'\n') {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<SpoolEntry>(line) {
            Ok(entry) => entries.push(entry),
            Err(_) => malformed += 1,
        }
    }
    Ok(SpoolRead { entries, malformed })
}

/// Rewrite the spool file with exactly `entries`, atomically via a private temp
/// file + rename (the temp file is removed on failure).
///
/// Writing an empty remainder truncates the spool to empty (file removed if it
/// exists, leaving a clean state).
fn rewrite_spool(path: &Path, entries: &[SpoolEntry]) -> Result<(), SpoolError> {
    if entries.is_empty() {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(SpoolError::Io(e)),
        };
    }
    let mut buf = Vec::new();
    for entry in entries {
        serde_json::to_writer(&mut buf, entry)?;
        buf.push(b'\n');
    }
    replace_file(path, &buf)
}

/// Key a flush uses to match a delivered entry in a fresh read of the spool:
/// the observation id, or the entry's serialized form when it has none (a
/// hand-written or legacy entry).
fn entry_key(entry: &SpoolEntry) -> String {
    match &entry.input.id {
        Some(id) => format!("id:{id}"),
        None => format!("entry:{}", serde_json::to_string(entry).unwrap_or_default()),
    }
}

/// A temp sibling path next to `path` (same directory, so `rename` is atomic on
/// the same filesystem).
fn temp_sibling(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".tmp-{}", Uuid::new_v4()));
    match path.parent() {
        Some(dir) => dir.join(name),
        None => PathBuf::from(name),
    }
}

#[cfg(test)]
mod trim_tests {
    use super::*;
    use kindling_types::{ObservationKind, ScopeIds};

    /// A spool entry tagged with `content` (an identity marker) and an optional
    /// `spooled_at` stamp.
    fn entry(content: &str, spooled_at: Option<i64>) -> SpoolEntry {
        SpoolEntry {
            input: ObservationInput {
                id: Some(format!("id-{content}")),
                kind: ObservationKind::Message,
                content: content.to_string(),
                provenance: None,
                ts: None,
                scope_ids: ScopeIds::default(),
                redacted: None,
            },
            capsule_id: None,
            validate: None,
            spooled_at,
        }
    }

    fn contents(entries: &[SpoolEntry]) -> Vec<String> {
        entries.iter().map(|e| e.input.content.clone()).collect()
    }

    /// Survivors must always be a contiguous *suffix* of the input order.
    fn assert_is_suffix(original: &[SpoolEntry], kept: &[SpoolEntry]) {
        let orig = contents(original);
        let kept = contents(kept);
        assert!(
            orig.ends_with(&kept),
            "kept {kept:?} is not a suffix of {orig:?}"
        );
    }

    #[test]
    fn no_caps_is_a_noop() {
        let input = vec![entry("a", Some(1)), entry("b", Some(2))];
        let kept = trim_entries(input.clone(), None, None, 1_000);
        assert_eq!(contents(&kept), contents(&input));
    }

    #[test]
    fn empty_spool_is_a_noop() {
        let kept = trim_entries(Vec::new(), Some(10), Some(10), 1_000);
        assert!(kept.is_empty());
    }

    #[test]
    fn age_drops_oldest_prefix_only() {
        // now = 1000, max_age = 100 → cutoff 900; entries older than 900 expire.
        let input = vec![
            entry("a", Some(500)), // expired
            entry("b", Some(800)), // expired
            entry("c", Some(950)), // kept
            entry("d", Some(990)), // kept
        ];
        let kept = trim_entries(input.clone(), None, Some(100), 1_000);
        assert_eq!(contents(&kept), vec!["c", "d"]);
        assert_is_suffix(&input, &kept);
    }

    #[test]
    fn age_stops_at_first_unexpired_even_if_later_ones_are_old() {
        // A newer entry ahead of an older one must NOT be dropped: age trim only
        // removes a contiguous leading expired run.
        let input = vec![
            entry("a", Some(500)), // expired
            entry("b", Some(950)), // not expired → stop here
            entry("c", Some(400)), // older, but behind a kept entry → retained
        ];
        let kept = trim_entries(input.clone(), None, Some(100), 1_000);
        assert_eq!(contents(&kept), vec!["b", "c"]);
        assert_is_suffix(&input, &kept);
    }

    #[test]
    fn legacy_entry_without_stamp_is_never_age_trimmed() {
        let input = vec![
            entry("a", None),      // legacy: blocks age trim at the front
            entry("b", Some(100)), // would be expired, but is behind "a"
        ];
        let kept = trim_entries(input.clone(), None, Some(100), 1_000_000);
        assert_eq!(contents(&kept), vec!["a", "b"]);
    }

    #[test]
    fn bytes_drops_oldest_until_under_cap() {
        let input = vec![entry("a", None), entry("b", None), entry("c", None)];
        let each = entry_size(&input[0]);
        // Cap that fits exactly two entries.
        let kept = trim_entries(input.clone(), Some(each * 2), None, 0);
        assert_eq!(contents(&kept), vec!["b", "c"]);
        assert_is_suffix(&input, &kept);
        let total: u64 = kept.iter().map(entry_size).sum();
        assert!(total <= each * 2);
    }

    #[test]
    fn lone_entry_larger_than_cap_is_retained() {
        // One entry whose size exceeds the cap is kept — the cap is a high-water
        // target, never a reason to drop the only un-delivered record.
        let big = entry(&"x".repeat(4096), None);
        let cap = entry_size(&big) / 2;
        let kept = trim_entries(vec![big.clone()], Some(cap), None, 0);
        assert_eq!(contents(&kept), vec![big.input.content]);
    }

    #[test]
    fn bytes_keeps_at_least_one_even_when_all_oversize() {
        let input = vec![
            entry(&"x".repeat(1000), None),
            entry(&"y".repeat(1000), None),
        ];
        // Cap smaller than a single entry: drop down to the newest single entry.
        let kept = trim_entries(input.clone(), Some(10), None, 0);
        assert_eq!(contents(&kept), vec!["y".repeat(1000)]);
    }

    #[test]
    fn age_then_bytes_compose_into_a_suffix() {
        let input = vec![
            entry("a", Some(100)), // age-expired
            entry("b", Some(200)), // age-expired
            entry("c", Some(950)), // survives age
            entry("d", Some(960)), // survives age
            entry("e", Some(970)), // survives age
        ];
        let each = entry_size(&input[0]);
        // now=1000, max_age=100 → drop a,b by age; then a byte cap of two entries
        // drops c, leaving d,e.
        let kept = trim_entries(input.clone(), Some(each * 2), Some(100), 1_000);
        assert_eq!(contents(&kept), vec!["d", "e"]);
        assert_is_suffix(&input, &kept);
    }
}
