//! SQLite-backed kindling store.
//!
//! Mirrors `SqliteKindlingStore` in
//! `packages/kindling-store-sqlite/src/store/sqlite.ts` method-for-method.
//! FTS index sync happens automatically via the triggers defined in the
//! schema contract; no method here touches the FTS tables directly.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::types::Value as SqlValue;
use rusqlite::{named_params, params_from_iter, Connection, OptionalExtension};

use kindling_types::{
    Capsule, CapsuleStatus, CapsuleType, Observation, ObservationKind, Pin, PinTargetType,
    ScopeIds, Summary, Timestamp,
};

use crate::db::{open_database_with_busy_timeout, open_in_memory, StoreOptions};
use crate::error::{StoreError, StoreResult};

/// Evidence snippet with context. Mirrors `EvidenceSnippet` in the TS store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceSnippet {
    pub observation_id: String,
    pub snippet: String,
    pub kind: ObservationKind,
}

/// Default maximum snippet length used by [`SqliteKindlingStore::get_evidence_snippets`]
/// callers that have no opinion (matches the TS default parameter).
pub const DEFAULT_SNIPPET_MAX_CHARS: usize = 200;

/// Open `session` capsules eligible for abandoned-capsule recovery, with their
/// last-activity time: the newest of `opened_at`, the newest observation in
/// the capsule's session, and the newest observation attached to the capsule.
/// Scalar `MAX` returns NULL when any argument is NULL, so each subquery falls
/// back to `opened_at`.
///
/// Only capsules opened by the Claude Code hooks are eligible: `:intent` is
/// always bound to [`kindling_types::CLAUDE_CODE_SESSION_INTENT`]. Editor, SDK
/// and CLI capsules have other intents and are never listed.
const SESSION_CAPSULE_ACTIVITY_SQL: &str = "
    SELECT c.id AS id,
           MAX(
             c.opened_at,
             COALESCE((SELECT MAX(o.ts) FROM observations o
                       WHERE o.session_id = c.session_id), c.opened_at),
             COALESCE((SELECT MAX(o.ts) FROM capsule_observations co
                       JOIN observations o ON o.id = co.observation_id
                       WHERE co.capsule_id = c.id), c.opened_at)
           ) AS last_activity
    FROM capsules c
    WHERE c.status = 'open' AND c.type = 'session' AND c.intent = :intent";

/// SQLite-based kindling store.
pub struct SqliteKindlingStore {
    conn: Connection,
    /// Where `conn` was opened from, so a keyed COMMIT-step error can reopen
    /// in place. `None` for in-memory and caller-supplied connections.
    reopen: Option<(PathBuf, StoreOptions)>,
}

impl SqliteKindlingStore {
    /// Open (and initialize if fresh) the database at `path`.
    pub fn open(path: &Path) -> StoreResult<Self> {
        Self::open_with_options(path, &StoreOptions::default())
    }

    /// Open the database at `path` with explicit options.
    pub fn open_with_options(path: &Path, options: &StoreOptions) -> StoreResult<Self> {
        Self::open_with_budget(path, options, None)
    }

    /// Open a keyed caller's project within its remaining SQLite busy-wait
    /// budget. The connection uses the ordinary timeout once opened.
    #[doc(hidden)]
    pub fn open_with_busy_timeout(
        path: &Path,
        options: &StoreOptions,
        busy: Duration,
    ) -> StoreResult<Self> {
        Self::open_with_budget(path, options, Some(busy))
    }

    fn open_with_budget(
        path: &Path,
        options: &StoreOptions,
        busy: Option<Duration>,
    ) -> StoreResult<Self> {
        Ok(Self {
            conn: open_database_with_busy_timeout(path, options, busy)?,
            reopen: Some((path.to_path_buf(), options.clone())),
        })
    }

    /// Open a fresh in-memory store (test/scratch use).
    pub fn open_in_memory() -> StoreResult<Self> {
        Ok(Self {
            conn: open_in_memory()?,
            reopen: None,
        })
    }

    /// Wrap an already-configured connection (advanced use).
    pub fn from_connection(conn: Connection) -> Self {
        Self { conn, reopen: None }
    }

    /// Wrap an already-configured connection opened from `path`, so
    /// [`Self::reopen_in_place`] can replace it (tests that install SQLite
    /// hooks on the connection first).
    #[doc(hidden)]
    pub fn from_connection_at(conn: Connection, path: &Path, options: &StoreOptions) -> Self {
        Self {
            conn,
            reopen: Some((path.to_path_buf(), options.clone())),
        }
    }

    /// Replace the connection with a freshly opened and configured one on the
    /// same file. Used after a keyed COMMIT-step error, so no later request
    /// runs on a connection whose state the failure may have left unknown.
    /// On error the old connection is kept.
    #[doc(hidden)]
    pub fn reopen_in_place(&mut self) -> StoreResult<()> {
        self.reopen_with_budget(None)
    }

    /// Replace the keyed writer's connection within its remaining SQLite
    /// busy-wait budget. Restore the ordinary timeout on success.
    #[doc(hidden)]
    pub fn reopen_in_place_with_timeout(&mut self, busy: Duration) -> StoreResult<()> {
        self.reopen_with_budget(Some(busy))
    }

    fn reopen_with_budget(&mut self, busy: Option<Duration>) -> StoreResult<()> {
        let Some((path, options)) = &self.reopen else {
            return Err(StoreError::Io(std::io::Error::other(
                "this store has no file path to reopen",
            )));
        };
        self.conn = open_database_with_busy_timeout(path, options, busy)?;
        Ok(())
    }

    /// Whether the connection is read-only.
    #[doc(hidden)]
    pub fn is_readonly(&self) -> bool {
        self.conn.is_readonly(rusqlite::MAIN_DB).unwrap_or(true)
    }

    /// The file this store was opened from, when known.
    #[doc(hidden)]
    pub fn db_path(&self) -> Option<&Path> {
        self.reopen.as_ref().map(|(path, _)| path.as_path())
    }

    /// Borrow the underlying connection (e.g. for the retrieval provider).
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    // ===== WRITE PATH =====

