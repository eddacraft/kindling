//! Database open path: connection configuration and schema bootstrap.
//!
//! Mirrors `openDatabase` in
//! `packages/kindling-store-sqlite/src/db/open.ts`: WAL journal mode,
//! foreign-key enforcement, 5s busy timeout, NORMAL synchronous, 64MB cache.
//!
//! Where the TypeScript store runs its migration ladder, this crate applies
//! the canonical `schema/schema.sql` to fresh databases and refuses databases
//! whose `PRAGMA user_version` falls outside the compatibility window in
//! `schema/version.json` (see `schema/README.md`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};

pub(crate) const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

use crate::error::{StoreError, StoreResult};
use crate::schema::{schema_version, SCHEMA_SQL};

const MIGRATION_006_SCOPED_KEYSET_INDEXES: &str = r#"
BEGIN IMMEDIATE;
DROP INDEX IF EXISTS idx_obs_session_ts;
DROP INDEX IF EXISTS idx_obs_repo_ts;
CREATE INDEX idx_obs_session_ts
  ON observations(session_id, ts ASC, id ASC) WHERE session_id IS NOT NULL;
CREATE INDEX idx_obs_repo_ts
  ON observations(repo_id, ts ASC, id ASC) WHERE repo_id IS NOT NULL;
INSERT OR REPLACE INTO schema_migrations (version, name, applied_at)
  VALUES (6, '006_scoped_keyset_indexes', unixepoch('subsec') * 1000);
PRAGMA user_version = 6;
COMMIT;
"#;

