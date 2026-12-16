-- kindling SQLite Schema Contract
-- =================================
-- Canonical DDL reflecting the state after all migrations (through 010).
-- Both the TypeScript store (better-sqlite3) and the Rust crate MUST produce
-- an identical structure when creating a fresh database.
--
-- See README.md in this directory for update rules and breaking-change policy.

-- Runtime minimum-reader floor — readable from any SQLite client via:
--   PRAGMA user_version;
-- Must match the "minReader" field in version.json. The current schema
-- revision is MAX(schema_migrations.version) and matches "version" in
-- version.json.
PRAGMA user_version = 6;

-- ============================================================================
-- Core tables
-- ============================================================================

-- Tracks which migrations have been applied (used by the TypeScript runner).
CREATE TABLE IF NOT EXISTS schema_migrations (
  version     INTEGER PRIMARY KEY,
  name        TEXT    NOT NULL,
  applied_at  INTEGER NOT NULL          -- epoch milliseconds
);

-- Seed migration history so the TypeScript runner (which checks
-- schema_migrations to determine the current version) does not attempt
-- to replay migrations against an already-complete schema.
INSERT OR IGNORE INTO schema_migrations (version, name, applied_at) VALUES
  (1, '001_init',                  0),
  (2, '002_fts',                   0),
  (3, '003_indexes',               0),
  (4, '004_denormalize_scopes',    0),
  (5, '005_pragma_user_version',   0),
  (6, '006_scoped_keyset_indexes', 0),
  (7, '007_generic_events',        0),
  (8, '008_observation_meta',      0),
  (9, '009_fts_redacted_guard',    0),
  (10, '010_summary_redaction',    0);

-- Atomic units of captured context.
CREATE TABLE IF NOT EXISTS observations (
  id          TEXT    PRIMARY KEY,
  kind        TEXT    NOT NULL CHECK(kind IN (
                'tool_call',
                'command',
                'file_diff',
                'error',
                'message',
                'node_start',
                'node_end',
                'node_output',
                'node_error'
              )),
  content     TEXT    NOT NULL,
  provenance  TEXT    NOT NULL DEFAULT '{}',   -- JSON blob
  ts          INTEGER NOT NULL,                -- epoch milliseconds
  scope_ids   TEXT    NOT NULL DEFAULT '{}',   -- JSON blob (legacy, kept for compat)
  redacted    INTEGER NOT NULL DEFAULT 0 CHECK(redacted IN (0, 1)),
  -- Denormalized scope columns (migration 004) — prefer these over scope_ids
  session_id  TEXT,
  repo_id     TEXT,
  agent_id    TEXT,
  user_id     TEXT
);

-- Bounded units that group observations.
CREATE TABLE IF NOT EXISTS capsules (
  id          TEXT    PRIMARY KEY,
  type        TEXT    NOT NULL CHECK(type IN ('session', 'pocketflow_node')),
  intent      TEXT    NOT NULL,
  status      TEXT    NOT NULL CHECK(status IN ('open', 'closed')) DEFAULT 'open',
  opened_at   INTEGER NOT NULL,                -- epoch milliseconds
  closed_at   INTEGER,                         -- epoch milliseconds, NULL while open
  scope_ids   TEXT    NOT NULL DEFAULT '{}',   -- JSON blob (legacy, kept for compat)
  -- Denormalized scope columns (migration 004)
  session_id  TEXT,
  repo_id     TEXT,
  agent_id    TEXT,
  user_id     TEXT
);

-- Many-to-many relationship between capsules and observations (with ordering).
CREATE TABLE IF NOT EXISTS capsule_observations (
  capsule_id     TEXT    NOT NULL,
  observation_id TEXT    NOT NULL,
  seq            INTEGER NOT NULL,             -- ordering within capsule
  PRIMARY KEY (capsule_id, observation_id),
  FOREIGN KEY (capsule_id)     REFERENCES capsules(id)     ON DELETE CASCADE,
  FOREIGN KEY (observation_id) REFERENCES observations(id) ON DELETE CASCADE
);