    /// Insert an observation if its id is not already present. FTS sync happens
    /// automatically via triggers.
    ///
    /// Uses `INSERT OR IGNORE` (id-conflict → no-op), making replay idempotent:
    /// an observation whose id already exists is left untouched, so a spool
    /// replay after a crash cannot store a duplicate or overwrite the stored
    /// row. Returns `true` when a NEW row was written and `false` when the id
    /// already existed and the insert was ignored.
    pub fn insert_observation(&self, observation: &Observation) -> StoreResult<bool> {
        let changes = self.conn.execute(
            "INSERT OR IGNORE INTO observations (
               id, kind, content, provenance, ts, scope_ids, redacted,
               session_id, repo_id, agent_id, user_id
             ) VALUES (
               :id, :kind, :content, :provenance, :ts, :scope_ids, :redacted,
               :session_id, :repo_id, :agent_id, :user_id
             )",
            named_params! {
                ":id": observation.id,
                ":kind": observation_kind_to_str(observation.kind),
                ":content": observation.content,
                ":provenance": serde_json::to_string(&observation.provenance)?,
                ":ts": observation.ts,
                ":scope_ids": serde_json::to_string(&observation.scope_ids)?,
                ":redacted": observation.redacted,
                ":session_id": observation.scope_ids.session_id,
                ":repo_id": observation.scope_ids.repo_id,
                ":agent_id": observation.scope_ids.agent_id,
                ":user_id": observation.scope_ids.user_id,
            },
        )?;
        Ok(changes > 0)
    }

    /// Create a new capsule.
    pub fn create_capsule(&self, capsule: &Capsule) -> StoreResult<()> {
        self.conn.execute(
            "INSERT INTO capsules (
               id, type, intent, status, opened_at, closed_at, scope_ids,
               session_id, repo_id, agent_id, user_id
             ) VALUES (
               :id, :type, :intent, :status, :opened_at, :closed_at, :scope_ids,
               :session_id, :repo_id, :agent_id, :user_id
             )",
            named_params! {
                ":id": capsule.id,
                ":type": capsule_type_to_str(capsule.kind),
                ":intent": capsule.intent,
                ":status": capsule_status_to_str(capsule.status),
                ":opened_at": capsule.opened_at,
                ":closed_at": capsule.closed_at,
                ":scope_ids": serde_json::to_string(&capsule.scope_ids)?,
                ":session_id": capsule.scope_ids.session_id,
                ":repo_id": capsule.scope_ids.repo_id,
                ":agent_id": capsule.scope_ids.agent_id,
                ":user_id": capsule.scope_ids.user_id,
            },
        )?;
        Ok(())
    }

    /// Close a capsule: set status to `closed` and stamp `closed_at`
    /// (defaults to now). Errors if the capsule is missing or already closed.
    /// When `summary_id` is given, validates that the summary exists for this
    /// capsule.
    pub fn close_capsule(
        &self,
        capsule_id: &str,
        closed_at: Option<Timestamp>,
        summary_id: Option<&str>,
    ) -> StoreResult<()> {
        // Validate the summary BEFORE mutating status so a failed close leaves
        // the capsule open with `closed_at` unchanged. Otherwise the UPDATE
        // would commit and we would still return SummaryNotFound, leaving the
        // capsule closed against a summary that does not exist.
        if let Some(summary_id) = summary_id {
            let exists: Option<String> = self
                .conn
                .query_row(
                    "SELECT id FROM summaries WHERE id = ?1 AND capsule_id = ?2",
                    [summary_id, capsule_id],
                    |row| row.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(StoreError::SummaryNotFound {
                    summary_id: summary_id.to_string(),
                    capsule_id: capsule_id.to_string(),
                });
            }
        }

        let changes = self.conn.execute(
            "UPDATE capsules
             SET status = 'closed', closed_at = :closed_at
             WHERE id = :id AND status = 'open'",
            named_params! {
                ":id": capsule_id,
                ":closed_at": closed_at.unwrap_or_else(now_ms),
            },
        )?;
        if changes == 0 {
            return Err(StoreError::CapsuleNotOpen(capsule_id.to_string()));
        }
        Ok(())
    }

    /// Attach an observation to a capsule, appending at the next `seq` to
    /// keep deterministic ordering.
    ///
    /// Idempotent on `(capsule_id, observation_id)`: re-attaching the same
    /// observation to the same capsule is a no-op (`INSERT OR IGNORE` against
    /// the composite primary key), so replaying a deduplicated observation
    /// cannot error or create a duplicate link / a gap in `seq`.
    ///
    /// Concurrency note: the `SELECT MAX(seq)` then `INSERT` pair is NOT a
    /// single atomic statement. It is only race-free because every caller is
    /// serialized by the per-project service mutex (one writer at a time, the
    /// daemon's single-writer rule). If that serialization is ever loosened
    /// (finer-grained locking, a connection pool, direct concurrent store
    /// access), two concurrent attaches to the same capsule could read the same
    /// `MAX(seq)` and collide — wrap this read+write in a transaction (or use a
    /// single `INSERT ... SELECT`) before relaxing the mutex granularity.
    pub fn attach_observation_to_capsule(
        &self,
        capsule_id: &str,
        observation_id: &str,
    ) -> StoreResult<()> {
        let next_seq: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(seq), -1) + 1 FROM capsule_observations WHERE capsule_id = ?1",
            [capsule_id],
            |row| row.get(0),
        )?;
        self.conn.execute(
            "INSERT OR IGNORE INTO capsule_observations (capsule_id, observation_id, seq)
             VALUES (?1, ?2, ?3)",
            (capsule_id, observation_id, next_seq),
        )?;
        Ok(())
    }

    /// Insert a summary. FTS sync happens automatically via triggers.
    pub fn insert_summary(&self, summary: &Summary) -> StoreResult<()> {
        self.conn.execute(
            "INSERT INTO summaries (
               id, capsule_id, content, confidence, created_at, evidence_refs
             ) VALUES (:id, :capsule_id, :content, :confidence, :created_at, :evidence_refs)",
            named_params! {
                ":id": summary.id,
                ":capsule_id": summary.capsule_id,
                ":content": summary.content,
                ":confidence": summary.confidence,
                ":created_at": summary.created_at,
                ":evidence_refs": serde_json::to_string(&summary.evidence_refs)?,
            },
        )?;
        Ok(())
    }

    /// Insert a pin.
    pub fn insert_pin(&self, pin: &Pin) -> StoreResult<()> {
        self.conn.execute(
            "INSERT INTO pins (
               id, target_type, target_id, reason, created_at, expires_at, scope_ids,
               session_id, repo_id, agent_id, user_id
             ) VALUES (
               :id, :target_type, :target_id, :reason, :created_at, :expires_at, :scope_ids,
               :session_id, :repo_id, :agent_id, :user_id
             )",
            named_params! {
                ":id": pin.id,
                ":target_type": pin_target_type_to_str(pin.target_type),
                ":target_id": pin.target_id,
                ":reason": pin.reason,
                ":created_at": pin.created_at,
                ":expires_at": pin.expires_at,
                ":scope_ids": serde_json::to_string(&pin.scope_ids)?,
                ":session_id": pin.scope_ids.session_id,
                ":repo_id": pin.scope_ids.repo_id,
                ":agent_id": pin.scope_ids.agent_id,
                ":user_id": pin.scope_ids.user_id,
            },
        )?;
        Ok(())
    }

    /// Delete a pin. Errors if the pin does not exist.
    pub fn delete_pin(&self, pin_id: &str) -> StoreResult<()> {
        let changes = self
            .conn
            .execute("DELETE FROM pins WHERE id = ?1", [pin_id])?;
        if changes == 0 {
            return Err(StoreError::PinNotFound(pin_id.to_string()));
        }
        Ok(())
    }

    /// Active (non-expired) pins, optionally filtered by scope, newest first.
    /// `now` defaults to the current time.
    pub fn list_active_pins(
        &self,
        scope: Option<&ScopeIds>,
        now: Option<Timestamp>,
    ) -> StoreResult<Vec<Pin>> {
        let mut sql = String::from(
            "SELECT id, target_type, target_id, reason, created_at, expires_at, scope_ids
             FROM pins
             WHERE (expires_at IS NULL OR expires_at > ?)",
        );
        let mut params: Vec<SqlValue> = vec![SqlValue::Integer(now.unwrap_or_else(now_ms))];
        if let Some(scope) = scope {
            push_scope_filters(&mut sql, &mut params, scope);
        }
        sql.push_str(" ORDER BY created_at DESC");

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params), |row| {
            Ok(RawPin {
                id: row.get(0)?,
                target_type: row.get(1)?,
                target_id: row.get(2)?,
                reason: row.get(3)?,
                created_at: row.get(4)?,
                expires_at: row.get(5)?,
                scope_ids: row.get(6)?,
            })
        })?;

        rows.map(|row| row.map_err(StoreError::from).and_then(RawPin::into_pin))
            .collect()
    }

    /// Redact an observation: replace content with `[redacted]` and set the
    /// redacted flag. The FTS update trigger drops it from the index.
    ///
    /// Redacting an already-redacted observation is a no-op that succeeds; it
    /// does not touch the row, so no trigger fires. Only an id that matches no
    /// observation is an error ([`StoreError::ObservationNotFound`]).
    pub fn redact_observation(&self, observation_id: &str) -> StoreResult<()> {
        let changes = self.conn.execute(
            "UPDATE observations SET content = '[redacted]', redacted = 1
              WHERE id = ?1 AND redacted = 0",
            [observation_id],
        )?;
        if changes == 0 {
            let exists: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM observations WHERE id = ?1)",
                [observation_id],
                |row| row.get(0),
            )?;
            if !exists {
                return Err(StoreError::ObservationNotFound(observation_id.to_string()));
            }
        }
        Ok(())
    }

    /// Run `f` inside a transaction: commits on `Ok`, rolls back on `Err`.
    pub fn transaction<T>(&self, f: impl FnOnce(&Self) -> StoreResult<T>) -> StoreResult<T> {
        let tx = self.conn.unchecked_transaction()?;
        match f(self) {
            Ok(value) => {
                tx.commit()?;
                Ok(value)
            }
            Err(err) => Err(err), // tx dropped here → rollback
        }
    }

    // ===== READ PATH =====

    /// Most recently opened capsule with status `open` for a session.
    pub fn get_open_capsule_for_session(&self, session_id: &str) -> StoreResult<Option<Capsule>> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, type, intent, status, opened_at, closed_at, scope_ids
                 FROM capsules
                 WHERE status = 'open' AND session_id = ?1
                 ORDER BY opened_at DESC
                 LIMIT 1",
                [session_id],
                RawCapsule::from_row,
            )
            .optional()?;
        match raw {
            None => Ok(None),
            Some(raw) => Ok(Some(self.hydrate_capsule(raw)?)),
        }
    }

    /// Capsule by ID, with its ordered observation IDs.
    pub fn get_capsule(&self, capsule_id: &str) -> StoreResult<Option<Capsule>> {
        let raw = self
            .conn
            .query_row(
                "SELECT id, type, intent, status, opened_at, closed_at, scope_ids
                 FROM capsules
                 WHERE id = ?1",
                [capsule_id],
                RawCapsule::from_row,
            )
            .optional()?;
        match raw {
            None => Ok(None),
            Some(raw) => Ok(Some(self.hydrate_capsule(raw)?)),
        }
    }

    /// Latest summary for a capsule, if any. A redacted summary (GH-365) is
    /// returned with its `[redacted]` content.
    pub fn get_latest_summary_for_capsule(&self, capsule_id: &str) -> StoreResult<Option<Summary>> {
        self.conn
            .query_row(
                "SELECT id, capsule_id, content, confidence, created_at, evidence_refs
                 FROM summaries
                 WHERE capsule_id = ?1
                 ORDER BY created_at DESC
                 LIMIT 1",
                [capsule_id],
                RawSummary::from_row,
            )
            .optional()?
            .map(RawSummary::into_summary)
            .transpose()
    }

    /// Latest summary across every capsule in a scope, newest `created_at`
    /// first. Joins `summaries` to `capsules` and filters by the denormalized
    /// scope columns (the same set [`push_scope_filters`] understands).
    ///
    /// Ports the PreCompact query in
    /// `plugins/kindling-claude-code/hooks/pre-compact.js`:
    ///
    /// ```sql
    /// SELECT s.content, s.confidence FROM summaries s
    ///   JOIN capsules c ON s.capsule_id = c.id
    ///   WHERE c.repo_id = ?
    ///   ORDER BY s.created_at DESC LIMIT 1
    /// ```
    ///
    /// The Node hook filters on `repo_id` only; this method accepts a full
    /// [`ScopeIds`] and applies a filter for each dimension that is set (so a
    /// repo-only scope reproduces the Node behaviour exactly).
    ///
    /// Redacted summaries (GH-365) are skipped, so the next newest one is
    /// returned instead.
    pub fn latest_summary_for_scope(
        &self,
        scope: Option<&ScopeIds>,
    ) -> StoreResult<Option<Summary>> {
        let mut sql = format!(
            "SELECT s.id, s.capsule_id, s.content, s.confidence, s.created_at, s.evidence_refs
             FROM summaries s
             JOIN capsules c ON s.capsule_id = c.id
             WHERE {}",
            summary_unredacted_sql(&self.conn, "s"),
        );
        let mut params: Vec<SqlValue> = Vec::new();
        if let Some(scope) = scope {
            // Scope columns live on `capsules`; qualify them to avoid ambiguity.
            push_scope_filters_prefixed(&mut sql, &mut params, scope, "c.");
        }
        sql.push_str(" ORDER BY s.created_at DESC LIMIT 1");

        let mut stmt = self.conn.prepare(&sql)?;
        stmt.query_row(params_from_iter(params), RawSummary::from_row)
            .optional()?
            .map(RawSummary::into_summary)
            .transpose()
    }

    /// Summary of the most recently summarized **closed** capsule in `scope`:
    /// the retrieval contract's "current summary" tier.
    ///
    /// Each scope dimension that is set filters the capsule's denormalized
    /// scope column, as pins and provider candidates are filtered; an empty
    /// scope matches every capsule. Open capsules are skipped. The newest
    /// `created_at` wins, and equal timestamps break on the larger summary
    /// `id`, so the choice never depends on insertion order.
    ///
    /// This runs on every `retrieve`, so it avoids paying for every capsule
    /// in scope. Without a session, it first probes the
    /// [`CURRENT_SUMMARY_PROBE`] newest summaries and seeks each one's
    /// capsule. Only when none of them is in scope does it fall back to the
    /// capsule-driven query. Both steps use the same total order, so the
    /// result is the same as the capsule-driven query alone. A session scope
    /// already seeks `idx_caps_status_session`, so it skips the probe.
    ///
    /// Redacted summaries (GH-365) are never returned: the next newest
    /// unredacted summary in scope is, if there is one. The probe filters
    /// them inside its subquery, so it still reads the newest
    /// [`CURRENT_SUMMARY_PROBE`] unredacted summaries.
    pub fn latest_closed_summary_for_scope(
        &self,
        scope: &ScopeIds,
    ) -> StoreResult<Option<Summary>> {
        if scope.session_id.is_none() {
            if let Some(summary) = self.query_latest_closed_summary(scope, true)? {
                return Ok(Some(summary));
            }
        }
        self.query_latest_closed_summary(scope, false)
    }

    /// Id of the summary [`Self::latest_closed_summary_for_scope`] would
    /// return if redacted summaries were not skipped. Retrieval uses it only
    /// when a redacted summary is pinned: if that summary is the newest in
    /// scope, the current-summary tier stays empty, as for any pinned current
    /// summary (#351), instead of falling back (GH-365).
    pub fn latest_closed_summary_id_including_redacted(
        &self,
        scope: &ScopeIds,
    ) -> StoreResult<Option<String>> {
        if scope.session_id.is_none() {
            if let Some(summary) = self.query_closed_summary(scope, true, "1 = 1")? {
                return Ok(Some(summary.id));
            }
        }
        Ok(self
            .query_closed_summary(scope, false, "1 = 1")?
            .map(|summary| summary.id))
    }

    fn query_latest_closed_summary(
        &self,
        scope: &ScopeIds,
        probe: bool,
    ) -> StoreResult<Option<Summary>> {
        let unredacted = summary_unredacted_sql(&self.conn, if probe { "summaries" } else { "s" });
        self.query_closed_summary(scope, probe, &unredacted)
    }

    fn query_closed_summary(
        &self,
        scope: &ScopeIds,
        probe: bool,
        unredacted: &str,
    ) -> StoreResult<Option<Summary>> {
        let (sql, params) = latest_closed_summary_sql(scope, probe, unredacted);
        let mut stmt = self.conn.prepare(&sql)?;
        stmt.query_row(params_from_iter(params), RawSummary::from_row)
            .optional()?
            .map(RawSummary::into_summary)
            .transpose()
    }

    /// Summary by ID. A redacted summary (GH-365) is returned too, with its
    /// `[redacted]` content; [`Self::get_unredacted_summary_by_id`] skips it.
    pub fn get_summary_by_id(&self, summary_id: &str) -> StoreResult<Option<Summary>> {
        self.conn
            .query_row(
                "SELECT id, capsule_id, content, confidence, created_at, evidence_refs
                 FROM summaries
                 WHERE id = ?1",
                [summary_id],
                RawSummary::from_row,
            )
            .optional()?
            .map(RawSummary::into_summary)
            .transpose()
    }

    /// Summary by ID, or `None` when it is absent or redacted (GH-365). Pins
    /// resolve through this, so a pinned redacted summary is never injected.
    pub fn get_unredacted_summary_by_id(&self, summary_id: &str) -> StoreResult<Option<Summary>> {
        let sql = format!(
            "SELECT id, capsule_id, content, confidence, created_at, evidence_refs
             FROM summaries s
             WHERE s.id = ?1 AND {}",
            summary_unredacted_sql(&self.conn, "s"),
        );
        self.conn
            .query_row(&sql, [summary_id], RawSummary::from_row)
            .optional()?
            .map(RawSummary::into_summary)
            .transpose()
    }

    /// Observation by ID.
    pub fn get_observation_by_id(&self, observation_id: &str) -> StoreResult<Option<Observation>> {
        self.conn
            .query_row(
                "SELECT id, kind, content, provenance, ts, scope_ids, redacted
                 FROM observations
                 WHERE id = ?1",
                [observation_id],
                RawObservation::from_row,
            )
            .optional()?
            .map(RawObservation::into_observation)
            .transpose()
    }

    /// Non-redacted observations linked to `capsule_id`, in capsule order
    /// (`capsule_observations.seq` ascending), keeping only the most recent
    /// `limit` links. Used to build the closing digest (SUMM-002).
    pub fn capsule_observations_recent(
        &self,
        capsule_id: &str,
        limit: u32,
    ) -> StoreResult<Vec<Observation>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, content, provenance, ts, scope_ids, redacted FROM (
               SELECT o.id, o.kind, o.content, o.provenance, o.ts, o.scope_ids,
                      o.redacted, co.seq
                 FROM capsule_observations co
                 JOIN observations o ON o.id = co.observation_id
                WHERE co.capsule_id = ?1 AND o.redacted = 0
                ORDER BY co.seq DESC, o.id DESC
                LIMIT ?2
             )
             ORDER BY seq ASC, id ASC",
        )?;
        let rows = stmt.query_map((capsule_id, i64::from(limit)), RawObservation::from_row)?;
        rows.map(|row| {
            row.map_err(StoreError::from)
                .and_then(RawObservation::into_observation)
        })
        .collect()
    }

    /// Non-redacted observations filtered by scope and time range, newest
    /// first, capped at `limit` (TS default is 100).
    pub fn query_observations(
        &self,
        scope: Option<&ScopeIds>,
        from_ts: Option<Timestamp>,
        to_ts: Option<Timestamp>,
        limit: u32,
    ) -> StoreResult<Vec<Observation>> {
        let mut sql = String::from(
            "SELECT id, kind, content, provenance, ts, scope_ids, redacted
             FROM observations
             WHERE redacted = 0",
        );
        let mut params: Vec<SqlValue> = Vec::new();
        if let Some(scope) = scope {
            push_scope_filters(&mut sql, &mut params, scope);
        }
        if let Some(from_ts) = from_ts {
            sql.push_str(" AND ts >= ?");
            params.push(SqlValue::Integer(from_ts));
        }
        if let Some(to_ts) = to_ts {
            sql.push_str(" AND ts <= ?");
            params.push(SqlValue::Integer(to_ts));
        }
        sql.push_str(" ORDER BY ts DESC LIMIT ?");
        params.push(SqlValue::Integer(i64::from(limit)));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params), RawObservation::from_row)?;
        rows.map(|row| {
            row.map_err(StoreError::from)
                .and_then(RawObservation::into_observation)
        })
        .collect()
    }

    /// Non-redacted observations for `scope`, newest first, capped at `limit`,
    /// for injected recent-activity context.
    ///
    /// The same as [`Self::query_observations`] without time bounds, except
    /// that observations whose provenance `sourceEvent` is `recovery-close`
    /// (the notes written when the daemon closes an abandoned session capsule)
    /// are skipped, so they never crowd out real activity.
    pub fn recent_observations_for_context(
        &self,
        scope: &ScopeIds,
        limit: u32,
    ) -> StoreResult<Vec<Observation>> {
        let mut sql = String::from(
            "SELECT id, kind, content, provenance, ts, scope_ids, redacted
             FROM observations
             WHERE redacted = 0
               AND COALESCE(json_extract(provenance, '$.sourceEvent'), '') <> 'recovery-close'",
        );
        let mut params: Vec<SqlValue> = Vec::new();
        push_scope_filters(&mut sql, &mut params, scope);
        sql.push_str(" ORDER BY ts DESC LIMIT ?");
        params.push(SqlValue::Integer(i64::from(limit)));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params), RawObservation::from_row)?;
        rows.map(|row| {
            row.map_err(StoreError::from)
                .and_then(RawObservation::into_observation)
        })
        .collect()
    }

    /// Open Claude Code hook `session` capsules (intent
    /// [`kindling_types::CLAUDE_CODE_SESSION_INTENT`]) whose last activity is
    /// before `cutoff`, oldest
    /// activity first (ties by id), at most `limit` of them. Each entry is the
    /// capsule id and its last-activity time.
    ///
    /// Last activity is the newest of the capsule's `opened_at`, the newest
    /// observation carrying the capsule's `session_id` (one seek on
    /// `idx_obs_session_ts`), and the newest observation attached to the
    /// capsule (a seek on the `capsule_observations` key). Redacted observations
    /// still count as activity.
    pub fn abandoned_session_capsules(
        &self,
        cutoff: Timestamp,
        limit: u32,
    ) -> StoreResult<Vec<(String, Timestamp)>> {
        let sql = format!(
            "SELECT id, last_activity FROM ({SESSION_CAPSULE_ACTIVITY_SQL})
             WHERE last_activity < :cutoff
             ORDER BY last_activity ASC, id ASC
             LIMIT :limit"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(
            named_params! {
                ":intent": kindling_types::CLAUDE_CODE_SESSION_INTENT,
                ":cutoff": cutoff,
                ":limit": i64::from(limit),
            },
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Timestamp>(1)?)),
        )?;
        rows.map(|row| row.map_err(StoreError::from)).collect()
    }

    /// Last-activity time of an **open hook `session`** capsule, computed as in
    /// [`Self::abandoned_session_capsules`]. `None` when the capsule does not
    /// exist, is closed, is not a session capsule, or was not opened by the
    /// Claude Code hooks (so it is not eligible for recovery).
    pub fn open_session_capsule_last_activity(
        &self,
        capsule_id: &str,
    ) -> StoreResult<Option<Timestamp>> {
        let sql =
            format!("SELECT last_activity FROM ({SESSION_CAPSULE_ACTIVITY_SQL}) WHERE id = :id");
        Ok(self
            .conn
            .query_row(
                &sql,
                named_params! {
                    ":intent": kindling_types::CLAUDE_CODE_SESSION_INTENT,
                    ":id": capsule_id,
                },
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Exhaustive, deterministically-paginated observation list.
    ///
    /// Unlike [`Self::query_observations`] (ranked-adjacent, `ts DESC`), this
    /// enumerates the **full** matching set in the stable `(ts ASC, id ASC)`
    /// order via a keyset cursor. Unlike an offset, the cursor is a value in the
    /// data, so a traversal over an unchanging set never skips or duplicates a
    /// row.
    ///
    /// **Consistency (snapshot-keyset semantics).** `(ts, id)` is a semantic key,
    /// not an insertion sequence: `ts` is the event time (caller-supplied or
    /// defaulted) and `id` is caller-generated. A row inserted mid-traversal is
    /// returned by a later page **only if its `(ts, id)` sorts after the
    /// cursor**. A row with an older `ts` (backdated), or an equal `ts` and a
    /// smaller `id`, sorts before the cursor and is not returned by that
    /// traversal; a fresh traversal sees it. Observations appended through the
    /// daemon with `ts` omitted are stamped under the per-project service lock,
    /// so their `ts` is non-decreasing (barring a wall-clock regression) and
    /// they usually sort after an existing cursor. The stamp has millisecond
    /// resolution and the default `id` is a random UUID, so a row stamped in the
    /// same millisecond as the cursor anchor is missed when its `id` sorts lower.
    /// Caller-supplied timestamps and embedded multi-process writers carry no
    /// ordering guarantee at all.
    ///
    /// Filters: `scope` (denormalized columns), `kinds` (empty = all), and a
    /// **half-open** `[since, until)` window on `ts`. `cursor` is the
    /// `(ts, id)` of the last row of the previous page; rows strictly greater are
    /// returned. Redacted rows are excluded unless `include_redacted`. Returns up
    /// to `limit` rows; the caller fetches `limit + 1` to detect a next page.
    #[allow(clippy::too_many_arguments)]
    pub fn list_observations(
        &self,
        scope: Option<&ScopeIds>,
        kinds: &[ObservationKind],
        since: Option<Timestamp>,
        until: Option<Timestamp>,
        cursor: Option<(Timestamp, &str)>,
        include_redacted: bool,
        limit: u32,
    ) -> StoreResult<Vec<Observation>> {
        let mut sql = String::from(
            "SELECT id, kind, content, provenance, ts, scope_ids, redacted
             FROM observations
             WHERE 1 = 1",
        );
        let mut params: Vec<SqlValue> = Vec::new();
        if let Some(scope) = scope {
            push_scope_filters(&mut sql, &mut params, scope);
        }
        if !include_redacted {
            sql.push_str(" AND redacted = 0");
        }
        if !kinds.is_empty() {
            sql.push_str(" AND kind IN (");
            for (i, kind) in kinds.iter().enumerate() {
                if i > 0 {
                    sql.push(',');
                }
                sql.push('?');
                params.push(SqlValue::Text(observation_kind_to_str(*kind).to_string()));
            }
            sql.push(')');
        }
        if let Some(since) = since {
            sql.push_str(" AND ts >= ?");
            params.push(SqlValue::Integer(since));
        }
        if let Some(until) = until {
            sql.push_str(" AND ts < ?");
            params.push(SqlValue::Integer(until));
        }
        if let Some((cur_ts, cur_id)) = cursor {
            sql.push_str(" AND (ts > ? OR (ts = ? AND id > ?))");
            params.push(SqlValue::Integer(cur_ts));
            params.push(SqlValue::Integer(cur_ts));
            params.push(SqlValue::Text(cur_id.to_string()));
        }
        sql.push_str(" ORDER BY ts ASC, id ASC LIMIT ?");
        params.push(SqlValue::Integer(i64::from(limit)));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params), RawObservation::from_row)?;
        rows.map(|row| {
            row.map_err(StoreError::from)
                .and_then(RawObservation::into_observation)
        })
        .collect()
    }

    /// Evidence snippets for the given observation IDs, truncated to
    /// `max_chars` characters (with `...` appended when truncated). Preserves
    /// input order; silently skips IDs that do not exist.
    pub fn get_evidence_snippets(
        &self,
        observation_ids: &[String],
        max_chars: usize,
    ) -> StoreResult<Vec<EvidenceSnippet>> {
        if observation_ids.is_empty() {
            return Ok(Vec::new());
        }

        let placeholders = vec!["?"; observation_ids.len()].join(",");
        let sql =
            format!("SELECT id, kind, content FROM observations WHERE id IN ({placeholders})");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(observation_ids), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;

        let mut by_id = std::collections::HashMap::new();
        for row in rows {
            let (id, kind, content) = row?;
            by_id.insert(id, (kind, content));
        }

        observation_ids
            .iter()
            .filter_map(|id| by_id.remove(id).map(|found| (id, found)))
            .map(|(id, (kind, content))| {
                Ok(EvidenceSnippet {
                    observation_id: id.clone(),
                    kind: observation_kind_from_str(&kind)?,
                    snippet: truncate_snippet(&content, max_chars),
                })
            })
            .collect()
    }

    // ===== export / import / stats =====
    //
    // These back the CLI `export`, `import`, and `status` verbs (PORT-012) and
    // mirror the deterministic ordering of
    // `packages/kindling-store-sqlite/src/store/export.ts` so a Rust export
    // round-trips byte-compatibly with the TS importer (and vice versa).

    /// All non-redacted observations (or all, when `include_redacted`),
    /// optionally scoped, ordered `ts ASC, id ASC`. Matches the TS
    /// `exportDatabase` observation query.
    pub fn export_observations(
        &self,
        scope: Option<&ScopeIds>,
        include_redacted: bool,
        limit: Option<u32>,
    ) -> StoreResult<Vec<Observation>> {
        let mut sql = String::from(
            "SELECT id, kind, content, provenance, ts, scope_ids, redacted
             FROM observations
             WHERE 1 = 1",
        );
        let mut params: Vec<SqlValue> = Vec::new();
        if let Some(scope) = scope {
            push_scope_filters(&mut sql, &mut params, scope);
        }
        if !include_redacted {
            sql.push_str(" AND redacted = 0");
        }
        sql.push_str(" ORDER BY ts ASC, id ASC");
        if let Some(limit) = limit {
            sql.push_str(" LIMIT ?");
            params.push(SqlValue::Integer(i64::from(limit)));
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params), RawObservation::from_row)?;
        rows.map(|row| {
            row.map_err(StoreError::from)
                .and_then(RawObservation::into_observation)
        })
        .collect()
    }

    /// All capsules (with ordered observation ids), optionally scoped, ordered
    /// `opened_at ASC, id ASC`. Matches the TS `exportDatabase` capsule query.
    pub fn export_capsules(&self, scope: Option<&ScopeIds>) -> StoreResult<Vec<Capsule>> {
        let mut sql = String::from(
            "SELECT id, type, intent, status, opened_at, closed_at, scope_ids
             FROM capsules
             WHERE 1 = 1",
        );
        let mut params: Vec<SqlValue> = Vec::new();
        if let Some(scope) = scope {
            push_scope_filters(&mut sql, &mut params, scope);
        }
        sql.push_str(" ORDER BY opened_at ASC, id ASC");

        let mut stmt = self.conn.prepare(&sql)?;
        let raws = stmt
            .query_map(params_from_iter(params), RawCapsule::from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        raws.into_iter()
            .map(|raw| self.hydrate_capsule(raw))
            .collect()
    }

    /// All summaries whose capsule matches `scope`, ordered
    /// `created_at ASC, id ASC`. Matches the TS `exportDatabase` summary query
    /// (joins `summaries` to `capsules` and filters on the capsule scope).
    ///
    /// Redacted summaries (GH-365) are treated like redacted observations in
    /// [`Self::export_observations`]: left out unless `include_redacted`, and
    /// then exported with their `[redacted]` content.
    pub fn export_summaries(
        &self,
        scope: Option<&ScopeIds>,
        include_redacted: bool,
    ) -> StoreResult<Vec<Summary>> {
        let mut sql = String::from(
            "SELECT s.id, s.capsule_id, s.content, s.confidence, s.created_at, s.evidence_refs
             FROM summaries s
             JOIN capsules c ON s.capsule_id = c.id
             WHERE 1 = 1",
        );
        if !include_redacted {
            sql.push_str(" AND ");
            sql.push_str(&summary_unredacted_sql(&self.conn, "s"));
        }
        let mut params: Vec<SqlValue> = Vec::new();
        if let Some(scope) = scope {
            push_scope_filters_prefixed(&mut sql, &mut params, scope, "c.");
        }
        sql.push_str(" ORDER BY s.created_at ASC, s.id ASC");

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params), RawSummary::from_row)?;
        rows.map(|row| {
            row.map_err(StoreError::from)
                .and_then(RawSummary::into_summary)
        })
        .collect()
    }

    /// All pins (including expired — export is a full snapshot), optionally
    /// scoped, ordered `created_at ASC, id ASC`. Matches the TS `exportDatabase`
    /// pin query.
    pub fn export_pins(&self, scope: Option<&ScopeIds>) -> StoreResult<Vec<Pin>> {
        let mut sql = String::from(
            "SELECT id, target_type, target_id, reason, created_at, expires_at, scope_ids
             FROM pins
             WHERE 1 = 1",
        );
        let mut params: Vec<SqlValue> = Vec::new();
        if let Some(scope) = scope {
            push_scope_filters(&mut sql, &mut params, scope);
        }
        sql.push_str(" ORDER BY created_at ASC, id ASC");

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params), |row| {
            Ok(RawPin {
                id: row.get(0)?,
                target_type: row.get(1)?,
                target_id: row.get(2)?,
                reason: row.get(3)?,
                created_at: row.get(4)?,
                expires_at: row.get(5)?,
                scope_ids: row.get(6)?,
            })
        })?;
        rows.map(|row| row.map_err(StoreError::from).and_then(RawPin::into_pin))
            .collect()
    }

    /// Insert an observation if its id is not already present; returns whether a
    /// row was written. Mirrors the TS importer's `INSERT OR IGNORE`.
    pub fn import_observation(&self, observation: &Observation) -> StoreResult<bool> {
        let changes = self.conn.execute(
            "INSERT OR IGNORE INTO observations (
               id, kind, content, provenance, ts, scope_ids, redacted,
               session_id, repo_id, agent_id, user_id
             ) VALUES (
               :id, :kind, :content, :provenance, :ts, :scope_ids, :redacted,
               :session_id, :repo_id, :agent_id, :user_id
             )",
            named_params! {
                ":id": observation.id,
                ":kind": observation_kind_to_str(observation.kind),
                ":content": observation.content,
                ":provenance": serde_json::to_string(&observation.provenance)?,
                ":ts": observation.ts,
                ":scope_ids": serde_json::to_string(&observation.scope_ids)?,
                ":redacted": observation.redacted,
                ":session_id": observation.scope_ids.session_id,
                ":repo_id": observation.scope_ids.repo_id,
                ":agent_id": observation.scope_ids.agent_id,
                ":user_id": observation.scope_ids.user_id,
            },
        )?;
        Ok(changes > 0)
    }

    /// Insert a capsule if absent (and, when written, its ordered
    /// `capsule_observations` links). Returns whether the capsule row was
    /// written. The capsule and all links are atomic, including inside the
    /// importer's outer transaction, so a failed entity can be retried.
    pub fn import_capsule(&self, capsule: &Capsule) -> StoreResult<bool> {
        self.conn.execute_batch("SAVEPOINT import_capsule")?;
        match self.import_capsule_inner(capsule) {
            Ok(inserted) => {
                self.conn.execute_batch("RELEASE import_capsule")?;
                Ok(inserted)
            }
            Err(error) => {
                self.conn
                    .execute_batch("ROLLBACK TO import_capsule; RELEASE import_capsule")?;
                Err(error)
            }
        }
    }

    fn import_capsule_inner(&self, capsule: &Capsule) -> StoreResult<bool> {
        let changes = self.conn.execute(
            "INSERT OR IGNORE INTO capsules (
               id, type, intent, status, opened_at, closed_at, scope_ids,
               session_id, repo_id, agent_id, user_id
             ) VALUES (
               :id, :type, :intent, :status, :opened_at, :closed_at, :scope_ids,
               :session_id, :repo_id, :agent_id, :user_id
             )",
            named_params! {
                ":id": capsule.id,
                ":type": capsule_type_to_str(capsule.kind),
                ":intent": capsule.intent,
                ":status": capsule_status_to_str(capsule.status),
                ":opened_at": capsule.opened_at,
                ":closed_at": capsule.closed_at,
                ":scope_ids": serde_json::to_string(&capsule.scope_ids)?,
                ":session_id": capsule.scope_ids.session_id,
                ":repo_id": capsule.scope_ids.repo_id,
                ":agent_id": capsule.scope_ids.agent_id,
                ":user_id": capsule.scope_ids.user_id,
            },
        )?;
        let mut changed = changes > 0;
        let mut stmt = self.conn.prepare(
            "INSERT OR IGNORE INTO capsule_observations (capsule_id, observation_id, seq)
             VALUES (?1, ?2, ?3)",
        )?;
        for (seq, obs_id) in capsule.observation_ids.iter().enumerate() {
            changed |= stmt.execute((&capsule.id, obs_id, seq as i64))? > 0;
        }
        Ok(changed)
    }

    /// Insert a summary if its id is absent; returns whether a row was written.
    pub fn import_summary(&self, summary: &Summary) -> StoreResult<bool> {
        let changes = self.conn.execute(
            "INSERT OR IGNORE INTO summaries (
               id, capsule_id, content, confidence, created_at, evidence_refs
             ) VALUES (:id, :capsule_id, :content, :confidence, :created_at, :evidence_refs)",
            named_params! {
                ":id": summary.id,
                ":capsule_id": summary.capsule_id,
                ":content": summary.content,
                ":confidence": summary.confidence,
                ":created_at": summary.created_at,
                ":evidence_refs": serde_json::to_string(&summary.evidence_refs)?,
            },
        )?;
        Ok(changes > 0)
    }

    /// Insert a pin if its id is absent; returns whether a row was written.
    pub fn import_pin(&self, pin: &Pin) -> StoreResult<bool> {
        let changes = self.conn.execute(
            "INSERT OR IGNORE INTO pins (
               id, target_type, target_id, reason, created_at, expires_at, scope_ids,
               session_id, repo_id, agent_id, user_id
             ) VALUES (
               :id, :target_type, :target_id, :reason, :created_at, :expires_at, :scope_ids,
               :session_id, :repo_id, :agent_id, :user_id
             )",
            named_params! {
                ":id": pin.id,
                ":target_type": pin_target_type_to_str(pin.target_type),
                ":target_id": pin.target_id,
                ":reason": pin.reason,
                ":created_at": pin.created_at,
                ":expires_at": pin.expires_at,
                ":scope_ids": serde_json::to_string(&pin.scope_ids)?,
                ":session_id": pin.scope_ids.session_id,
                ":repo_id": pin.scope_ids.repo_id,
                ":agent_id": pin.scope_ids.agent_id,
                ":user_id": pin.scope_ids.user_id,
            },
        )?;
        Ok(changes > 0)
    }

    /// Aggregate counts + database size for the `status` verb. Mirrors the
    /// pragmas + `COUNT(*)` queries in
    /// `packages/kindling-cli/src/commands/status.ts`.
    pub fn database_stats(&self) -> StoreResult<DatabaseStats> {
        let count =
            |sql: &str| -> StoreResult<i64> { Ok(self.conn.query_row(sql, [], |row| row.get(0))?) };
        let observations = count("SELECT COUNT(*) FROM observations")?;
        let capsules = count("SELECT COUNT(*) FROM capsules")?;
        let summaries = count("SELECT COUNT(*) FROM summaries")?;
        let pins = count("SELECT COUNT(*) FROM pins")?;
        let redacted = count("SELECT COUNT(*) FROM observations WHERE redacted = 1")?;
        let open_capsules = count("SELECT COUNT(*) FROM capsules WHERE status = 'open'")?;
        let latest_ts: Option<i64> = self
            .conn
            .query_row("SELECT MAX(ts) FROM observations", [], |row| row.get(0))
            .optional()?
            .flatten();

        let page_count: i64 = self
            .conn
            .query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let page_size: i64 = self
            .conn
            .query_row("PRAGMA page_size", [], |row| row.get(0))?;

        Ok(DatabaseStats {
            observations,
            capsules,
            summaries,
            pins,
            redacted,
            open_capsules,
            latest_ts,
            size_bytes: page_count * page_size,
        })
    }

    /// Read-only aggregate counts for the `stats` verb (and the later TUI).
    ///
    /// Every figure is a plain `COUNT(*)` / `MIN` / `MAX` over metadata
    /// columns (`kind`, `type`, `status`, `target_type`, `expires_at`, `ts`):
    /// no content column is read, so redacted content cannot leak through it.
    /// Breakdowns list every known variant in declaration order (zero-filled),
    /// so the output is deterministic for a given database and `now`.
    ///
    /// `now` decides which pins count as active (`expires_at IS NULL OR
    /// expires_at > now`, the same rule as [`Self::list_active_pins`]).
    pub fn memory_stats(&self, now: Timestamp) -> StoreResult<MemoryStats> {
        let count =
            |sql: &str| -> StoreResult<i64> { Ok(self.conn.query_row(sql, [], |row| row.get(0))?) };
        let grouped = |sql: &str| -> StoreResult<Vec<(String, i64)>> {
            let mut stmt = self.conn.prepare(sql)?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        };

        let mut by_kind: Vec<(ObservationKind, i64)> =
            ObservationKind::ALL.iter().map(|k| (*k, 0)).collect();
        for (raw, n) in grouped("SELECT kind, COUNT(*) FROM observations GROUP BY kind")? {
            let kind = observation_kind_from_str(&raw)?;
            if let Some(slot) = by_kind.iter_mut().find(|(k, _)| *k == kind) {
                slot.1 = n;
            }
        }
        let (earliest_ts, latest_ts): (Option<i64>, Option<i64>) =
            self.conn
                .query_row("SELECT MIN(ts), MAX(ts) FROM observations", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
        let observations = ObservationStats {
            total: by_kind.iter().map(|(_, n)| n).sum(),
            redacted: count("SELECT COUNT(*) FROM observations WHERE redacted = 1")?,
            by_kind,
            earliest_ts,
            latest_ts,
        };

        let mut by_type: Vec<(CapsuleType, i64)> =
            CapsuleType::ALL.iter().map(|t| (*t, 0)).collect();
        for (raw, n) in grouped("SELECT type, COUNT(*) FROM capsules GROUP BY type")? {
            let kind = capsule_type_from_str(&raw)?;
            if let Some(slot) = by_type.iter_mut().find(|(t, _)| *t == kind) {
                slot.1 = n;
            }
        }
        let open = count("SELECT COUNT(*) FROM capsules WHERE status = 'open'")?;
        let total_capsules: i64 = by_type.iter().map(|(_, n)| n).sum();
        let capsules = CapsuleStats {
            total: total_capsules,
            open,
            closed: total_capsules - open,
            by_type,
        };

        let mut by_target: Vec<(PinTargetType, i64)> =
            PinTargetType::ALL.iter().map(|t| (*t, 0)).collect();
        for (raw, n) in grouped("SELECT target_type, COUNT(*) FROM pins GROUP BY target_type")? {
            let target = pin_target_type_from_str(&raw)?;
            if let Some(slot) = by_target.iter_mut().find(|(t, _)| *t == target) {
                slot.1 = n;
            }
        }
        let active: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pins WHERE expires_at IS NULL OR expires_at > ?1",
            [now],
            |row| row.get(0),
        )?;
        let total_pins: i64 = by_target.iter().map(|(_, n)| n).sum();
        let pins = PinStats {
            total: total_pins,
            active,
            expired: total_pins - active,
            by_target,
        };

        Ok(MemoryStats {
            observations,
            capsules,
            summaries: count("SELECT COUNT(*) FROM summaries")?,
            pins,
        })
    }

    fn hydrate_capsule(&self, raw: RawCapsule) -> StoreResult<Capsule> {
        let mut stmt = self.conn.prepare(
            "SELECT observation_id FROM capsule_observations WHERE capsule_id = ?1 ORDER BY seq",
        )?;
        let observation_ids = stmt
            .query_map([&raw.id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        raw.into_capsule(observation_ids)
    }
}

/// Aggregate database statistics returned by
/// [`SqliteKindlingStore::database_stats`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseStats {
    pub observations: i64,
    pub capsules: i64,
    pub summaries: i64,
    pub pins: i64,
    pub redacted: i64,
    pub open_capsules: i64,
    /// Newest observation timestamp, or `None` when there are no observations.
    pub latest_ts: Option<Timestamp>,
    /// `page_count * page_size`.
    pub size_bytes: i64,
}