/// Additive revision 7: `generic_events`, `generic_event_usage`, and usage triggers.
///
/// Runs inside `BEGIN IMMEDIATE`, uses `IF NOT EXISTS` and `INSERT OR IGNORE`,
/// and deliberately never writes `PRAGMA user_version` so racing 0.5 opens are
/// idempotent and 0.4.x binaries can still open the database.
const MIGRATION_007_GENERIC_EVENTS: &str = r#"
BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS schema_migrations (
  version     INTEGER PRIMARY KEY,
  name        TEXT    NOT NULL,
  applied_at  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS generic_events (
  event_id          TEXT    PRIMARY KEY,
  envelope_version  INTEGER NOT NULL,
  schema_name       TEXT    NOT NULL,
  event_key         TEXT    NOT NULL,
  schema_version    INTEGER NOT NULL,
  project_id        TEXT    NOT NULL,
  session_id        TEXT,
  repo_id           TEXT,
  agent_id          TEXT,
  user_id           TEXT,
  task_id           TEXT,
  digest            TEXT    NOT NULL,
  payload           BLOB,
  committed_at      INTEGER NOT NULL,
  redacted_at       INTEGER,
  detector_version  INTEGER NOT NULL,
  UNIQUE(schema_name, event_key)
);
CREATE TABLE IF NOT EXISTS generic_event_usage (
  id            INTEGER PRIMARY KEY CHECK(id = 1),
  payload_bytes INTEGER NOT NULL DEFAULT 0,
  event_count   INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO generic_event_usage (id, payload_bytes, event_count)
  VALUES (1, 0, 0);
CREATE TRIGGER IF NOT EXISTS generic_events_usage_insert
AFTER INSERT ON generic_events
BEGIN
  UPDATE generic_event_usage
     SET payload_bytes = payload_bytes + COALESCE(length(CAST(NEW.payload AS BLOB)), 0),
         event_count   = event_count + 1
   WHERE id = 1;
END;
CREATE TRIGGER IF NOT EXISTS generic_events_usage_update
AFTER UPDATE ON generic_events
BEGIN
  UPDATE generic_event_usage
     SET payload_bytes = payload_bytes
                       - COALESCE(length(CAST(OLD.payload AS BLOB)), 0)
                       + COALESCE(length(CAST(NEW.payload AS BLOB)), 0)
   WHERE id = 1;
END;
CREATE TRIGGER IF NOT EXISTS generic_events_usage_delete
AFTER DELETE ON generic_events
BEGIN
  UPDATE generic_event_usage
     SET payload_bytes = payload_bytes - COALESCE(length(CAST(OLD.payload AS BLOB)), 0),
         event_count   = event_count - 1
   WHERE id = 1;
END;
INSERT OR IGNORE INTO schema_migrations (version, name, applied_at)
  VALUES (7, '007_generic_events', unixepoch('subsec') * 1000);
COMMIT;
"#;

/// Additive revision 8: `observation_meta`, a narrow copy of the observation
/// columns retrieval filters and ranks on, plus the triggers that keep it in
/// sync with `observations`.
///
/// Like 007 it runs inside `BEGIN IMMEDIATE`, is idempotent and never writes
/// `PRAGMA user_version`, so older binaries still open the database (their
/// writes fire the triggers). The backfill runs only while row 8 is absent, so
/// a racing opener that loses the lock does not copy the table again.
const MIGRATION_008_OBSERVATION_META: &str = r#"
BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS observation_meta (
  rowid       INTEGER PRIMARY KEY,
  id          TEXT,
  ts          INTEGER NOT NULL,
  session_id  TEXT,
  repo_id     TEXT,
  agent_id    TEXT,
  user_id     TEXT,
  redacted    INTEGER NOT NULL
);
INSERT OR REPLACE INTO observation_meta (rowid, id, ts, session_id, repo_id, agent_id, user_id, redacted)
  SELECT rowid, id, ts, session_id, repo_id, agent_id, user_id, redacted FROM observations
   WHERE NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = 8);
CREATE TRIGGER IF NOT EXISTS observation_meta_insert
AFTER INSERT ON observations
BEGIN
  INSERT OR REPLACE INTO observation_meta (rowid, id, ts, session_id, repo_id, agent_id, user_id, redacted)
  VALUES (NEW.rowid, NEW.id, NEW.ts, NEW.session_id, NEW.repo_id, NEW.agent_id, NEW.user_id, NEW.redacted);
END;
CREATE TRIGGER IF NOT EXISTS observation_meta_update
AFTER UPDATE ON observations
BEGIN
  DELETE FROM observation_meta WHERE rowid = OLD.rowid;
  INSERT OR REPLACE INTO observation_meta (rowid, id, ts, session_id, repo_id, agent_id, user_id, redacted)
  VALUES (NEW.rowid, NEW.id, NEW.ts, NEW.session_id, NEW.repo_id, NEW.agent_id, NEW.user_id, NEW.redacted);
END;
CREATE TRIGGER IF NOT EXISTS observation_meta_delete
AFTER DELETE ON observations
BEGIN
  DELETE FROM observation_meta WHERE rowid = OLD.rowid;
END;
INSERT OR IGNORE INTO schema_migrations (version, name, applied_at)
  VALUES (8, '008_observation_meta', unixepoch('subsec') * 1000);
COMMIT;
"#;

/// Additive revision 9 (GH-321): the observations FTS update and delete
/// triggers send FTS5 a `'delete'` only for a row that was indexed. Revision 8
/// and earlier sent one for redacted rows too, and that stray `'delete'`
/// silently corrupted the index (`bm25()` returned NULL), for example after a
/// repeat forget.
///
/// `CREATE TRIGGER IF NOT EXISTS` can't replace a trigger, so the two are
/// dropped and recreated. [`migrate_009`] runs this, then repairs the index
/// only if [`observations_fts_damaged`] says it needs it. `user_version` is not
/// written, so older binaries still open the database and use the guarded
/// triggers.
const MIGRATION_009_GUARDED_TRIGGERS: &str = r#"
DROP TRIGGER IF EXISTS observations_fts_update;
DROP TRIGGER IF EXISTS observations_fts_delete;
CREATE TRIGGER observations_fts_update
AFTER UPDATE ON observations
BEGIN
  INSERT INTO observations_fts(observations_fts, rowid, content)
    SELECT 'delete', OLD.rowid, OLD.content WHERE OLD.redacted = 0;
  INSERT INTO observations_fts(rowid, content) SELECT NEW.rowid, NEW.content WHERE NEW.redacted = 0;
END;
CREATE TRIGGER observations_fts_delete
AFTER DELETE ON observations
BEGIN
  INSERT INTO observations_fts(observations_fts, rowid, content)
    SELECT 'delete', OLD.rowid, OLD.content WHERE OLD.redacted = 0;
END;
"#;

/// Rebuild `observations_fts` from the non-redacted rows only. Never use FTS5's
/// `'rebuild'` here: it re-indexes every content row, redacted ones included.
const MIGRATION_009_REPAIR_FTS: &str = r#"
INSERT INTO observations_fts(observations_fts) VALUES ('delete-all');
INSERT INTO observations_fts(rowid, content)
  SELECT rowid, content FROM observations WHERE redacted = 0;
"#;

const MIGRATION_009_RECORD: &str = r#"
INSERT OR IGNORE INTO schema_migrations (version, name, applied_at)
  VALUES (9, '009_fts_redacted_guard', unixepoch('subsec') * 1000);
"#;

/// Apply migration 009 inside one immediate transaction: swap in the guarded
/// triggers, repair the index if it is damaged, and record row 9. Re-checks
/// row 9 under the lock, so a racing opener that loses does nothing. Legacy
/// databases without `observations_fts` only record the row.
fn migrate_009(conn: &Connection) -> StoreResult<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let already: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 9)",
        [],
        |row| row.get(0),
    )?;
    if !already {
        let has_fts: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'observations_fts')",
            [],
            |row| row.get(0),
        )?;
        if has_fts {
            tx.execute_batch(MIGRATION_009_GUARDED_TRIGGERS)?;
            if observations_fts_damaged(&tx)? {
                tx.execute_batch(MIGRATION_009_REPAIR_FTS)?;
            }
        }
        tx.execute_batch(MIGRATION_009_RECORD)?;
    }
    tx.commit()?;
    Ok(())
}