-- AI-generated summaries of closed capsules.
CREATE TABLE IF NOT EXISTS summaries (
  id             TEXT    PRIMARY KEY,
  capsule_id     TEXT    NOT NULL UNIQUE,
  content        TEXT    NOT NULL,
  confidence     REAL    NOT NULL CHECK(confidence >= 0.0 AND confidence <= 1.0),
  created_at     INTEGER NOT NULL,             -- epoch milliseconds
  evidence_refs  TEXT    NOT NULL DEFAULT '[]', -- JSON array of observation IDs
  -- Revision 10 (GH-365): set by the triggers below once the capsule holds a
  -- redacted observation; the content is then '[redacted]'. Added by
  -- ALTER TABLE on migrated databases, so it is the last column.
  redacted       INTEGER NOT NULL DEFAULT 0 CHECK(redacted IN (0, 1)),
  FOREIGN KEY (capsule_id) REFERENCES capsules(id) ON DELETE CASCADE
);

-- User-controlled priority content (non-evictable until expired/removed).
CREATE TABLE IF NOT EXISTS pins (
  id          TEXT    PRIMARY KEY,
  target_type TEXT    NOT NULL CHECK(target_type IN ('observation', 'summary')),
  target_id   TEXT    NOT NULL,
  reason      TEXT,
  created_at  INTEGER NOT NULL,                -- epoch milliseconds
  expires_at  INTEGER,                         -- epoch milliseconds, NULL = no expiry
  scope_ids   TEXT    NOT NULL DEFAULT '{}',   -- JSON blob (legacy, kept for compat)
  -- Denormalized scope columns (migration 004)
  session_id  TEXT,
  repo_id     TEXT,
  agent_id    TEXT,
  user_id     TEXT
);

-- ============================================================================
-- Full-Text Search (FTS5)
-- ============================================================================
-- IMPORTANT: The tokenizer MUST be 'porter unicode61' in both TypeScript and
-- Rust implementations. Changing the tokenizer is a BREAKING CHANGE — it
-- invalidates existing FTS indexes and produces different search results.
-- Porter stemming + Unicode normalization ensures consistent full-text search
-- across languages and implementations.

-- FTS index over observations.content (external content table).
CREATE VIRTUAL TABLE IF NOT EXISTS observations_fts USING fts5(
  content,
  content='observations',
  content_rowid='rowid',
  tokenize='porter unicode61'
);

-- FTS index over summaries.content (external content table).
CREATE VIRTUAL TABLE IF NOT EXISTS summaries_fts USING fts5(
  content,
  content='summaries',
  content_rowid='rowid',
  tokenize='porter unicode61'
);

-- ============================================================================
-- Triggers — keep FTS indexes in sync with content tables
-- ============================================================================

-- observations_fts sync
CREATE TRIGGER IF NOT EXISTS observations_fts_insert
AFTER INSERT ON observations
WHEN NEW.redacted = 0
BEGIN
  INSERT INTO observations_fts(rowid, content) VALUES (NEW.rowid, NEW.content);
END;

-- Redacted rows are never indexed, so the update and delete triggers send
-- FTS5 a 'delete' only for a row that was (OLD.redacted = 0). A 'delete' for
-- a row FTS5 never stored silently corrupts the index (GH-321). Never repair
-- this table with 'rebuild': it would index every redacted row.
CREATE TRIGGER IF NOT EXISTS observations_fts_update
AFTER UPDATE ON observations
BEGIN
  INSERT INTO observations_fts(observations_fts, rowid, content)
    SELECT 'delete', OLD.rowid, OLD.content WHERE OLD.redacted = 0;
  INSERT INTO observations_fts(rowid, content) SELECT NEW.rowid, NEW.content WHERE NEW.redacted = 0;
END;

CREATE TRIGGER IF NOT EXISTS observations_fts_delete
AFTER DELETE ON observations
BEGIN
  INSERT INTO observations_fts(observations_fts, rowid, content)
    SELECT 'delete', OLD.rowid, OLD.content WHERE OLD.redacted = 0;
END;

-- summaries_fts sync (revision 10). Like observations, a redacted summary is
-- never indexed, so 'delete' is sent only for a row that was (OLD.redacted =
-- 0). The insert trigger also redacts a summary written for a capsule that
-- already holds a redacted observation. It does that in the same trigger,
-- after indexing the row, so the UPDATE's 'delete' always finds the entry:
-- a separate trigger could fire first, and SQLite does not fix the order.
CREATE TRIGGER IF NOT EXISTS summaries_fts_insert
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