/// Aggregate memory statistics returned by
/// [`SqliteKindlingStore::memory_stats`]. Counts only: no content is carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryStats {
    pub observations: ObservationStats,
    pub capsules: CapsuleStats,
    pub summaries: i64,
    pub pins: PinStats,
}

/// Observation counts, broken down by kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservationStats {
    /// All stored observations, including redacted ones.
    pub total: i64,
    /// Observations whose content has been redacted (`forget`).
    pub redacted: i64,
    /// One entry per [`ObservationKind::ALL`] variant, in that order.
    pub by_kind: Vec<(ObservationKind, i64)>,
    /// Oldest observation timestamp, or `None` when there are none.
    pub earliest_ts: Option<Timestamp>,
    /// Newest observation timestamp, or `None` when there are none.
    pub latest_ts: Option<Timestamp>,
}

/// Capsule counts, broken down by lifecycle status and type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapsuleStats {
    pub total: i64,
    pub open: i64,
    pub closed: i64,
    /// One entry per [`CapsuleType::ALL`] variant, in that order.
    pub by_type: Vec<(CapsuleType, i64)>,
}

/// Pin counts, split into active and expired as of the supplied `now`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinStats {
    pub total: i64,
    pub active: i64,
    pub expired: i64,
    /// One entry per [`PinTargetType::ALL`] variant, in that order.
    pub by_target: Vec<(PinTargetType, i64)>,
}

fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before Unix epoch")
        .as_millis() as Timestamp
}

/// Truncate to `max_chars` characters, appending `...` when content was cut.
/// Counts `char`s (the TS implementation counts UTF-16 code units; the two
/// agree for everything below the astral planes).
fn truncate_snippet(content: &str, max_chars: usize) -> String {
    match content.char_indices().nth(max_chars) {
        None => content.to_string(),
        Some((byte_idx, _)) => format!("{}...", &content[..byte_idx]),
    }
}

/// How many of the newest summaries
/// [`SqliteKindlingStore::latest_closed_summary_for_scope`] examines before it
/// falls back to the capsule-driven query. Each one costs a primary-key seek
/// on `capsules`, so a probe that misses adds well under a millisecond.
const CURRENT_SUMMARY_PROBE: i64 = 256;

/// SQL for the current-summary lookup: the newest summary of a closed capsule
/// in `scope`, by `created_at DESC, id DESC`.
///
/// With `probe`, only the [`CURRENT_SUMMARY_PROBE`] newest summaries are
/// candidates. They are read newest-first from `idx_summaries_created_at`,
/// and `CROSS JOIN` keeps them as the outer loop, so each capsule is a seek
/// by id. Without `CROSS JOIN` the planner drives from `capsules` and sorts
/// every summary in scope, which is the cost the probe avoids. The probe
/// orders by the same key as the result, so if any probed summary matches,
/// the newest match overall is among them.
///
/// Without `probe`, the query is driven from `capsules` and is O(capsules in
/// scope).
///
/// `unredacted` is the [`summary_unredacted_sql`] predicate, for the
/// `summaries` table itself with `probe` and for alias `s` without. With
/// `probe` it sits inside the subquery, so the probe reads the newest
/// unredacted summaries and still walks `idx_summaries_created_at`.
fn latest_closed_summary_sql(
    scope: &ScopeIds,
    probe: bool,
    unredacted: &str,
) -> (String, Vec<SqlValue>) {
    let mut params: Vec<SqlValue> = Vec::new();
    let (source, outer_filter) = if probe {
        params.push(SqlValue::Integer(CURRENT_SUMMARY_PROBE));
        (
            format!(
                "(SELECT id, capsule_id, content, confidence, created_at, evidence_refs
                   FROM summaries
                  WHERE {unredacted}
                  ORDER BY created_at DESC, id DESC
                  LIMIT ?) s
                 CROSS JOIN capsules c"
            ),
            String::new(),
        )
    } else {
        (
            "summaries s JOIN capsules c".to_string(),
            format!(" AND {unredacted}"),
        )
    };
    let mut sql = format!(
        "SELECT s.id, s.capsule_id, s.content, s.confidence, s.created_at, s.evidence_refs
         FROM {source} ON s.capsule_id = c.id
         WHERE c.status = 'closed'{outer_filter}"
    );
    push_scope_filters_prefixed(&mut sql, &mut params, scope, "c.");
    sql.push_str(" ORDER BY s.created_at DESC, s.id DESC LIMIT 1");
    (sql, params)
}