/// Revision 10 (GH-365): the `summaries.redacted` column. Added only when
/// absent ([`migrate_010`] checks `pragma_table_info` first), so a racing or
/// interrupted open never fails on a duplicate column.
const MIGRATION_010_ADD_COLUMN: &str = r#"
ALTER TABLE summaries ADD COLUMN redacted INTEGER NOT NULL DEFAULT 0 CHECK(redacted IN (0, 1));
"#;

/// The guarded `summaries_fts` triggers, the insert one also redacting a
/// summary written for a capsule that already holds a redacted observation.
/// See `schema/schema.sql` for why the redaction lives in the FTS insert
/// trigger. `CREATE TRIGGER IF NOT EXISTS` can't replace a trigger, so the
/// three are dropped and recreated, as in migration 009.
const MIGRATION_010_SUMMARY_FTS_TRIGGERS: &str = r#"
DROP TRIGGER IF EXISTS summaries_fts_insert;
DROP TRIGGER IF EXISTS summaries_fts_update;
DROP TRIGGER IF EXISTS summaries_fts_delete;
CREATE TRIGGER summaries_fts_insert
AFTER INSERT ON summaries
BEGIN
  INSERT INTO summaries_fts(rowid, content) SELECT NEW.rowid, NEW.content WHERE NEW.redacted = 0;
  UPDATE summaries SET redacted = 1, content = '[redacted]'
   WHERE rowid = NEW.rowid
     AND (redacted = 1 AND content <> '[redacted]'
          OR redacted = 0 AND EXISTS (
            SELECT 1 FROM capsule_observations co
              JOIN observations o ON o.id = co.observation_id
             WHERE co.capsule_id = NEW.capsule_id AND o.redacted = 1));
END;
CREATE TRIGGER summaries_fts_update
AFTER UPDATE ON summaries
BEGIN
  INSERT INTO summaries_fts(summaries_fts, rowid, content)
    SELECT 'delete', OLD.rowid, OLD.content WHERE OLD.redacted = 0;
  INSERT INTO summaries_fts(rowid, content) SELECT NEW.rowid, NEW.content WHERE NEW.redacted = 0;
END;
CREATE TRIGGER summaries_fts_delete
AFTER DELETE ON summaries
BEGIN
  INSERT INTO summaries_fts(summaries_fts, rowid, content)
    SELECT 'delete', OLD.rowid, OLD.content WHERE OLD.redacted = 0;
END;
"#;

/// A legacy database without `summaries_fts` gets the insert-time redaction
/// as its own trigger, since there is no FTS trigger to carry it.
const MIGRATION_010_SUMMARY_INSERT_TRIGGER_NO_FTS: &str = r#"
CREATE TRIGGER IF NOT EXISTS summaries_redact_insert
AFTER INSERT ON summaries
BEGIN
  UPDATE summaries SET redacted = 1, content = '[redacted]'
   WHERE rowid = NEW.rowid
     AND (redacted = 1 AND content <> '[redacted]'
          OR redacted = 0 AND EXISTS (
            SELECT 1 FROM capsule_observations co
              JOIN observations o ON o.id = co.observation_id
             WHERE co.capsule_id = NEW.capsule_id AND o.redacted = 1));
END;
"#;

/// The observation and capsule-link triggers, and the backfill: every summary
/// of a capsule that already holds a redacted observation is redacted. The
/// backfill's `redacted = 0` guard makes it idempotent; the FTS update
/// trigger above drops each redacted summary from the index.
const MIGRATION_010_REDACTION: &str = r#"
CREATE TRIGGER IF NOT EXISTS observations_redact_summaries
AFTER UPDATE OF redacted ON observations
WHEN NEW.redacted = 1 AND OLD.redacted = 0
BEGIN
  UPDATE summaries SET redacted = 1, content = '[redacted]'
   WHERE redacted = 0
     AND capsule_id IN (SELECT capsule_id FROM capsule_observations WHERE observation_id = NEW.id);
END;
CREATE TRIGGER IF NOT EXISTS capsule_observations_redact_summaries
AFTER INSERT ON capsule_observations
WHEN EXISTS (SELECT 1 FROM observations WHERE id = NEW.observation_id AND redacted = 1)
BEGIN
  UPDATE summaries SET redacted = 1, content = '[redacted]'
   WHERE capsule_id = NEW.capsule_id AND redacted = 0;
