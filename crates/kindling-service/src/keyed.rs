//! Keyed generic-event append, lookup and forget (KINTEG-015b).
//!
//! The store and service half of `generic-event@1`
//! (`plans/specs/2026-11-18-generic-event-keyed-append-design.md`). These
//! methods are `pub` + `#[doc(hidden)]`: the daemon routes (015c) and the
//! client and runtime (015c/015d) are the supported surface, not an embedded
//! API.
//!
//! **Durability rule.** A receipt, `found` or `redacted` answer is given only
//! for a row whose durability this process confirmed, by its own FULL commit
//! ([`kindling_store::SqliteKindlingStore::durable_write`]) or by a completed
//! barrier. A writable service is *keyed-suspect* from open until the barrier
//! succeeds, and again after any COMMIT-step error or panic. The barrier is
//! lazy: only an append, forget or lookup that hits an existing row needs it.
//!
//! **Read-only services** can never run the barrier, so they never vouch for
//! a row: a lookup hit is `lookup_failed` / `durability_unconfirmed`, and
//! keyed append and forget are refused with `commit_failed` before touching
//! any row. The daemon serves keyed requests on its writer.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kindling_store::generic::{
    generic_event_usage, generic_events_is_empty, generic_events_table_exists,
    insert_generic_event, select_generic_event, tombstone_generic_event, StoredGenericEvent,
};
use kindling_store::{Durable, DurableWriteError, StoreError};
use kindling_types::{
    validate_event_key, validate_generic_event_envelope, validate_schema_name, GenericEvent,
    GenericEventForget, GenericEventLookup, GenericEventReceipt, GenericEventScope, RejectReason,
    Timestamp, GENERIC_EVENT_ENVELOPE_VERSION, GENERIC_EVENT_MAX_PAYLOAD_BYTES,
};

use crate::filter::detect_generic_event_secrets;
use crate::filter::rules::{SecretDetectionHit, GENERIC_EVENT_DETECTOR_VERSION};
use crate::generic_event::compute_generic_event_digest;
use crate::KindlingService;

/// Default low-disk floor for keyed writes: 64 MiB (open question 3).
pub const DEFAULT_LOW_DISK_FLOOR_BYTES: u64 = 64 * 1024 * 1024;

/// Default busy timeout for keyed writes and the barrier on the daemon path.
pub const DEFAULT_KEYED_BUSY_TIMEOUT: Duration = Duration::from_secs(1);

/// How long a free-space reading is reused before the probe runs again.
const FREE_SPACE_CACHE_TTL: Duration = Duration::from_secs(5);

/// Per-project keyed-write limits. Set through `RuntimeConfig` only
/// (open question 4); off by default except the floor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericEventServiceSettings {
    /// Cap on live payload bytes. `None` means no quota.
    pub project_quota_bytes: Option<u64>,
    /// Reject new keyed rows while free space is below this. `0` disables it.
    pub low_disk_floor_bytes: u64,
    /// Busy timeout for keyed writes and the barrier.
    pub keyed_busy_timeout: Duration,
}

impl Default for GenericEventServiceSettings {
    fn default() -> Self {
        Self {
            project_quota_bytes: None,
            low_disk_floor_bytes: DEFAULT_LOW_DISK_FLOOR_BYTES,
            keyed_busy_timeout: DEFAULT_KEYED_BUSY_TIMEOUT,
        }
    }
}

/// Free space on the filesystem holding a database, for the low-disk floor.
pub trait FreeSpaceProbe: Send {
    /// Bytes available to this user, or `None` when it cannot be measured.
    fn free_bytes(&self, db_path: &Path) -> Option<u64>;
}

/// `statvfs` on Unix (open question 5). Windows has no proactive check in
/// 0.5.0; `LowDisk` there comes only from `SQLITE_FULL`.
#[derive(Debug, Default, Clone, Copy)]
pub struct StatvfsProbe;

impl FreeSpaceProbe for StatvfsProbe {
    #[cfg(unix)]
    fn free_bytes(&self, db_path: &Path) -> Option<u64> {
        let dir = db_path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let stat = rustix::fs::statvfs(dir).ok()?;
        Some(stat.f_bavail.saturating_mul(stat.f_frsize))
    }

    #[cfg(not(unix))]
    fn free_bytes(&self, _db_path: &Path) -> Option<u64> {
        None
    }
}

/// Prepared envelope and disk reading. Fields are private so the daemon
/// cannot construct an unvalidated candidate or skip detector work.
#[doc(hidden)]
pub struct PreparedGenericEvent {
    event: GenericEvent,
    scope: GenericEventScope,
    digest: String,
    detected: Option<SecretDetectionHit>,
    free_bytes: Option<u64>,
}

/// Cloneable preparation handle with no SQLite connection. The daemon uses
/// it on the blocking pool before asking for its project's writer.
#[doc(hidden)]
#[derive(Clone)]
pub struct GenericEventPreparer {
    db_path: Option<PathBuf>,
    readonly: bool,
    free_space: Arc<Mutex<FreeSpaceCache>>,
}

struct FreeSpaceCache {
    probe: Box<dyn FreeSpaceProbe>,
    last: Option<(Instant, Option<u64>)>,
}

impl GenericEventPreparer {
    /// Validate, scan, hash and refresh the free-space cache without owning
    /// the writer. The transaction still decides whether a detector hit or
    /// disk reading applies: an existing key takes precedence.
    pub fn prepare(
        &self,
        project_id: &str,
        event: GenericEvent,
    ) -> Result<PreparedGenericEvent, KeyedError> {
        self.validate_append(&event)?;
        Ok(self.prepare_valid(project_id, event))
    }

    fn validate_append(&self, event: &GenericEvent) -> Result<(), KeyedError> {
        validate_keyed_append(event)?;
        if self.readonly {
            return Err(read_only_write());
        }
        Ok(())
    }

    fn prepare_valid(&self, project_id: &str, event: GenericEvent) -> PreparedGenericEvent {
        let detected = detect_generic_event_secrets(&event);
        let scope = GenericEventScope::from_project_and_scope(project_id, &event.scope_ids);
        let digest = compute_generic_event_digest(
            &event.schema_name,
            event.schema_version,
            &scope,
            &event.payload,
        );
        let free_bytes = {
            let mut cache = self
                .free_space
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some((_, free)) = cache
                .last
                .filter(|(at, _)| at.elapsed() < FREE_SPACE_CACHE_TTL)
            {
                free
            } else {
                let free = self
                    .db_path
                    .as_deref()
                    .and_then(|path| cache.probe.free_bytes(path));
                cache.last = Some((Instant::now(), free));
                free
            }
        };
        PreparedGenericEvent {
            event,
            scope,
            digest,
            detected,
            free_bytes,
        }
    }
}

/// A successful keyed append.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyedAppend {
    /// A new row was committed (HTTP 201).
    Inserted(GenericEventReceipt),
    /// The identical envelope was already stored (HTTP 200).
    Replayed(GenericEventReceipt),
}

/// Why a lookup failed (`lookup_failed` `details.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupFailure {
    /// The stored payload no longer matches its digest.
    DigestMismatch,
    /// The project is keyed-suspect and the barrier did not complete.
    DurabilityUnconfirmed,
    /// The store could not be read.
    Storage,
}

impl LookupFailure {
    /// The wire `details.reason`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DigestMismatch => "digest_mismatch",
            Self::DurabilityUnconfirmed => "durability_unconfirmed",
            Self::Storage => "storage",
        }
    }
}