/// SQL predicate that holds when the summary row `alias` is not redacted
/// (GH-365). On a database at revision 10 or later this is the plain column
/// test `alias.redacted = 0`. A database opened without migrating (read-only,
/// below revision 10) has no such column, so the predicate instead checks
/// that the summary's capsule holds no redacted observation: the same rule
/// the revision-10 triggers apply, computed at read time and slower.
///
/// The column probe is a cached prepared statement, so it costs a cache
/// lookup per call once the column exists.
pub fn summary_unredacted_sql(conn: &Connection, alias: &str) -> String {
    let has_column = conn
        .prepare_cached("SELECT redacted FROM summaries LIMIT 0")
        .is_ok();
    if has_column {
        format!("{alias}.redacted = 0")
    } else {
        format!(
            "NOT EXISTS (SELECT 1 FROM capsule_observations co
                           JOIN observations o ON o.id = co.observation_id
                          WHERE co.capsule_id = {alias}.capsule_id AND o.redacted = 1)"
        )
    }
}

/// Append `AND <column> = ?` filters for each scope dimension that is set.
/// `task_id` has no denormalized column and is intentionally not filterable,
/// matching the TS store.
fn push_scope_filters(sql: &mut String, params: &mut Vec<SqlValue>, scope: &ScopeIds) {
    push_scope_filters_prefixed(sql, params, scope, "");
}