END;
UPDATE summaries SET redacted = 1, content = '[redacted]'
 WHERE redacted = 0
   AND capsule_id IN (
     SELECT co.capsule_id FROM capsule_observations co
       JOIN observations o ON o.id = co.observation_id
      WHERE o.redacted = 1);
"#;

const MIGRATION_010_RECORD: &str = r#"
INSERT OR IGNORE INTO schema_migrations (version, name, applied_at)
  VALUES (10, '010_summary_redaction', unixepoch('subsec') * 1000);
"#;

/// Apply migration 010 inside one immediate transaction: add the column if it
/// is missing, swap in the summary triggers, add the redaction triggers,
/// backfill, and record row 10. Re-checks row 10 under the lock, so a racing
/// opener that loses does nothing. Legacy databases without `summaries` or
/// `capsule_observations` only record the row. `user_version` is not written: every new
/// trigger only UPDATEs `summaries`, so older writers keep working.
fn migrate_010(conn: &Connection) -> StoreResult<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let already: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 10)",
        [],
        |row| row.get(0),
    )?;
    let has_tables: bool = tx.query_row(
        "SELECT COUNT(*) = 2 FROM sqlite_master
          WHERE type = 'table' AND name IN ('summaries', 'capsule_observations')",
        [],
        |row| row.get(0),
    )?;
    if !already && !has_tables {
        // A legacy database without the summary tables only records the row.
        tx.execute_batch(MIGRATION_010_RECORD)?;
    } else if !already {
        let has_column: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('summaries') WHERE name = 'redacted')",
            [],
            |row| row.get(0),
        )?;
        if !has_column {
            tx.execute_batch(MIGRATION_010_ADD_COLUMN)?;
        }
        let has_fts: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'summaries_fts')",
            [],
            |row| row.get(0),
        )?;
        if has_fts {
            tx.execute_batch(MIGRATION_010_SUMMARY_FTS_TRIGGERS)?;
        } else {
            tx.execute_batch(MIGRATION_010_SUMMARY_INSERT_TRIGGER_NO_FTS)?;
        }
        tx.execute_batch(MIGRATION_010_REDACTION)?;
        tx.execute_batch(MIGRATION_010_RECORD)?;
    }
    tx.commit()?;
    Ok(())
}

/// Whether `observations_fts` disagrees with the rows it should index.
///
/// FTS5's `'integrity-check'` can't answer this: it reports every selectively
/// indexed external-content table as malformed. Instead, compare FTS5's
/// averages record (block 1 of `observations_fts_data`, whose first varint is
/// the number of indexed rows) with the number of non-redacted observations.
/// Every stray `'delete'` the old triggers sent lowered that count by one, so
/// a GH-321 store always differs. A store with no redacted row can't have been
/// damaged that way, and is never re-indexed. A missing or unreadable record
/// counts as damaged, the safe direction: the repair is always correct, only
/// slower.
fn observations_fts_damaged(conn: &Connection) -> StoreResult<bool> {
    let any_redacted: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM observations WHERE redacted = 1)",
        [],
        |row| row.get(0),
    )?;
    if !any_redacted {
        return Ok(false);
    }
    let averages: Option<Vec<u8>> = conn
        .query_row(
            "SELECT block FROM observations_fts_data WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let Some(indexed_rows) = averages.as_deref().and_then(read_sqlite_varint) else {
        return Ok(true);
    };
    let live_rows: i64 = conn.query_row(
        "SELECT COUNT(*) FROM observations WHERE redacted = 0",
        [],
        |row| row.get(0),
    )?;
    Ok(i64::try_from(indexed_rows).ok() != Some(live_rows))
}