/// Keyed failures, one variant per spec error code. Every variant except
/// [`Self::CommitIndeterminate`] means nothing was committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyedError {
    /// `invalid_envelope` (append).
    InvalidEnvelope { field: String, message: String },
    /// `unsupported_envelope_version` (append).
    UnsupportedEnvelopeVersion { supported: u32 },
    /// `payload_too_large` (append).
    TooLarge { limit: u64, actual: u64 },
    /// `secret_detected` (append, key miss only).
    SecretDetected {
        field: String,
        classes: Vec<String>,
        count: u32,
        detector_version: u32,
    },
    /// `key_conflict` (append).
    KeyConflict { existing: Box<GenericEventReceipt> },
    /// `key_redacted` (append), even when the digest matches.
    KeyRedacted {
        existing: Box<GenericEventReceipt>,
        redacted_at: Timestamp,
    },
    /// `quota_exceeded` (append).
    Quota { limit_bytes: u64, used_bytes: u64 },
    /// `low_disk` (append).
    LowDisk { free_bytes: u64, floor_bytes: u64 },
    /// `store_busy` (append, forget).
    StoreBusy,
    /// `commit_failed` (append, forget): rolled back, nothing committed.
    CommitFailed { message: String },
    /// `commit_indeterminate` (append, forget): the outcome is unknown.
    CommitIndeterminate { message: String },
    /// `lookup_failed` (lookup).
    LookupFailed {
        reason: LookupFailure,
        message: String,
    },
    /// `invalid_envelope` on a lookup or forget request body.
    InvalidRequest { field: String, message: String },
}

impl KeyedError {
    fn from_reject(reason: RejectReason) -> Self {
        match reason {
            RejectReason::InvalidEnvelope { field, message } => {
                Self::InvalidEnvelope { field, message }
            }
            RejectReason::TooLarge { limit, actual } => Self::TooLarge { limit, actual },
            other => Self::InvalidEnvelope {
                field: "envelope".into(),
                message: format!("{other:?}"),
            },
        }
    }

    fn indeterminate(message: impl Into<String>) -> Self {
        Self::CommitIndeterminate {
            message: message.into(),
        }
    }

    fn lookup(reason: LookupFailure, message: impl Into<String>) -> Self {
        Self::LookupFailed {
            reason,
            message: message.into(),
        }
    }
}

/// Exit code of a process that stopped at a crash-suite failpoint.
#[cfg(feature = "test-failpoints")]
#[doc(hidden)]
pub const FAILPOINT_EXIT_CODE: i32 = 87;