/// [`push_scope_filters`] with a column prefix (e.g. `"c."`) so the same scope
/// filter can target a specific table in a join.
fn push_scope_filters_prefixed(
    sql: &mut String,
    params: &mut Vec<SqlValue>,
    scope: &ScopeIds,
    prefix: &str,
) {
    let filters = [
        ("session_id", &scope.session_id),
        ("repo_id", &scope.repo_id),
        ("agent_id", &scope.agent_id),
        ("user_id", &scope.user_id),
    ];
    for (column, value) in filters {
        if let Some(value) = value {
            sql.push_str(" AND ");
            sql.push_str(prefix);
            sql.push_str(column);
            sql.push_str(" = ?");
            params.push(SqlValue::Text(value.clone()));
        }
    }
}

// ===== enum <-> TEXT column mappings =====
// Exhaustive matches so adding a variant in kindling-types fails compilation
// here until the mapping (and the schema CHECK constraint) is updated.

fn observation_kind_to_str(kind: ObservationKind) -> &'static str {
    match kind {
        ObservationKind::ToolCall => "tool_call",
        ObservationKind::Command => "command",
        ObservationKind::FileDiff => "file_diff",
        ObservationKind::Error => "error",
        ObservationKind::Message => "message",
        ObservationKind::NodeStart => "node_start",
        ObservationKind::NodeEnd => "node_end",
        ObservationKind::NodeOutput => "node_output",
        ObservationKind::NodeError => "node_error",
    }
}