/// Decode the SQLite varint at the start of `buf` (big-endian, 7 bits per byte
/// with a continuation bit, the ninth byte contributing all 8 bits), as FTS5
/// uses for its averages record. `None` if `buf` ends mid-varint.
fn read_sqlite_varint(buf: &[u8]) -> Option<u64> {
    let mut value: u64 = 0;
    for (i, &byte) in buf.iter().enumerate().take(9) {
        if i == 8 {
            return Some((value << 8) | u64::from(byte));
        }
        value = (value << 7) | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// Database open options.
#[derive(Debug, Clone, Default)]
pub struct StoreOptions {
    /// Open the database read-only. Schema bootstrap is skipped; opening an
    /// uninitialized database read-only is an error.
    pub readonly: bool,
}

/// Open and initialize a kindling database at `path`.
///
/// Creates parent directories as needed (read-write mode only), configures
/// the connection, applies the canonical schema to fresh databases, and
/// verifies schema-version compatibility on existing ones.
///
/// `path` is validated by [`validate_db_path`] before any directory is created
/// or SQLite is opened. The store still accepts any local filesystem location
/// (CLI `--db`, `KINDLING_DB_PATH`, tests) — it does not confine opens to a
/// single root — but it rejects traversal segments, NUL, and SQLite URI names.
/// After the parent exists it is canonicalised so a directory symlink in the
/// path is followed before `SQLITE_OPEN_NOFOLLOW` is applied; a symlink as the
/// database file itself is still refused.
pub fn open_database(path: &Path, options: &StoreOptions) -> StoreResult<Connection> {
    open_database_with_busy_timeout(path, options, None)
}

pub(crate) fn open_database_with_busy_timeout(
    path: &Path,
    options: &StoreOptions,
    busy: Option<Duration>,
) -> StoreResult<Connection> {
    let budget = busy.map(|timeout| OpenBusyBudget {
        started: Instant::now(),
        timeout,
    });
    let path = validate_db_path(path)?;

    if !options.readonly {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
    }

    let path = resolve_parent_for_open(path)?;
    let conn = Connection::open_with_flags(&path, open_flags(options.readonly))?;
    configure(&conn, options.readonly, budget)?;
    ensure_schema(&conn, options.readonly, budget)?;
    if busy.is_some() {
        conn.busy_timeout(DEFAULT_BUSY_TIMEOUT)?;
    }
    Ok(conn)
}

/// Open flags for a filesystem database file.
///
/// Explicitly omits `SQLITE_OPEN_URI` (present on [`OpenFlags::default`]) so a
/// path cannot be reinterpreted as a SQLite URI (`file:…?mode=…`). `NOFOLLOW`
/// refuses to open when the final path component is a symlink. SQLite's unix
/// VFS applies that check to every component, not only the last, so
/// [`open_database`] canonicalises the parent first (see
/// [`resolve_parent_for_open`]). A symlink as the database file itself stays
/// refused: that is the path-injection hardening from 1da9204.
fn open_flags(readonly: bool) -> OpenFlags {
    let flags = OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if readonly {
        flags | OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        flags | OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    }
}

/// Validate a kindling database path before creating directories or opening
/// SQLite.
///
/// Kindling is local-first: `--db` and `KINDLING_DB_PATH` are operator
/// configuration and may point at any filesystem location. This helper does
/// **not** confine the path to a single root (that would break legitimate
/// local config and temp-dir tests). It rejects the cases that turn a path
/// into an injection:
///
/// - empty / non-UTF-8 / embedded NUL
/// - SQLite URI filenames (`file:…`) and special names (`:memory:`, `:temp:`)
/// - parent-directory segments (`..` as a whole `/` or `\` component)
///
/// Daemon routing already confines per-project DBs: `X-Kindling-Project` is
/// hashed to a 12-hex component under `kindling_home/projects/<id>/`.
pub fn validate_db_path(path: &Path) -> StoreResult<PathBuf> {
    let Some(raw) = path.to_str() else {
        return Err(StoreError::InvalidDbPath {
            path: path.display().to_string(),
            reason: "path is not valid UTF-8",
        });
    };
    if raw.is_empty() {
        return Err(StoreError::InvalidDbPath {
            path: raw.to_string(),
            reason: "path is empty",
        });
    }
    if raw.contains('\0') {
        return Err(StoreError::InvalidDbPath {
            path: raw.to_string(),
            reason: "path contains a NUL byte",
        });
    }
    if is_sqlite_special_filename(raw) {
        return Err(StoreError::InvalidDbPath {
            path: raw.to_string(),
            reason: "SQLite URI and special filenames are not allowed",
        });
    }
    // Reject `..` as a whole path component on both `/` and `\` so names like
    // `archive..old` stay valid while `../x` / `a\..\b` do not. Reconstruct
    // the PathBuf from this checked string so the sink cannot observe the
    // pre-check value.
    if contains_parent_dir_segment(raw) {
        return Err(StoreError::InvalidDbPath {
            path: raw.to_string(),
            reason: "path must not contain '..' segments",
        });
    }
    Ok(PathBuf::from(raw))
}

/// Canonicalise the parent directory of `path` so `SQLITE_OPEN_NOFOLLOW` only
/// sees the filename.
///
/// SQLite's unix VFS with that flag rejects a symlink in any path component,
/// including a directory such as macOS `/var` → `/private/var` or a linked
/// `KINDLING_HOME`. Resolving the parent keeps that protection for the
/// database file itself (the filename is joined back and is not followed)
/// while allowing a path that merely goes through a directory symlink.
///
/// If the parent does not exist (a read-only open of a missing tree), the
/// validated path is returned unchanged and SQLite reports the open failure.
fn resolve_parent_for_open(path: PathBuf) -> StoreResult<PathBuf> {
    let Some(file_name) = path.file_name() else {
        return Ok(path);
    };
    let file_name = file_name.to_os_string();
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let parent_to_resolve = parent.unwrap_or_else(|| Path::new("."));
    match std::fs::canonicalize(parent_to_resolve) {
        Ok(canonical) => Ok(canonical.join(file_name)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(path),
        Err(err) => Err(err.into()),
    }
}

/// True when `raw` has a parent-directory segment: `..` as a whole component
/// on either `/` or `\`, so Windows-style traversal is rejected on every OS.
/// Adjacent dots inside a name (`my..db`, `a..b/kindling.db`) are not segments.
fn contains_parent_dir_segment(raw: &str) -> bool {
    raw.split(['/', '\\']).any(|component| component == "..")
}

fn is_sqlite_special_filename(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("file:") || lower == ":memory:" || lower == ":temp:"
}

/// Open an in-memory database with the full schema applied. Test helper and
/// scratch-space convenience; never version-gated because it is always fresh.
pub fn open_in_memory() -> StoreResult<Connection> {
    let conn = Connection::open_in_memory()?;
    configure(&conn, false, None)?;
    ensure_schema(&conn, false, None)?;
    Ok(conn)
}

#[derive(Clone, Copy)]
struct OpenBusyBudget {
    started: Instant,
    timeout: Duration,
}

impl OpenBusyBudget {
    fn remaining(&self) -> Duration {
        self.timeout.saturating_sub(self.started.elapsed())
    }
}

fn refresh_open_timeout(conn: &Connection, budget: Option<OpenBusyBudget>) -> StoreResult<()> {
    if let Some(budget) = budget {
        conn.busy_timeout(budget.remaining())?;
    }
    Ok(())
}

fn configure(conn: &Connection, readonly: bool, budget: Option<OpenBusyBudget>) -> StoreResult<()> {
    let busy = budget.map_or(DEFAULT_BUSY_TIMEOUT, |budget| budget.remaining());
    // Set busy_timeout before any locking PRAGMA so concurrent openers wait
    // instead of failing immediately with SQLITE_BUSY.
    conn.busy_timeout(busy)?;
    if !readonly {
        // journal_mode is persistent in the DB file; read-only connections
        // inherit it and may not change it. Switching a legacy DELETE-mode DB
        // to WAL upgrades a shared lock to exclusive, where SQLite returns
        // SQLITE_BUSY immediately (without invoking busy_timeout) when two
        // connections race. Bound all retries by a single busy-timeout deadline
        // and restore DEFAULT_BUSY_TIMEOUT afterward.
        ensure_wal_mode(conn, budget.map_or(busy, |budget| budget.remaining()))?;
        refresh_open_timeout(conn, budget)?;
        // Checkpoints copy WAL frames into the database file. With FULL keyed
        // commits a macOS checkpoint must use F_FULLFSYNC too, or it could move
        // keyed rows with a plain fsync (KINTEG-015 amendment 7). A no-op on
        // other platforms.
        conn.pragma_update(None, "checkpoint_fullfsync", "ON")?;
    }
    conn.pragma_update(None, "foreign_keys", "ON")?;
    refresh_open_timeout(conn, budget)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "cache_size", -64000)?;
    Ok(())
}

fn ensure_wal_mode(conn: &Connection, timeout: Duration) -> StoreResult<()> {
    let deadline = Instant::now() + timeout;
    let retry_sleep = Duration::from_millis(10);

    let result = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        conn.busy_timeout(remaining)?;
        match conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(_) => break Ok(()),
            Err(rusqlite::Error::SqliteFailure(err, msg))
                if err.code == rusqlite::ErrorCode::DatabaseBusy =>
            {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break Err(StoreError::Sqlite(rusqlite::Error::SqliteFailure(err, msg)));
                }
                std::thread::sleep(retry_sleep.min(left));
            }
            Err(e) => break Err(e.into()),
        }
    };

    let restore = conn.busy_timeout(DEFAULT_BUSY_TIMEOUT);
    result?;
    restore?;
    Ok(())
}