CREATE TRIGGER IF NOT EXISTS summaries_fts_update
AFTER UPDATE ON summaries
BEGIN
  INSERT INTO summaries_fts(summaries_fts, rowid, content)
    SELECT 'delete', OLD.rowid, OLD.content WHERE OLD.redacted = 0;
  INSERT INTO summaries_fts(rowid, content) SELECT NEW.rowid, NEW.content WHERE NEW.redacted = 0;
END;

CREATE TRIGGER IF NOT EXISTS summaries_fts_delete
AFTER DELETE ON summaries
BEGIN
  INSERT INTO summaries_fts(summaries_fts, rowid, content)
    SELECT 'delete', OLD.rowid, OLD.content WHERE OLD.redacted = 0;
END;

-- Summary redaction (revision 10, GH-365). Forgetting an observation redacts
-- the summary of every capsule that holds it, and linking a redacted
-- observation into a capsule redacts that capsule's summary. Both only
-- UPDATE summaries, so no older writer's statement can fail because of them.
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

-- ============================================================================
-- Indexes
-- ============================================================================

-- Observations
CREATE INDEX IF NOT EXISTS idx_observations_ts        ON observations(ts DESC);
CREATE INDEX IF NOT EXISTS idx_observations_kind       ON observations(kind);
CREATE INDEX IF NOT EXISTS idx_obs_session_ts          ON observations(session_id, ts ASC, id ASC) WHERE session_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_obs_repo_ts             ON observations(repo_id, ts ASC, id ASC)    WHERE repo_id IS NOT NULL;

-- Capsules
CREATE INDEX IF NOT EXISTS idx_capsules_opened_at      ON capsules(opened_at DESC);
CREATE INDEX IF NOT EXISTS idx_caps_status_session      ON capsules(status, session_id)      WHERE session_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_caps_repo                ON capsules(repo_id)                  WHERE repo_id IS NOT NULL;

-- Capsule-observations
CREATE INDEX IF NOT EXISTS idx_capsule_observations_capsule     ON capsule_observations(capsule_id, seq);
CREATE INDEX IF NOT EXISTS idx_capsule_observations_observation ON capsule_observations(observation_id);

-- Summaries
CREATE INDEX IF NOT EXISTS idx_summaries_capsule       ON summaries(capsule_id);
CREATE INDEX IF NOT EXISTS idx_summaries_created_at    ON summaries(created_at DESC);

-- Pins
CREATE INDEX IF NOT EXISTS idx_pins_expires_at         ON pins(expires_at)    WHERE expires_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_pins_target             ON pins(target_type, target_id);
CREATE INDEX IF NOT EXISTS idx_pins_session_id         ON pins(session_id)    WHERE session_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_pins_repo_id            ON pins(repo_id)       WHERE repo_id IS NOT NULL;

-- ============================================================================
-- Generic Events (revision 7, additive — decoupled from core tables and FTS)
-- ============================================================================

-- Opaque, versioned keyed generic events. No foreign key, trigger, or CHECK
-- coupling to observations, capsules, summaries, pins, or FTS tables.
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
  payload           BLOB,                -- NULL once tombstoned by forget
  committed_at      INTEGER NOT NULL,    -- epoch milliseconds
  redacted_at       INTEGER,             -- epoch milliseconds, set once
  detector_version  INTEGER NOT NULL,
  UNIQUE(schema_name, event_key)
);

-- Single-row usage counter for live generic_events payload bytes and row count.
CREATE TABLE IF NOT EXISTS generic_event_usage (
  id            INTEGER PRIMARY KEY CHECK(id = 1),
  payload_bytes INTEGER NOT NULL DEFAULT 0,
  event_count   INTEGER NOT NULL DEFAULT 0
);

INSERT OR IGNORE INTO generic_event_usage (id, payload_bytes, event_count)
  VALUES (1, 0, 0);

-- Maintain generic_event_usage on INSERT, UPDATE, and DELETE.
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

-- ============================================================================
-- Observation metadata (revision 8, additive)
-- ============================================================================

-- A narrow copy of the observation columns that retrieval filters and ranks
-- on. The candidate scan joins this table instead of `observations`, whose
-- wide rows keep these columns behind `content` and its overflow pages. Kept
-- in sync with `observations` by the triggers below, so writers that predate
-- revision 8 keep it current too. Not a source of truth: hydration still
-- reads `observations`.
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