fn observation_kind_from_str(value: &str) -> StoreResult<ObservationKind> {
    Ok(match value {
        "tool_call" => ObservationKind::ToolCall,
        "command" => ObservationKind::Command,
        "file_diff" => ObservationKind::FileDiff,
        "error" => ObservationKind::Error,
        "message" => ObservationKind::Message,
        "node_start" => ObservationKind::NodeStart,
        "node_end" => ObservationKind::NodeEnd,
        "node_output" => ObservationKind::NodeOutput,
        "node_error" => ObservationKind::NodeError,
        other => {
            return Err(StoreError::UnexpectedRowValue {
                column: "observations.kind",
                value: other.to_string(),
            })
        }
    })
}

fn capsule_type_to_str(kind: CapsuleType) -> &'static str {
    match kind {
        CapsuleType::Session => "session",
        CapsuleType::PocketflowNode => "pocketflow_node",
    }
}

fn capsule_type_from_str(value: &str) -> StoreResult<CapsuleType> {
    Ok(match value {
        "session" => CapsuleType::Session,
        "pocketflow_node" => CapsuleType::PocketflowNode,
        other => {
            return Err(StoreError::UnexpectedRowValue {
                column: "capsules.type",
                value: other.to_string(),
            })
        }
    })
}

fn capsule_status_to_str(status: CapsuleStatus) -> &'static str {
    match status {
        CapsuleStatus::Open => "open",
        CapsuleStatus::Closed => "closed",
    }
}

fn capsule_status_from_str(value: &str) -> StoreResult<CapsuleStatus> {
    Ok(match value {
        "open" => CapsuleStatus::Open,
        "closed" => CapsuleStatus::Closed,
        other => {
            return Err(StoreError::UnexpectedRowValue {
                column: "capsules.status",
                value: other.to_string(),
            })
        }
    })
}

fn pin_target_type_to_str(target: PinTargetType) -> &'static str {
    match target {
        PinTargetType::Observation => "observation",
        PinTargetType::Summary => "summary",
    }
}

fn pin_target_type_from_str(value: &str) -> StoreResult<PinTargetType> {
    Ok(match value {
        "observation" => PinTargetType::Observation,
        "summary" => PinTargetType::Summary,
        other => {
            return Err(StoreError::UnexpectedRowValue {
                column: "pins.target_type",
                value: other.to_string(),
            })
        }
    })
}

// ===== raw row intermediates =====
// Row closures may only return rusqlite errors, so rows are read into
// SQL-native shapes first and converted (JSON parsing, enum mapping) outside.

struct RawObservation {
    id: String,
    kind: String,
    content: String,
    provenance: String,
    ts: i64,
    scope_ids: String,
    redacted: i64,
}

impl RawObservation {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            kind: row.get(1)?,
            content: row.get(2)?,
            provenance: row.get(3)?,
            ts: row.get(4)?,
            scope_ids: row.get(5)?,
            redacted: row.get(6)?,
        })
    }

    fn into_observation(self) -> StoreResult<Observation> {
        Ok(Observation {
            id: self.id,
            kind: observation_kind_from_str(&self.kind)?,
            content: self.content,
            provenance: serde_json::from_str(&self.provenance)?,
            ts: self.ts,
            scope_ids: decode_stored_scope_ids(&self.scope_ids)?,
            redacted: self.redacted == 1,
        })
    }
}

struct RawCapsule {
    id: String,
    kind: String,
    intent: String,
    status: String,
    opened_at: i64,
    closed_at: Option<i64>,
    scope_ids: String,
}