/// Apply the canonical schema to a fresh database, or verify that an existing
/// database's `PRAGMA user_version` is within the supported window.
fn ensure_schema(
    conn: &Connection,
    readonly: bool,
    budget: Option<OpenBusyBudget>,
) -> StoreResult<()> {
    let contract = schema_version();
    refresh_open_timeout(conn, budget)?;
    // One statement reads both from one snapshot. A peer's bootstrap commits
    // the tables and `user_version` together; two separate reads could see
    // `user_version = 0` and then the tables, which looks like a pre-005
    // database (#476).
    let (user_version, has_tables): (i64, bool) = conn.query_row(
        "SELECT (SELECT user_version FROM pragma_user_version), \
         EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'observations')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;

    if !has_tables {
        if readonly {
            return Err(StoreError::UninitializedDatabase);
        }
        // Bootstrap atomically inside a single immediate transaction so an
        // interruption or disk-full error cannot leave schema_migrations row 7
        // committed without the generic_events tables and triggers.
        refresh_open_timeout(conn, budget)?;
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let already_initialized: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'observations')",
            [],
            |row| row.get(0),
        )?;
        if !already_initialized {
            tx.execute_batch(SCHEMA_SQL)?;
            tx.commit()?;
            return Ok(());
        }
        tx.commit()?;
        // Another opener initialized the DB while we waited on BEGIN IMMEDIATE;
        // fall through with fresh metadata to verify compatibility.
        return ensure_schema(conn, readonly, budget);
    }

    // Pre-005 TypeScript databases have tables but user_version = 0; they
    // need the TS migration runner. Anything below minCompatible is refused.
    if user_version < contract.min_compatible || user_version == 0 {
        return Err(StoreError::SchemaTooOld {
            found: user_version,
            min_compatible: contract.min_compatible,
        });
    }
    if user_version > contract.version {
        return Err(StoreError::SchemaTooNew {
            found: user_version,
            supported: contract.version,
        });
    }
    if !readonly {
        if user_version == 5 {
            refresh_open_timeout(conn, budget)?;
            conn.execute_batch(MIGRATION_006_SCOPED_KEYSET_INDEXES)?;
        }
        refresh_open_timeout(conn, budget)?;
        let has_migrations_table: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations')",
            [],
            |row| row.get(0),
        )?;
        let has_rev_7: bool = if has_migrations_table {
            refresh_open_timeout(conn, budget)?;
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 7)",
                [],
                |row| row.get(0),
            )?
        } else {
            false
        };
        if !has_rev_7 {
            refresh_open_timeout(conn, budget)?;
            conn.execute_batch(MIGRATION_007_GENERIC_EVENTS)?;
        }
        refresh_open_timeout(conn, budget)?;
        let has_rev_8: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 8)",
            [],
            |row| row.get(0),
        )?;
        if !has_rev_8 {
            refresh_open_timeout(conn, budget)?;
            conn.execute_batch(MIGRATION_008_OBSERVATION_META)?;
        }
        refresh_open_timeout(conn, budget)?;
        let has_rev_9: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 9)",
            [],
            |row| row.get(0),
        )?;
        if !has_rev_9 {
            refresh_open_timeout(conn, budget)?;
            migrate_009(conn)?;
        }
        refresh_open_timeout(conn, budget)?;
        let has_rev_10: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 10)",
            [],
            |row| row.get(0),
        )?;
        if !has_rev_10 {
            refresh_open_timeout(conn, budget)?;
            migrate_010(conn)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_sqlite_varint_decodes_known_encodings() {
        assert_eq!(read_sqlite_varint(&[0x00]), Some(0));
        assert_eq!(read_sqlite_varint(&[0x7f, 0xff]), Some(127));
        assert_eq!(read_sqlite_varint(&[0x81, 0x00]), Some(128));
        // 220_000 → 7-bit groups 13, 54, 96.
        assert_eq!(read_sqlite_varint(&[0x8d, 0xb6, 0x60]), Some(220_000));
        // Nine bytes: the last contributes all 8 bits.
        assert_eq!(read_sqlite_varint(&[0xff; 9]), Some(u64::MAX));
        assert_eq!(read_sqlite_varint(&[]), None);
        assert_eq!(read_sqlite_varint(&[0x80]), None);
    }

    #[test]
    fn validate_db_path_accepts_harmless_adjacent_dots() {
        for raw in [
            "my..db",
            "a..b/kindling.db",
            "/tmp/archive..old/kindling.db",
        ] {
            assert!(
                validate_db_path(Path::new(raw)).is_ok(),
                "expected {raw:?} to be accepted"
            );
        }
    }

    #[test]
    fn validate_db_path_rejects_parent_directory_segments() {
        for raw in ["../x", "a/../b", r"..\x", ".."] {
            assert!(
                matches!(
                    validate_db_path(Path::new(raw)),
                    Err(StoreError::InvalidDbPath { .. })
                ),
                "expected {raw:?} to be rejected as a parent-directory segment"
            );
        }
    }

    #[test]
    fn resolve_parent_for_open_canonicalises_an_existing_parent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kindling.db");
        let resolved = resolve_parent_for_open(path.clone()).unwrap();
        let expected = std::fs::canonicalize(dir.path())
            .unwrap()
            .join("kindling.db");
        assert_eq!(resolved, expected);
        assert_eq!(resolved.file_name(), path.file_name());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_parent_for_open_follows_a_directory_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let resolved = resolve_parent_for_open(link.join("kindling.db")).unwrap();
        let expected = std::fs::canonicalize(&real).unwrap().join("kindling.db");
        assert_eq!(resolved, expected);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_parent_for_open_does_not_follow_a_symlink_filename() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("kindling.db");
        std::fs::write(&real, []).unwrap();
        let link = dir.path().join("link.db");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let resolved = resolve_parent_for_open(link.clone()).unwrap();
        let expected = std::fs::canonicalize(dir.path()).unwrap().join("link.db");
        assert_eq!(resolved, expected);
        assert!(std::fs::symlink_metadata(&resolved)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn ensure_wal_mode_bounds_retries_by_single_deadline_and_restores_busy_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locked.db");
        let holder = Connection::open(&path).unwrap();
        holder
            .execute_batch("CREATE TABLE t (x INTEGER); BEGIN EXCLUSIVE;")
            .unwrap();

        let contender = Connection::open(&path).unwrap();
        let start = Instant::now();
        let err = ensure_wal_mode(&contender, Duration::from_millis(120))
            .expect_err("exclusive lock must cause WAL switch to time out");
        let elapsed = start.elapsed();

        assert!(
            matches!(
                err,
                StoreError::Sqlite(rusqlite::Error::SqliteFailure(e, _))
                    if e.code == rusqlite::ErrorCode::DatabaseBusy
            ),
            "expected DatabaseBusy, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "WAL retry exceeded single deadline bound: {elapsed:?}"
        );
        let restored_timeout_ms: i64 = contender
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(restored_timeout_ms, DEFAULT_BUSY_TIMEOUT.as_millis() as i64);

        holder.execute_batch("ROLLBACK;").unwrap();
    }

    #[test]
    fn keyed_reopen_uses_remaining_wait_and_restores_ordinary_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locked.db");
        let holder = Connection::open(&path).unwrap();
        holder
            .execute_batch("CREATE TABLE t (x INTEGER); BEGIN EXCLUSIVE;")
            .unwrap();

        let options = StoreOptions::default();
        let start = Instant::now();
        let err = open_database_with_busy_timeout(&path, &options, Some(Duration::ZERO))
            .expect_err("exclusive lock must prevent the keyed connection opening");
        assert!(matches!(
            err,
            StoreError::Sqlite(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::DatabaseBusy
        ));
        assert!(start.elapsed() < Duration::from_secs(2));

        holder.execute_batch("ROLLBACK;").unwrap();
        let conn = open_database_with_busy_timeout(&path, &options, Some(Duration::ZERO))
            .expect("keyed connection opens after exclusive lock is released");
        let timeout_ms: i64 = conn
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(timeout_ms, DEFAULT_BUSY_TIMEOUT.as_millis() as i64);
    }

    #[test]
    fn fresh_bootstrap_is_atomic_under_concurrent_opens() {
        use std::sync::{Arc, Barrier};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fresh-race.db");
        let threads = 8;
        let barrier = Arc::new(Barrier::new(threads));
        let mut handles = Vec::with_capacity(threads);

        for _ in 0..threads {
            let p = path.clone();
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                let conn = open_database(&p, &StoreOptions { readonly: false }).unwrap();
                let uv: i64 = conn
                    .query_row("PRAGMA user_version", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(uv, 6);
                let has_ge: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'generic_events')",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert!(has_ge);
            }));
        }

        for h in handles {
            h.join().expect("concurrent fresh open must succeed");
        }
    }

    /// #476: a peer's bootstrap that commits in the middle of this opener's
    /// schema check must not look like a pre-005 database. The authorizer runs
    /// while a statement is prepared, before it reads anything, so the peer
    /// commits exactly when this opener first prepares a read of the schema
    /// table: after any earlier `PRAGMA user_version` read, before the table
    /// check.
    #[test]
    fn a_peer_bootstrap_during_the_schema_check_is_seen_whole() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

        let dir = tempfile::tempdir().unwrap();
        let path = resolve_parent_for_open(dir.path().join("peer-bootstrap.db")).unwrap();
        let mut conn = Connection::open_with_flags(&path, open_flags(false)).unwrap();
        configure(&conn, false, None).unwrap();

        let peer_path = path.clone();
        let mut fired = false;
        conn.authorizer(Some(move |ctx: AuthContext<'_>| {
            let schema_read = matches!(
                ctx.action,
                AuthAction::Read { table_name, .. }
                    if table_name == "sqlite_master" || table_name == "sqlite_schema"
            );
            if schema_read && !fired {
                fired = true;
                open_database(&peer_path, &StoreOptions { readonly: false })
                    .expect("the peer bootstraps the fresh database");
            }
            Authorization::Allow
        }))
        .unwrap();

        ensure_schema(&conn, false, None)
            .expect("an opener racing a peer's bootstrap opens the peer's database");
        conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .unwrap();
        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, 6);
    }
}