/// End the process here when `KINDLING_FAILPOINT` names this point. Exiting
/// skips destructors and the reply, as a crash would; a panic or an error
/// would instead be caught and answered.
#[cfg(feature = "test-failpoints")]
fn crash_at(name: &str) {
    if std::env::var_os("KINDLING_FAILPOINT").is_some_and(|value| value == name) {
        eprintln!("kindling: stopping at failpoint {name}");
        std::process::exit(FAILPOINT_EXIT_CODE);
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failpoint {
    PanicInTransaction,
    ErrorBeforeCommit,
}

/// Keyed-durability state owned by one [`KindlingService`].
pub(crate) struct KeyedState {
    suspect: bool,
    /// A COMMIT-step error or panic happened since the last completed
    /// barrier, so only a completed checkpoint may clear `suspect`.
    io_error: bool,
    needs_reopen: bool,
    settings: GenericEventServiceSettings,
    free_space: Arc<Mutex<FreeSpaceCache>>,
    #[cfg(test)]
    pub(crate) failpoint: Option<Failpoint>,
}

impl KeyedState {
    /// Every service starts suspect. A writable one clears it with the
    /// barrier; a read-only one never can, so it never vouches for a row.
    pub(crate) fn new() -> Self {
        Self {
            suspect: true,
            io_error: false,
            needs_reopen: false,
            settings: GenericEventServiceSettings::default(),
            free_space: Arc::new(Mutex::new(FreeSpaceCache {
                probe: Box::new(StatvfsProbe),
                last: None,
            })),
            #[cfg(test)]
            failpoint: None,
        }
    }

    fn clear_suspect(&mut self) {
        self.suspect = false;
        self.io_error = false;
    }
}

/// One lock-wait budget per keyed operation. A busy checkpoint, fallback
/// transaction and final write all draw from this budget. Once it is spent,
/// subsequent SQLite calls may still attempt a lock without waiting.
struct KeyedBusyBudget {
    started: Instant,
    timeout: Duration,
}

impl KeyedBusyBudget {
    fn new(timeout: Duration) -> Self {
        Self {
            started: Instant::now(),
            timeout,
        }
    }

    fn remaining(&self) -> Duration {
        self.timeout.saturating_sub(self.started.elapsed())
    }
}

/// Validate the envelope without opening or accessing a project.
#[doc(hidden)]
pub fn validate_keyed_append(event: &GenericEvent) -> Result<(), KeyedError> {
    if event.envelope_version != GENERIC_EVENT_ENVELOPE_VERSION {
        return Err(KeyedError::UnsupportedEnvelopeVersion {
            supported: GENERIC_EVENT_ENVELOPE_VERSION,
        });
    }
    validate_generic_event_envelope(event, GENERIC_EVENT_MAX_PAYLOAD_BYTES)
        .map_err(KeyedError::from_reject)
}

/// Validate a lookup or forget key without opening or accessing a project.
#[doc(hidden)]
pub fn validate_key_request(schema_name: &str, key: &str) -> Result<(), KeyedError> {
    validate_schema_name(schema_name)
        .and_then(|()| validate_event_key(key))
        .map_err(|e| KeyedError::InvalidRequest {
            field: e.field,
            message: e.message,
        })
}

/// Compare an existing row with an incoming candidate under the same key.
fn classify_existing(
    existing: StoredGenericEvent,
    candidate: &StoredGenericEvent,
) -> Result<KeyedAppend, KeyedError> {
    if let Some(redacted_at) = existing.redacted_at {
        return Err(KeyedError::KeyRedacted {
            existing: Box::new(existing.receipt),
            redacted_at,
        });
    }
    // The digest covers schema, schema version, scope and payload.
    if existing.receipt.digest == candidate.receipt.digest
        && existing.receipt.envelope_version == candidate.receipt.envelope_version
    {
        Ok(KeyedAppend::Replayed(existing.receipt))
    } else {
        Err(KeyedError::KeyConflict {
            existing: Box::new(existing.receipt),
        })
    }
}

/// Keyed writes on a read-only service: nothing was written, and no existing
/// row is answered, because this connection can never confirm durability.
fn read_only_write() -> KeyedError {
    KeyedError::CommitFailed {
        message: "keyed writes need a writable connection; nothing was written".into(),
    }
}

fn unconfirmed_hit() -> KeyedError {
    KeyedError::indeterminate("the existing row's durability is not yet confirmed")
}

impl KindlingService {
    /// Replace the keyed-write limits.
    #[doc(hidden)]
    pub fn set_generic_event_settings(&mut self, settings: GenericEventServiceSettings) {
        self.keyed.settings = settings;
    }

    /// Replace the free-space probe (tests, or platforms with a better one).
    #[doc(hidden)]
    pub fn set_free_space_probe(&mut self, probe: Box<dyn FreeSpaceProbe>) {
        let mut cache = self
            .keyed
            .free_space
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.probe = probe;
        cache.last = None;
    }

    /// Whether keyed answers from existing rows still wait on the barrier.
    #[doc(hidden)]
    pub fn generic_events_suspect(&self) -> bool {
        self.keyed.suspect
    }

    /// Share the project's preparation handle with the daemon router.
    #[doc(hidden)]
    pub fn generic_event_preparer(&self) -> GenericEventPreparer {
        GenericEventPreparer {
            db_path: self.store.db_path().map(Path::to_path_buf),
            readonly: self.store.is_readonly(),
            free_space: self.keyed.free_space.clone(),
        }
    }

    fn reopen_if_pending(&mut self, budget: &KeyedBusyBudget) {
        if self.keyed.needs_reopen
            && self
                .store
                .reopen_in_place_with_timeout(budget.remaining())
                .is_ok()
        {
            self.keyed.needs_reopen = false;
        }
    }

    /// After a COMMIT-step error or panic: suspect, and reopen in place. A
    /// failed reopen stays pending and is retried by the next request.
    fn mark_commit_failure(&mut self, budget: &KeyedBusyBudget) {
        self.keyed.suspect = true;
        self.keyed.io_error = true;
        self.keyed.needs_reopen = true;
        self.reopen_if_pending(budget);
    }

    /// One barrier attempt. Returns whether the project is now confirmed.
    fn run_barrier(&mut self, budget: &KeyedBusyBudget) -> bool {
        if !self.keyed.suspect {
            return true;
        }
        // A read-only connection cannot sync anything, and a pending reopen
        // means this connection's state is still the one a COMMIT error left.
        if self.store.is_readonly() || self.keyed.needs_reopen {
            return false;
        }
        match self
            .store
            .read_with_busy_timeout(budget.remaining(), generic_events_is_empty)
        {
            Ok(true) => {
                self.keyed.clear_suspect();
                return true;
            }
            Ok(false) => {}
            Err(_) => return false,
        }
        match self.store.durable_checkpoint(budget.remaining()) {
            Ok(true) => {
                self.keyed.clear_suspect();
                return true;
            }
            // Readers kept it from completing: the write fallback may help.
            Ok(false) => {}
            // Any error may be an I/O error; from here on only a completed
            // checkpoint counts.
            Err(_) => {
                self.keyed.io_error = true;
                return false;
            }
        }
        if self.keyed.io_error {
            // Linux may have marked failed pages clean; only a completed
            // checkpoint proves the file is synced.
            return false;
        }
        // Readers kept the checkpoint from completing. A fully synced write
        // transaction fsyncs the WAL, including recovered frames still in the
        // page cache. The no-op pair still dirties the page, so a frame is
        // written and synced, but only if the usage row exists: an UPDATE that
        // changes no row writes no frame and syncs nothing, so it must not
        // count (a missing row means a foreign tool or corruption).
        let fallback = self.store.durable_write(budget.remaining(), |tx| {
            for sql in [
                "UPDATE generic_event_usage SET event_count = event_count + 1 WHERE id = 1",
                "UPDATE generic_event_usage SET event_count = event_count - 1 WHERE id = 1",
            ] {
                if tx.execute(sql, [])? != 1 {
                    return Err(StoreError::Io(std::io::Error::other(
                        "generic_event_usage row is missing; the barrier fallback cannot sync",
                    )));
                }
            }
            Ok(Durable::Commit(()))
        });
        match fallback {
            Ok(()) => {
                self.keyed.clear_suspect();
                true
            }
            Err(DurableWriteError::Commit(_) | DurableWriteError::Panicked) => {
                self.mark_commit_failure(budget);
                false
            }
            Err(_) => false,
        }
    }

    /// Keyed durable append. `project_id` comes from the routing root, never
    /// from the envelope.
    #[doc(hidden)]
    pub fn append_generic_event(
        &mut self,
        project_id: &str,
        event: &GenericEvent,
        now: Timestamp,
    ) -> Result<KeyedAppend, KeyedError> {
        let preparer = self.generic_event_preparer();
        preparer.validate_append(event)?;
        let prepared = preparer.prepare_valid(project_id, event.clone());
        self.append_prepared_generic_event(prepared, now)
    }

    /// Commit a prepared envelope on this project's writer.
    #[doc(hidden)]
    pub fn append_prepared_generic_event(
        &mut self,
        prepared: PreparedGenericEvent,
        now: Timestamp,
    ) -> Result<KeyedAppend, KeyedError> {
        self.append_prepared_generic_event_with_busy_timeout(prepared, now, None)
    }

    /// Commit with the remaining SQLite wait capped by the caller's budget.
    #[doc(hidden)]
    pub fn append_prepared_generic_event_with_busy_timeout(
        &mut self,
        prepared: PreparedGenericEvent,
        now: Timestamp,
        busy_limit: Option<Duration>,
    ) -> Result<KeyedAppend, KeyedError> {
        if self.store.is_readonly() {
            return Err(read_only_write());
        }
        let PreparedGenericEvent {
            event,
            scope,
            digest,
            detected,
            free_bytes: free,
        } = prepared;
        let len = event.payload.len() as u64;
        let candidate = StoredGenericEvent {
            receipt: GenericEventReceipt {
                event_id: uuid::Uuid::new_v4().to_string(),
                envelope_version: event.envelope_version,
                schema_name: event.schema_name,
                schema_version: event.schema_version,
                key: event.key,
                scope,
                digest,
                committed_at: now,
            },
            payload: Some(event.payload),
            redacted_at: None,
            detector_version: GENERIC_EVENT_DETECTOR_VERSION,
        };

        // Steps 2–3: (the daemon holds the project permit) barrier if suspect.
        let settings = self.keyed.settings.clone();
        let busy = busy_limit.map_or(settings.keyed_busy_timeout, |limit| {
            limit.min(settings.keyed_busy_timeout)
        });
        let budget = KeyedBusyBudget::new(busy);
        self.reopen_if_pending(&budget);
        self.run_barrier(&budget);
        let suspect = self.keyed.suspect;
        #[cfg(test)]
        let failpoint = self.keyed.failpoint.take();

        let result = self.store.durable_write(budget.remaining(), |tx| {
            // Step 4: an existing key always wins; each answer is a ROLLBACK.
            if let Some(existing) =
                select_generic_event(tx, &candidate.receipt.schema_name, &candidate.receipt.key)?
            {
                if suspect {
                    return Ok(Durable::Rollback(Err(unconfirmed_hit())));
                }
                return Ok(Durable::Rollback(classify_existing(existing, &candidate)));
            }
            // Step 5: the detector counts only on a key miss.
            if let Some(hit) = &detected {
                return Ok(Durable::Rollback(Err(KeyedError::SecretDetected {
                    field: hit.field.clone(),
                    classes: hit.classes.clone(),
                    count: hit.count,
                    detector_version: hit.detector_version,
                })));
            }
            // Step 6: quota, then the cached floor, then INSERT and COMMIT.
            if let Some(limit_bytes) = settings.project_quota_bytes {
                let used_bytes = generic_event_usage(tx)?.payload_bytes;
                if used_bytes.saturating_add(len) > limit_bytes {
                    return Ok(Durable::Rollback(Err(KeyedError::Quota {
                        limit_bytes,
                        used_bytes,
                    })));
                }
            }
            if settings.low_disk_floor_bytes > 0 {
                if let Some(free_bytes) = free {
                    if free_bytes < settings.low_disk_floor_bytes {
                        return Ok(Durable::Rollback(Err(KeyedError::LowDisk {
                            free_bytes,
                            floor_bytes: settings.low_disk_floor_bytes,
                        })));
                    }
                }
            }
            #[cfg(test)]
            match failpoint {
                Some(Failpoint::PanicInTransaction) => {
                    panic!("failpoint: panic in keyed transaction")
                }
                Some(Failpoint::ErrorBeforeCommit) => {
                    return Err(StoreError::Io(std::io::Error::other(
                        "failpoint: error before commit",
                    )))
                }
                None => {}
            }
            #[cfg(feature = "test-failpoints")]
            crash_at("keyed_before_commit");
            insert_generic_event(tx, &candidate)?;
            Ok(Durable::Commit(Ok(KeyedAppend::Inserted(
                candidate.receipt.clone(),
            ))))
        });

        #[cfg(feature = "test-failpoints")]
        if matches!(result, Ok(Ok(KeyedAppend::Inserted(_)))) {
            crash_at("keyed_after_commit");
        }
        match result {
            Ok(outcome) => outcome,
            Err(DurableWriteError::Busy(_)) => Err(KeyedError::StoreBusy),
            Err(DurableWriteError::Full(_)) => Err(KeyedError::LowDisk {
                free_bytes: free.unwrap_or(0),
                floor_bytes: settings.low_disk_floor_bytes,
            }),
            Err(DurableWriteError::NotDurable | DurableWriteError::BeforeCommit(_)) => {
                self.recheck_append(&candidate, &budget)
            }
            Err(DurableWriteError::Commit(err)) => {
                self.mark_commit_failure(&budget);
                Err(KeyedError::indeterminate(err.to_string()))
            }
            Err(DurableWriteError::Panicked) => {
                self.mark_commit_failure(&budget);
                Err(KeyedError::indeterminate("keyed transaction panicked"))
            }
        }
    }

    /// Re-check after a rolled-back error before COMMIT.
    fn recheck_append(
        &mut self,
        candidate: &StoredGenericEvent,
        budget: &KeyedBusyBudget,
    ) -> Result<KeyedAppend, KeyedError> {
        if self.keyed.suspect {
            return Err(unconfirmed_hit());
        }
        match self
            .store
            .read_with_busy_timeout(budget.remaining(), |conn| {
                select_generic_event(conn, &candidate.receipt.schema_name, &candidate.receipt.key)
            }) {
            Ok(Some(existing)) => classify_existing(existing, candidate),
            Ok(None) => Err(KeyedError::CommitFailed {
                message: "the write rolled back before commit".into(),
            }),
            Err(err) => Err(KeyedError::indeterminate(err.to_string())),
        }
    }

    /// Keyed lookup. Recomputes the digest of a live row before answering.
    #[doc(hidden)]
    pub fn lookup_generic_event(
        &mut self,
        schema_name: &str,
        key: &str,
    ) -> Result<GenericEventLookup, KeyedError> {
        self.lookup_generic_event_with_busy_timeout(schema_name, key, None)
    }

    /// Look up a key with the remaining SQLite wait capped by the caller's budget.
    #[doc(hidden)]
    pub fn lookup_generic_event_with_busy_timeout(
        &mut self,
        schema_name: &str,
        key: &str,
        busy_limit: Option<Duration>,
    ) -> Result<GenericEventLookup, KeyedError> {
        validate_key_request(schema_name, key)?;
        let storage = |e: StoreError| KeyedError::lookup(LookupFailure::Storage, e.to_string());
        let configured_busy = self.keyed.settings.keyed_busy_timeout;
        let busy = busy_limit.map_or(configured_busy, |limit| limit.min(configured_busy));
        let budget = KeyedBusyBudget::new(busy);
        if !self
            .store
            .read_with_busy_timeout(budget.remaining(), generic_events_table_exists)
            .map_err(storage)?
        {
            return Ok(GenericEventLookup::NotFound);
        }
        if !self.store.is_readonly() {
            self.reopen_if_pending(&budget);
        }
        let Some(row) = self
            .store
            .read_with_busy_timeout(budget.remaining(), |conn| {
                select_generic_event(conn, schema_name, key)
            })
            .map_err(storage)?
        else {
            return Ok(GenericEventLookup::NotFound);
        };
        if self.store.is_readonly() {
            return Err(KeyedError::lookup(
                LookupFailure::DurabilityUnconfirmed,
                "a read-only connection cannot confirm durability",
            ));
        }
        if self.keyed.suspect && !self.run_barrier(&budget) {
            return Err(KeyedError::lookup(
                LookupFailure::DurabilityUnconfirmed,
                "the durability barrier did not complete",
            ));
        }
        if let Some(redacted_at) = row.redacted_at {
            return Ok(GenericEventLookup::Redacted {
                receipt: row.receipt,
                redacted_at,
            });
        }
        let Some(payload) = row.payload else {
            return Err(KeyedError::lookup(
                LookupFailure::Storage,
                "live row has no payload",
            ));
        };
        let recomputed = compute_generic_event_digest(
            &row.receipt.schema_name,
            row.receipt.schema_version,
            &row.receipt.scope,
            &payload,
        );
        if recomputed != row.receipt.digest {
            return Err(KeyedError::lookup(
                LookupFailure::DigestMismatch,
                "the stored payload does not match its digest",
            ));
        }
        Ok(GenericEventLookup::Found {
            receipt: row.receipt,
            payload,
        })
    }

    /// Keyed forget: tombstone a live row. Idempotent; a repeat keeps the
    /// original `redactedAt`. Skips quota and the floor.
    #[doc(hidden)]
    pub fn forget_generic_event(
        &mut self,
        schema_name: &str,
        key: &str,
        now: Timestamp,
    ) -> Result<GenericEventForget, KeyedError> {
        self.forget_generic_event_with_busy_timeout(schema_name, key, now, None)
    }

    /// Forget with the remaining SQLite wait capped by the caller's budget.
    #[doc(hidden)]
    pub fn forget_generic_event_with_busy_timeout(
        &mut self,
        schema_name: &str,
        key: &str,
        now: Timestamp,
        busy_limit: Option<Duration>,
    ) -> Result<GenericEventForget, KeyedError> {
        validate_key_request(schema_name, key)?;
        if self.store.is_readonly() {
            return Err(read_only_write());
        }
        let configured_busy = self.keyed.settings.keyed_busy_timeout;
        let busy = busy_limit.map_or(configured_busy, |limit| limit.min(configured_busy));
        let budget = KeyedBusyBudget::new(busy);
        self.reopen_if_pending(&budget);
        self.run_barrier(&budget);
        let suspect = self.keyed.suspect;
        #[cfg(test)]
        let failpoint = self.keyed.failpoint.take();

        let result = self.store.durable_write(budget.remaining(), |tx| {
            let Some(row) = select_generic_event(tx, schema_name, key)? else {
                return Ok(Durable::Rollback(Ok(GenericEventForget::NotFound)));
            };
            if suspect {
                return Ok(Durable::Rollback(Err(unconfirmed_hit())));
            }
            if let Some(redacted_at) = row.redacted_at {
                return Ok(Durable::Rollback(Ok(GenericEventForget::Redacted {
                    receipt: row.receipt,
                    redacted_at,
                })));
            }
            #[cfg(test)]
            match failpoint {
                Some(Failpoint::PanicInTransaction) => {
                    panic!("failpoint: panic in keyed transaction")
                }
                Some(Failpoint::ErrorBeforeCommit) => {
                    return Err(StoreError::Io(std::io::Error::other(
                        "failpoint: error before commit",
                    )))
                }
                None => {}
            }
            tombstone_generic_event(tx, &row.receipt.event_id, now)?;
            Ok(Durable::Commit(Ok(GenericEventForget::Redacted {
                receipt: row.receipt,
                redacted_at: now,
            })))
        });

        match result {
            Ok(outcome) => outcome,
            Err(DurableWriteError::Busy(_)) => Err(KeyedError::StoreBusy),
            Err(
                DurableWriteError::Full(_)
                | DurableWriteError::NotDurable
                | DurableWriteError::BeforeCommit(_),
            ) => self.recheck_forget(schema_name, key, &budget),
            Err(DurableWriteError::Commit(err)) => {
                self.mark_commit_failure(&budget);
                Err(KeyedError::indeterminate(err.to_string()))
            }
            Err(DurableWriteError::Panicked) => {
                self.mark_commit_failure(&budget);
                Err(KeyedError::indeterminate("keyed transaction panicked"))
            }
        }
    }

    /// Re-check after a rolled-back forget.
    fn recheck_forget(
        &mut self,
        schema_name: &str,
        key: &str,
        budget: &KeyedBusyBudget,
    ) -> Result<GenericEventForget, KeyedError> {
        if self.keyed.suspect {
            return Err(unconfirmed_hit());
        }
        match self
            .store
            .read_with_busy_timeout(budget.remaining(), |conn| {
                select_generic_event(conn, schema_name, key)
            }) {
            Ok(Some(StoredGenericEvent {
                receipt,
                redacted_at: Some(redacted_at),
                ..
            })) => Ok(GenericEventForget::Redacted {
                receipt,
                redacted_at,
            }),
            Ok(_) => Err(KeyedError::CommitFailed {
                message: "the tombstone rolled back before commit".into(),
            }),
            Err(err) => Err(KeyedError::indeterminate(err.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use kindling_store::{SqliteKindlingStore, StoreOptions};
    use kindling_types::{GenericEvent, GenericEventForget, GenericEventLookup, ScopeIds};

    use super::*;
    use crate::generic_event::compute_generic_event_digest;
    use crate::KindlingService;

    const PID: &str = "0123456789ab";
    const T0: i64 = 1_763_452_800_000;

    fn event(key: &str, payload: &[u8]) -> GenericEvent {
        GenericEvent {
            envelope_version: 1,
            schema_name: "example.audit".into(),
            schema_version: 3,
            key: key.into(),
            scope_ids: ScopeIds {
                session_id: Some("s".into()),
                ..Default::default()
            },
            payload: payload.to_vec(),
        }
    }

    fn file_service() -> (tempfile::TempDir, PathBuf, KindlingService) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        let svc = KindlingService::open(&path).unwrap();
        (dir, path, svc)
    }

    /// A service whose connection fails its next COMMIT while `fail` is set.
    fn hooked_service(path: &Path, fail: Arc<AtomicBool>) -> KindlingService {
        let mut conn = kindling_store::open_database(path, &StoreOptions::default()).unwrap();
        conn.commit_hook(Some(move || fail.swap(false, Ordering::SeqCst)))
            .unwrap();
        let store = SqliteKindlingStore::from_connection_at(conn, path, &StoreOptions::default());
        KindlingService::new(store)
    }

    fn inserted(r: Result<KeyedAppend, KeyedError>) -> GenericEventReceipt {
        match r {
            Ok(KeyedAppend::Inserted(receipt)) => receipt,
            other => panic!("expected Inserted, got {other:?}"),
        }
    }

    fn replayed(r: Result<KeyedAppend, KeyedError>) -> GenericEventReceipt {
        match r {
            Ok(KeyedAppend::Replayed(receipt)) => receipt,
            other => panic!("expected Replayed, got {other:?}"),
        }
    }

    struct FixedFree(Option<u64>);
    impl FreeSpaceProbe for FixedFree {
        fn free_bytes(&self, _db_path: &Path) -> Option<u64> {
            self.0
        }
    }

    // ===== keyed append outcome matrix =====

    #[test]
    fn append_shares_the_busy_wait_between_checkpoint_and_write() {
        let (_dir, path, mut writer) = file_service();
        inserted(writer.append_generic_event(PID, &event("existing", b"x"), T0));
        let mut reopened = KindlingService::open(&path).unwrap();
        let busy = Duration::from_millis(300);
        reopened.set_generic_event_settings(GenericEventServiceSettings {
            keyed_busy_timeout: busy,
            ..Default::default()
        });
        let external = writer.store().connection();
        external.execute_batch("BEGIN IMMEDIATE").unwrap();

        let started = Instant::now();
        let result = reopened.append_generic_event(PID, &event("new", b"y"), T0);
        let elapsed = started.elapsed();
        external.execute_batch("ROLLBACK").unwrap();

        assert!(matches!(result, Err(KeyedError::StoreBusy)));
        assert!(
            elapsed >= busy / 2,
            "the checkpoint should wait on the held writer: {elapsed:?}"
        );
        assert!(
            elapsed < busy * 2,
            "the checkpoint and write exceeded a shared wait budget: {elapsed:?}"
        );
        assert!(reopened.generic_events_suspect());
        assert_eq!(
            reopened
                .lookup_generic_event("example.audit", "new")
                .unwrap(),
            GenericEventLookup::NotFound,
        );
    }

    #[test]
    fn append_inserts_then_replays_the_byte_identical_receipt() {
        let (_d, _p, mut svc) = file_service();
        let e = event("kfit/run-42/evt-7", b"{\"k\":\"v\"}");
        let first = inserted(svc.append_generic_event(PID, &e, T0));
        let scope = GenericEventScope::from_project_and_scope(PID, &e.scope_ids);
        assert_eq!(first.scope, scope);
        assert_eq!(first.key, e.key);
        assert_eq!(first.schema_name, e.schema_name);
        assert_eq!(first.schema_version, 3);
        assert_eq!(first.envelope_version, 1);
        assert_eq!(first.committed_at, T0);
        assert_eq!(
            first.digest,
            compute_generic_event_digest(&e.schema_name, 3, &scope, &e.payload)
        );
        let again = replayed(svc.append_generic_event(PID, &e, T0 + 5));
        assert_eq!(
            serde_json::to_vec(&again).unwrap(),
            serde_json::to_vec(&first).unwrap(),
            "replay returns the stored receipt byte for byte"
        );
    }

    #[test]
    fn a_different_payload_scope_or_version_under_the_same_key_conflicts() {
        let (_d, _p, mut svc) = file_service();
        let original = inserted(svc.append_generic_event(PID, &event("k", b"a"), T0));
        let mut variants = vec![event("k", b"b")];
        let mut other_scope = event("k", b"a");
        other_scope.scope_ids.session_id = Some("other".into());
        variants.push(other_scope);
        let mut other_version = event("k", b"a");
        other_version.schema_version = 4;
        variants.push(other_version);
        for v in variants {
            match svc.append_generic_event(PID, &v, T0) {
                Err(KeyedError::KeyConflict { existing }) => assert_eq!(*existing, original),
                other => panic!("expected KeyConflict, got {other:?}"),
            }
        }
        // Another project id changes the digest too.
        assert!(matches!(
            svc.append_generic_event("ffffffffffff", &event("k", b"a"), T0),
            Err(KeyedError::KeyConflict { .. })
        ));
    }

    #[test]
    fn envelope_errors_are_typed_and_commit_nothing() {
        let (_d, _p, mut svc) = file_service();
        let mut v2 = event("k", b"a");
        v2.envelope_version = 2;
        assert_eq!(
            svc.append_generic_event(PID, &v2, T0),
            Err(KeyedError::UnsupportedEnvelopeVersion { supported: 1 })
        );
        let mut bad_name = event("k", b"a");
        bad_name.schema_name = "Bad Name".into();
        assert!(matches!(
            svc.append_generic_event(PID, &bad_name, T0),
            Err(KeyedError::InvalidEnvelope { ref field, .. }) if field == "schemaName"
        ));
        assert!(matches!(
            svc.append_generic_event(PID, &event("k", b""), T0),
            Err(KeyedError::InvalidEnvelope { ref field, .. }) if field == "payload"
        ));
        let big = vec![b'x'; 262_145];
        assert_eq!(
            svc.append_generic_event(PID, &event("k", &big), T0),
            Err(KeyedError::TooLarge {
                limit: 262_144,
                actual: 262_145
            })
        );
        assert_eq!(
            svc.lookup_generic_event("example.audit", "k"),
            Ok(GenericEventLookup::NotFound)
        );
    }

    #[test]
    fn a_secret_on_a_key_miss_is_rejected_and_reserves_nothing() {
        let (_d, _p, mut svc) = file_service();
        let secret = b"token: abcdefgh12345678";
        match svc.append_generic_event(PID, &event("k", secret), T0) {
            Err(KeyedError::SecretDetected {
                field,
                classes,
                count,
                detector_version,
            }) => {
                assert_eq!(field, "payload");
                assert_eq!(classes, vec!["credentialField".to_string()]);
                assert_eq!(count, 1);
                assert_eq!(detector_version, 1);
            }
            other => panic!("expected SecretDetected, got {other:?}"),
        }
        inserted(svc.append_generic_event(PID, &event("k", b"clean"), T0));
    }

    #[test]
    fn detection_counts_only_on_a_key_miss() {
        let (_d, _p, mut svc) = file_service();
        inserted(svc.append_generic_event(PID, &event("k", b"clean"), T0));
        assert!(matches!(
            svc.append_generic_event(PID, &event("k", b"token: abcdefgh12345678"), T0),
            Err(KeyedError::KeyConflict { .. })
        ));
    }

    #[test]
    fn the_generic_path_does_not_use_the_hook_filter_heuristic() {
        // hook/filter.rs rejects every sha256 hex; the v1 detector does not.
        let (_d, _p, mut svc) = file_service();
        let hex = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        inserted(svc.append_generic_event(PID, &event(&format!("task-{hex}"), hex.as_bytes()), T0));
    }

    #[test]
    fn quota_rejects_new_rows_but_never_a_replay_and_forget_frees_bytes() {
        let (_d, _p, mut svc) = file_service();
        svc.set_generic_event_settings(GenericEventServiceSettings {
            project_quota_bytes: Some(10),
            ..Default::default()
        });
        inserted(svc.append_generic_event(PID, &event("a", b"123456"), T0));
        assert_eq!(
            svc.append_generic_event(PID, &event("b", b"123456"), T0),
            Err(KeyedError::Quota {
                limit_bytes: 10,
                used_bytes: 6
            })
        );
        replayed(svc.append_generic_event(PID, &event("a", b"123456"), T0));
        svc.forget_generic_event("example.audit", "a", T0).unwrap();
        inserted(svc.append_generic_event(PID, &event("b", b"123456"), T0));
    }

    #[test]
    fn the_low_disk_floor_rejects_new_rows_but_never_a_replay() {
        let (_d, _p, mut svc) = file_service();
        inserted(svc.append_generic_event(PID, &event("a", b"x"), T0));
        svc.set_free_space_probe(Box::new(FixedFree(Some(1_000))));
        svc.set_generic_event_settings(GenericEventServiceSettings {
            low_disk_floor_bytes: 2_000,
            ..Default::default()
        });
        assert_eq!(
            svc.append_generic_event(PID, &event("b", b"x"), T0),
            Err(KeyedError::LowDisk {
                free_bytes: 1_000,
                floor_bytes: 2_000
            })
        );
        replayed(svc.append_generic_event(PID, &event("a", b"x"), T0));
        svc.set_generic_event_settings(GenericEventServiceSettings {
            low_disk_floor_bytes: 0,
            ..Default::default()
        });
        inserted(svc.append_generic_event(PID, &event("b", b"x"), T0));
        // An unknown free-space figure (no probe on this platform) never rejects.
        svc.set_free_space_probe(Box::new(FixedFree(None)));
        svc.set_generic_event_settings(GenericEventServiceSettings::default());
        inserted(svc.append_generic_event(PID, &event("c", b"x"), T0));
    }

    #[test]
    fn the_default_floor_is_64_mib_and_the_busy_timeout_1_s() {
        let s = GenericEventServiceSettings::default();
        assert_eq!(s.low_disk_floor_bytes, 64 * 1024 * 1024);
        assert_eq!(s.keyed_busy_timeout, Duration::from_secs(1));
        assert_eq!(s.project_quota_bytes, None);
    }

    // ===== lookup =====

    #[test]
    fn lookup_finds_live_rows_and_validates_the_request() {
        let (_d, _p, mut svc) = file_service();
        let receipt = inserted(svc.append_generic_event(PID, &event("k", b"\x00\x01"), T0));
        assert_eq!(
            svc.lookup_generic_event("example.audit", "k"),
            Ok(GenericEventLookup::Found {
                receipt,
                payload: vec![0, 1]
            })
        );
        assert_eq!(
            svc.lookup_generic_event("example.audit", "missing"),
            Ok(GenericEventLookup::NotFound)
        );
        assert!(matches!(
            svc.lookup_generic_event("Bad Name", "k"),
            Err(KeyedError::InvalidRequest { .. })
        ));
        assert!(matches!(
            svc.lookup_generic_event("example.audit", "has space"),
            Err(KeyedError::InvalidRequest { .. })
        ));
    }

    #[test]
    fn a_tampered_row_returns_digest_mismatch() {
        let (_d, _p, mut svc) = file_service();
        inserted(svc.append_generic_event(PID, &event("k", b"original"), T0));
        svc.store()
            .connection()
            .execute("UPDATE generic_events SET payload = x'00'", [])
            .unwrap();
        assert!(matches!(
            svc.lookup_generic_event("example.audit", "k"),
            Err(KeyedError::LookupFailed {
                reason: LookupFailure::DigestMismatch,
                ..
            })
        ));
    }

    #[test]
    fn a_read_only_service_never_vouches_for_a_row() {
        let (_d, path, mut svc) = file_service();
        inserted(svc.append_generic_event(PID, &event("k", b"x"), T0));
        let mut ro =
            KindlingService::open_with_options(&path, &StoreOptions { readonly: true }).unwrap();
        assert_eq!(
            ro.lookup_generic_event("example.audit", "missing"),
            Ok(GenericEventLookup::NotFound)
        );
        assert!(matches!(
            ro.lookup_generic_event("example.audit", "k"),
            Err(KeyedError::LookupFailed {
                reason: LookupFailure::DurabilityUnconfirmed,
                ..
            })
        ));
    }

    #[test]
    fn a_read_only_open_of_a_database_without_the_table_returns_not_found() {
        let (_d, path, svc) = file_service();
        svc.store()
            .connection()
            .execute_batch("DROP TABLE generic_events")
            .unwrap();
        drop(svc);
        let mut ro =
            KindlingService::open_with_options(&path, &StoreOptions { readonly: true }).unwrap();
        assert_eq!(
            ro.lookup_generic_event("example.audit", "k"),
            Ok(GenericEventLookup::NotFound)
        );
    }

    // ===== forget =====

    #[test]
    fn forget_caps_its_busy_wait_by_the_callers_limit() {
        let (_dir, path, mut writer) = file_service();
        inserted(writer.append_generic_event(PID, &event("k", b"x"), T0));
        let external = KindlingService::open(&path).unwrap();
        let external = external.store().connection();
        external.execute_batch("BEGIN IMMEDIATE").unwrap();

        let limit = Duration::from_millis(100);
        let started = Instant::now();
        let result =
            writer.forget_generic_event_with_busy_timeout("example.audit", "k", T0, Some(limit));
        let elapsed = started.elapsed();
        external.execute_batch("ROLLBACK").unwrap();

        assert_eq!(result, Err(KeyedError::StoreBusy));
        assert!(
            elapsed < DEFAULT_KEYED_BUSY_TIMEOUT / 2,
            "forget ignored the caller's busy limit: {elapsed:?}"
        );
        assert!(matches!(
            writer.forget_generic_event("example.audit", "k", T0 + 1),
            Ok(GenericEventForget::Redacted { redacted_at, .. }) if redacted_at == T0 + 1
        ));
    }

    #[test]
    fn forget_tombstones_once_and_a_later_append_is_key_redacted() {
        let (_d, _p, mut svc) = file_service();
        assert_eq!(
            svc.forget_generic_event("example.audit", "k", T0),
            Ok(GenericEventForget::NotFound)
        );
        let e = event("k", b"payload");
        let receipt = inserted(svc.append_generic_event(PID, &e, T0));
        let first = GenericEventForget::Redacted {
            receipt: receipt.clone(),
            redacted_at: T0 + 1,
        };
        assert_eq!(
            svc.forget_generic_event("example.audit", "k", T0 + 1),
            Ok(first.clone())
        );
        assert_eq!(
            svc.forget_generic_event("example.audit", "k", T0 + 2),
            Ok(first),
            "a repeat forget keeps the original redactedAt"
        );
        assert_eq!(
            svc.lookup_generic_event("example.audit", "k"),
            Ok(GenericEventLookup::Redacted {
                receipt: receipt.clone(),
                redacted_at: T0 + 1
            })
        );
        assert_eq!(
            svc.append_generic_event(PID, &e, T0 + 3),
            Err(KeyedError::KeyRedacted {
                existing: Box::new(receipt),
                redacted_at: T0 + 1
            }),
            "even with a matching digest"
        );
        assert!(matches!(
            svc.forget_generic_event("example.audit", "bad key", T0),
            Err(KeyedError::InvalidRequest { .. })
        ));
    }

    // ===== keyed-suspect state and the barrier =====

    #[test]
    fn a_writable_open_is_suspect_until_the_lazy_barrier_runs() {
        let (_d, path, mut svc) = file_service();
        assert!(svc.generic_events_suspect(), "writable open marks suspect");
        let receipt = inserted(svc.append_generic_event(PID, &event("k", b"x"), T0));
        drop(svc);
        // A later process: the first hit runs the barrier, then replays.
        let mut svc = KindlingService::open(&path).unwrap();
        assert!(svc.generic_events_suspect());
        assert_eq!(
            replayed(svc.append_generic_event(PID, &event("k", b"x"), T0)),
            receipt
        );
        assert!(!svc.generic_events_suspect());
    }

    #[test]
    fn ordinary_operations_are_unaffected_while_suspect() {
        let (_d, _p, svc) = file_service();
        assert!(svc.generic_events_suspect());
        let input: kindling_types::ObservationInput = serde_json::from_value(serde_json::json!({
            "kind": "message",
            "content": "ordinary",
            "scopeIds": { "sessionId": "s" }
        }))
        .unwrap();
        svc.append_observation(input, crate::AppendObservationOptions::default())
            .unwrap();
    }

    #[test]
    fn a_commit_error_is_indeterminate_marks_suspect_and_reopens_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        drop(KindlingService::open(&path).unwrap());
        let fail = Arc::new(AtomicBool::new(true));
        let mut svc = hooked_service(&path, fail.clone());
        assert!(matches!(
            svc.append_generic_event(PID, &event("k", b"x"), T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));
        assert!(svc.generic_events_suspect());
        // The hook armed itself again; a reopened connection has no hook.
        fail.store(true, Ordering::SeqCst);
        // The row was rolled back by the failed COMMIT, so the retry inserts.
        inserted(svc.append_generic_event(PID, &event("k", b"x"), T0));
        assert!(
            fail.load(Ordering::SeqCst),
            "the retry ran on a fresh connection"
        );
    }

    #[test]
    fn after_a_commit_error_only_a_completed_checkpoint_clears_suspect() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        let receipt = {
            let mut svc = KindlingService::open(&path).unwrap();
            inserted(svc.append_generic_event(PID, &event("gone", b"g"), T0));
            svc.forget_generic_event("example.audit", "gone", T0)
                .unwrap();
            inserted(svc.append_generic_event(PID, &event("k", b"x"), T0))
        };
        let fail = Arc::new(AtomicBool::new(false));
        let mut svc = hooked_service(&path, fail.clone());
        replayed(svc.append_generic_event(PID, &event("k", b"x"), T0)); // barrier ran
                                                                        // Pin the WAL with a reader, then commit more frames past its snapshot.
        let reader = rusqlite::Connection::open(&path).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM generic_events", [], |r| r.get(0))
            .unwrap();
        inserted(svc.append_generic_event(PID, &event("other", b"y"), T0));
        fail.store(true, Ordering::SeqCst);
        assert!(matches!(
            svc.append_generic_event(PID, &event("k2", b"z"), T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));
        svc.set_generic_event_settings(GenericEventServiceSettings {
            keyed_busy_timeout: Duration::from_millis(50),
            ..Default::default()
        });

        // The checkpoint cannot complete and the write fallback does not count.
        assert!(matches!(
            svc.append_generic_event(PID, &event("k", b"x"), T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));
        assert!(matches!(
            svc.forget_generic_event("example.audit", "k", T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));
        assert!(matches!(
            svc.lookup_generic_event("example.audit", "k"),
            Err(KeyedError::LookupFailed {
                reason: LookupFailure::DurabilityUnconfirmed,
                ..
            })
        ));
        // Tombstone hits are existing rows too.
        assert!(matches!(
            svc.append_generic_event(PID, &event("gone", b"g"), T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));
        assert!(matches!(
            svc.forget_generic_event("example.audit", "gone", T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));
        assert!(matches!(
            svc.lookup_generic_event("example.audit", "gone"),
            Err(KeyedError::LookupFailed {
                reason: LookupFailure::DurabilityUnconfirmed,
                ..
            })
        ));
        // Misses are unaffected.
        assert_eq!(
            svc.lookup_generic_event("example.audit", "missing"),
            Ok(GenericEventLookup::NotFound)
        );
        assert_eq!(
            svc.forget_generic_event("example.audit", "missing", T0),
            Ok(GenericEventForget::NotFound)
        );
        inserted(svc.append_generic_event(PID, &event("fresh", b"w"), T0));
        assert!(svc.generic_events_suspect());
        // A rolled-back miss re-checks; while suspect that is indeterminate.
        svc.keyed.failpoint = Some(Failpoint::ErrorBeforeCommit);
        assert!(matches!(
            svc.append_generic_event(PID, &event("fresh2", b"v"), T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));

        reader.execute_batch("COMMIT").unwrap();
        assert_eq!(
            replayed(svc.append_generic_event(PID, &event("k", b"x"), T0)),
            receipt
        );
        assert!(!svc.generic_events_suspect());
    }

    #[test]
    fn without_an_io_error_the_write_fallback_clears_suspect() {
        let (_d, path, mut svc) = file_service();
        let receipt = inserted(svc.append_generic_event(PID, &event("k", b"x"), T0));
        drop(svc);
        let mut svc = KindlingService::open(&path).unwrap();
        let reader = rusqlite::Connection::open(&path).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM generic_events", [], |r| r.get(0))
            .unwrap();
        // Frames past the reader's snapshot keep the checkpoint from completing.
        svc.store()
            .connection()
            .execute_batch("CREATE TABLE scratch(x); INSERT INTO scratch VALUES (1)")
            .unwrap();
        svc.set_generic_event_settings(GenericEventServiceSettings {
            keyed_busy_timeout: Duration::from_millis(50),
            ..Default::default()
        });
        assert_eq!(
            replayed(svc.append_generic_event(PID, &event("k", b"x"), T0)),
            receipt
        );
        assert!(!svc.generic_events_suspect());
        let conn = svc.store().connection();
        let sync: i64 = conn
            .query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap();
        let busy: i64 = conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            (sync, busy),
            (1, 5000),
            "NORMAL and 5 s restored after the fallback"
        );
        reader.execute_batch("COMMIT").unwrap();
    }

    #[test]
    fn a_panic_in_the_keyed_transaction_is_indeterminate_and_leaves_the_service_usable() {
        let (_d, _p, mut svc) = file_service();
        svc.keyed.failpoint = Some(Failpoint::PanicInTransaction);
        assert!(matches!(
            svc.append_generic_event(PID, &event("k", b"x"), T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));
        assert!(svc.generic_events_suspect());
        inserted(svc.append_generic_event(PID, &event("k", b"x"), T0));
    }

    #[test]
    fn an_error_before_commit_rechecks_and_reports_commit_failed() {
        let (_d, _p, mut svc) = file_service();
        svc.keyed.failpoint = Some(Failpoint::ErrorBeforeCommit);
        assert!(matches!(
            svc.append_generic_event(PID, &event("k", b"x"), T0),
            Err(KeyedError::CommitFailed { .. })
        ));
        assert!(
            !svc.generic_events_suspect(),
            "a rolled-back write is not suspect"
        );
        inserted(svc.append_generic_event(PID, &event("k", b"x"), T0));
        svc.keyed.failpoint = Some(Failpoint::ErrorBeforeCommit);
        assert!(matches!(
            svc.forget_generic_event("example.audit", "k", T0),
            Err(KeyedError::CommitFailed { .. })
        ));
    }

    #[test]
    fn a_held_write_lock_gives_store_busy() {
        let (_d, path, mut svc) = file_service();
        inserted(svc.append_generic_event(PID, &event("k", b"x"), T0));
        svc.set_generic_event_settings(GenericEventServiceSettings {
            keyed_busy_timeout: Duration::from_millis(50),
            ..Default::default()
        });
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        assert_eq!(
            svc.append_generic_event(PID, &event("new", b"x"), T0),
            Err(KeyedError::StoreBusy)
        );
        assert_eq!(
            svc.forget_generic_event("example.audit", "k", T0),
            Err(KeyedError::StoreBusy)
        );
        other.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn disk_full_before_commit_is_low_disk() {
        let (_d, _p, mut svc) = file_service();
        inserted(svc.append_generic_event(PID, &event("seed", b"x"), T0));
        let pages: i64 = svc
            .store()
            .connection()
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        svc.store()
            .connection()
            .execute_batch(&format!("PRAGMA max_page_count = {pages}"))
            .unwrap();
        assert!(matches!(
            svc.append_generic_event(PID, &event("big", &vec![b'x'; 200_000]), T0),
            Err(KeyedError::LowDisk { .. })
        ));
    }

    // ===== verifier repairs (KINTEG-015b cycle 1) =====

    #[test]
    fn a_read_only_service_refuses_keyed_writes_and_never_vouches() {
        let (_d, path, mut svc) = file_service();
        inserted(svc.append_generic_event(PID, &event("k", b"x"), T0));
        inserted(svc.append_generic_event(PID, &event("t", b"y"), T0));
        svc.forget_generic_event("example.audit", "t", T0).unwrap();
        let mut ro =
            KindlingService::open_with_options(&path, &StoreOptions { readonly: true }).unwrap();
        assert!(
            ro.generic_events_suspect(),
            "a read-only service is never confirmed"
        );
        for (key, payload) in [("k", b"x"), ("t", b"y"), ("missing", b"z")] {
            assert!(
                matches!(
                    ro.append_generic_event(PID, &event(key, payload), T0),
                    Err(KeyedError::CommitFailed { .. })
                ),
                "append {key}"
            );
            assert!(
                matches!(
                    ro.forget_generic_event("example.audit", key, T0),
                    Err(KeyedError::CommitFailed { .. })
                ),
                "forget {key}"
            );
        }
    }

    #[test]
    fn a_checkpoint_error_counts_as_an_io_error_and_keeps_suspect() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        {
            let mut svc = KindlingService::open(&path).unwrap();
            inserted(svc.append_generic_event(PID, &event("k", b"x"), T0));
        }
        let mut conn = kindling_store::open_database(&path, &StoreOptions::default()).unwrap();
        conn.authorizer(Some(|ctx: rusqlite::hooks::AuthContext<'_>| {
            match ctx.action {
                rusqlite::hooks::AuthAction::Pragma { pragma_name, .. }
                    if pragma_name.eq_ignore_ascii_case("wal_checkpoint") =>
                {
                    rusqlite::hooks::Authorization::Deny
                }
                _ => rusqlite::hooks::Authorization::Allow,
            }
        }))
        .unwrap();
        let mut svc = KindlingService::new(SqliteKindlingStore::from_connection_at(
            conn,
            &path,
            &StoreOptions::default(),
        ));
        assert!(matches!(
            svc.append_generic_event(PID, &event("k", b"x"), T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));
        assert!(matches!(
            svc.lookup_generic_event("example.audit", "k"),
            Err(KeyedError::LookupFailed {
                reason: LookupFailure::DurabilityUnconfirmed,
                ..
            })
        ));
        assert!(svc.generic_events_suspect());
    }

    #[test]
    fn a_pending_reopen_keeps_the_service_suspect() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        {
            let mut svc = KindlingService::open(&path).unwrap();
            inserted(svc.append_generic_event(PID, &event("k", b"x"), T0));
        }
        // No known path, so the reopen after a COMMIT error stays pending.
        let mut conn = kindling_store::open_database(&path, &StoreOptions::default()).unwrap();
        let fail = Arc::new(AtomicBool::new(false));
        let hook = fail.clone();
        conn.commit_hook(Some(move || hook.swap(false, Ordering::SeqCst)))
            .unwrap();
        let mut svc = KindlingService::new(SqliteKindlingStore::from_connection(conn));
        replayed(svc.append_generic_event(PID, &event("k", b"x"), T0));
        fail.store(true, Ordering::SeqCst);
        assert!(matches!(
            svc.append_generic_event(PID, &event("new", b"n"), T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));
        assert!(matches!(
            svc.append_generic_event(PID, &event("k", b"x"), T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));
        assert!(svc.generic_events_suspect());
    }

    #[test]
    fn the_barrier_backfills_recovered_wal_frames_before_answering() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let crashed = dir.path().join("crashed");
        let main_only = dir.path().join("main-only");
        for d in [&live, &crashed, &main_only] {
            std::fs::create_dir_all(d).unwrap();
        }
        let mut writer = KindlingService::open(&live.join("k.db")).unwrap();
        let receipt = inserted(writer.append_generic_event(PID, &event("k", b"x"), T0));
        // The writer stays open, so its frames are still in the WAL: copy the
        // database and WAL as a crash would leave them.
        let wal = live.join("k.db-wal");
        assert!(
            std::fs::metadata(&wal).unwrap().len() > 0,
            "frames in the WAL"
        );
        std::fs::copy(live.join("k.db"), crashed.join("k.db")).unwrap();
        std::fs::copy(&wal, crashed.join("k.db-wal")).unwrap();
        let rows_in_main_file = |db: &Path| -> i64 {
            let copy = main_only.join("k.db");
            let _ = std::fs::remove_file(&copy);
            std::fs::copy(db, &copy).unwrap();
            let probe = rusqlite::Connection::open(&copy).unwrap();
            probe
                .query_row("SELECT COUNT(*) FROM generic_events", [], |r| r.get(0))
                .unwrap_or(0)
        };
        assert_eq!(
            rows_in_main_file(&crashed.join("k.db")),
            0,
            "before the barrier the row lives only in the WAL"
        );
        drop(writer);

        let mut svc = KindlingService::open(&crashed.join("k.db")).unwrap();
        assert!(svc.generic_events_suspect());
        assert_eq!(
            replayed(svc.append_generic_event(PID, &event("k", b"x"), T0)),
            receipt
        );
        assert_eq!(
            rows_in_main_file(&crashed.join("k.db")),
            1,
            "the barrier backfilled the main file before the replay was answered"
        );
    }

    // ===== council repairs (KINTEG-015b cycle 2) =====

    #[test]
    fn a_missing_usage_row_cannot_satisfy_the_write_fallback() {
        let (_d, path, mut svc) = file_service();
        inserted(svc.append_generic_event(PID, &event("k", b"x"), T0));
        drop(svc);
        // A foreign tool or corruption removed the usage row.
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("DELETE FROM generic_event_usage")
            .unwrap();
        let mut svc = KindlingService::open(&path).unwrap();
        let reader = rusqlite::Connection::open(&path).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM generic_events", [], |r| r.get(0))
            .unwrap();
        // Frames past the reader's snapshot keep the checkpoint from completing.
        svc.store()
            .connection()
            .execute_batch("CREATE TABLE scratch(x); INSERT INTO scratch VALUES (1)")
            .unwrap();
        svc.set_generic_event_settings(GenericEventServiceSettings {
            keyed_busy_timeout: Duration::from_millis(50),
            ..Default::default()
        });
        assert!(matches!(
            svc.append_generic_event(PID, &event("k", b"x"), T0),
            Err(KeyedError::CommitIndeterminate { .. })
        ));
        assert!(
            svc.generic_events_suspect(),
            "a fallback that wrote nothing confirms nothing"
        );
        reader.execute_batch("COMMIT").unwrap();
        replayed(svc.append_generic_event(PID, &event("k", b"x"), T0));
    }
}