impl RawCapsule {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            kind: row.get(1)?,
            intent: row.get(2)?,
            status: row.get(3)?,
            opened_at: row.get(4)?,
            closed_at: row.get(5)?,
            scope_ids: row.get(6)?,
        })
    }

    fn into_capsule(self, observation_ids: Vec<String>) -> StoreResult<Capsule> {
        Ok(Capsule {
            id: self.id,
            kind: capsule_type_from_str(&self.kind)?,
            intent: self.intent,
            status: capsule_status_from_str(&self.status)?,
            opened_at: self.opened_at,
            closed_at: self.closed_at,
            scope_ids: decode_stored_scope_ids(&self.scope_ids)?,
            observation_ids,
            // The capsules table has no summary_id column; the relationship
            // lives in summaries.capsule_id (matches the TS store).
            summary_id: None,
        })
    }
}

struct RawSummary {
    id: String,
    capsule_id: String,
    content: String,
    confidence: f64,
    created_at: i64,
    evidence_refs: String,
}

impl RawSummary {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            capsule_id: row.get(1)?,
            content: row.get(2)?,
            confidence: row.get(3)?,
            created_at: row.get(4)?,
            evidence_refs: row.get(5)?,
        })
    }

    fn into_summary(self) -> StoreResult<Summary> {
        Ok(Summary {
            id: self.id,
            capsule_id: self.capsule_id,
            content: self.content,
            confidence: self.confidence,
            created_at: self.created_at,
            evidence_refs: serde_json::from_str(&self.evidence_refs)?,
        })
    }
}

struct RawPin {
    id: String,
    target_type: String,
    target_id: String,
    reason: Option<String>,
    created_at: i64,
    expires_at: Option<i64>,
    scope_ids: String,
}

impl RawPin {
    fn into_pin(self) -> StoreResult<Pin> {
        Ok(Pin {
            id: self.id,
            target_type: pin_target_type_from_str(&self.target_type)?,
            target_id: self.target_id,
            reason: self.reason,
            created_at: self.created_at,
            expires_at: self.expires_at,
            scope_ids: decode_stored_scope_ids(&self.scope_ids)?,
        })
    }
}

/// Decode a row's stored `scope_ids` JSON blob.
///
/// The retired TS store wrote `JSON.stringify(scopeIds)` and its validator
/// allowed an array, so a TS-era row can hold `'[]'` or `'["x"]'`. TS read
/// `.sessionId` from that array as `undefined` and wrote NULL denormalized
/// columns, so such a row means "no scope". `ScopeIds` rejects arrays on the
/// wire (GH-216); reading one from disk yields an empty scope instead of an
/// error. Any other malformed value is still an error. Kept in step with the
/// copy in `kindling-provider`.
fn decode_stored_scope_ids(raw: &str) -> serde_json::Result<ScopeIds> {
    serde_json::from_str(raw).or_else(|err| {
        match serde_json::from_str::<Vec<serde_json::Value>>(raw) {
            Ok(_) => Ok(ScopeIds::default()),
            Err(_) => Err(err),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_capsule(id: &str, session: Option<&str>, opened_at: Timestamp) -> Capsule {
        Capsule {
            id: id.to_string(),
            kind: CapsuleType::Session,
            intent: kindling_types::CLAUDE_CODE_SESSION_INTENT.to_string(),
            status: CapsuleStatus::Open,
            opened_at,
            closed_at: None,
            scope_ids: ScopeIds {
                session_id: session.map(str::to_string),
                ..Default::default()
            },
            observation_ids: Vec::new(),
            summary_id: None,
        }
    }

    fn observation(id: &str, session: Option<&str>, ts: Timestamp) -> Observation {
        Observation {
            id: id.to_string(),
            kind: ObservationKind::Message,
            content: "work".to_string(),
            provenance: serde_json::Map::new(),
            ts,
            scope_ids: ScopeIds {
                session_id: session.map(str::to_string),
                ..Default::default()
            },
            redacted: false,
        }
    }

    #[test]
    fn abandoned_session_capsules_seek_the_session_and_attachment_indexes() {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        let sql = format!(
            "EXPLAIN QUERY PLAN SELECT id, last_activity FROM ({SESSION_CAPSULE_ACTIVITY_SQL})
             WHERE last_activity < :cutoff ORDER BY last_activity ASC, id ASC LIMIT :limit"
        );
        let mut stmt = store.connection().prepare(&sql).unwrap();
        let plan: Vec<String> = stmt
            .query_map(
                named_params! {
                    ":intent": kindling_types::CLAUDE_CODE_SESSION_INTENT,
                    ":cutoff": 0_i64,
                    ":limit": 500_i64,
                },
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let plan = plan.join("\n");
        // Newest session observation: a seek on the session index.
        assert!(
            plan.contains("SEARCH o USING COVERING INDEX idx_obs_session_ts (session_id=?)"),
            "{plan}"
        );
        // Newest attached observation: a seek on the capsule's links.
        assert!(
            plan.lines()
                .any(|l| l.starts_with("SEARCH co ") && l.ends_with("(capsule_id=?)")),
            "{plan}"
        );
        // Observations are never scanned.
        assert!(!plan.contains("SCAN o"), "{plan}");
    }

    #[test]
    fn current_summary_probe_walks_newest_summaries_and_seeks_capsules() {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        let scopes = [
            ScopeIds::default(),
            ScopeIds {
                repo_id: Some("repo".to_string()),
                ..Default::default()
            },
            ScopeIds {
                repo_id: Some("repo".to_string()),
                agent_id: Some("agent".to_string()),
                user_id: Some("user".to_string()),
                ..Default::default()
            },
        ];
        for scope in &scopes {
            let unredacted = summary_unredacted_sql(store.connection(), "summaries");
            assert_eq!(unredacted, "summaries.redacted = 0");
            let (sql, params) = latest_closed_summary_sql(scope, true, &unredacted);
            let mut stmt = store
                .connection()
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let plan: Vec<String> = stmt
                .query_map(params_from_iter(params), |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            let plan = plan.join("\n");
            // Newest summaries first, from the created_at index.
            assert!(
                plan.contains("SCAN summaries USING INDEX idx_summaries_created_at"),
                "{plan}"
            );
            // Each probed summary's capsule is a primary-key seek ...
            assert!(
                plan.lines()
                    .any(|l| l.starts_with("SEARCH c ") && l.ends_with("(id=?)")),
                "{plan}"
            );
            // ... and capsules are never scanned or driven from a scope index.
            assert!(!plan.contains("SCAN c"), "{plan}");
            assert!(!plan.contains("idx_caps_"), "{plan}");
        }
    }

    #[test]
    fn abandoned_session_capsules_report_last_activity() {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        // Session activity newer than opened_at.
        store
            .create_capsule(&session_capsule("by-session", Some("s1"), 100))
            .unwrap();
        store
            .insert_observation(&observation("o1", Some("s1"), 400))
            .unwrap();
        // No observations: opened_at.
        store
            .create_capsule(&session_capsule("bare", Some("s2"), 200))
            .unwrap();
        // No session: attached observations.
        store
            .create_capsule(&session_capsule("attached", None, 50))
            .unwrap();
        store
            .insert_observation(&observation("o2", None, 300))
            .unwrap();
        store
            .attach_observation_to_capsule("attached", "o2")
            .unwrap();
        // Recent activity: not abandoned.
        store
            .create_capsule(&session_capsule("recent", Some("s3"), 100))
            .unwrap();
        store
            .insert_observation(&observation("o3", Some("s3"), 900))
            .unwrap();

        assert_eq!(
            store.abandoned_session_capsules(500, 10).unwrap(),
            vec![
                ("bare".to_string(), 200),
                ("attached".to_string(), 300),
                ("by-session".to_string(), 400),
            ]
        );
        assert_eq!(
            store.abandoned_session_capsules(500, 2).unwrap().len(),
            2,
            "the limit caps the result"
        );
        assert_eq!(
            store.open_session_capsule_last_activity("recent").unwrap(),
            Some(900)
        );
        store.close_capsule("bare", Some(600), None).unwrap();
        assert_eq!(
            store.open_session_capsule_last_activity("bare").unwrap(),
            None
        );
    }

    #[test]
    fn abandoned_session_capsules_are_only_hook_sessions() {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        store
            .create_capsule(&session_capsule("hook", Some("s1"), 100))
            .unwrap();
        let mut editor = session_capsule("editor", Some("s2"), 100);
        editor.intent = "VS Code editor session".to_string();
        store.create_capsule(&editor).unwrap();

        assert_eq!(
            store.abandoned_session_capsules(500, 10).unwrap(),
            vec![("hook".to_string(), 100)]
        );
        assert_eq!(
            store.open_session_capsule_last_activity("editor").unwrap(),
            None,
            "the per-capsule re-check uses the same eligibility"
        );
    }
}
