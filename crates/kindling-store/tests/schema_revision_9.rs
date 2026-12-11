//! Schema revision 9 tests (GH-321): the observations FTS triggers never
//! send FTS5 a `'delete'` for a row that was never indexed (a redacted one).
//!
//! - Repeat redaction, updates of redacted rows and deletes of redacted rows
//!   leave `observations_fts` identical to a freshly built index.
//! - A revision-8 database whose index was damaged by a double forget is
//!   repaired on its first writable open, without indexing redacted rows and
//!   without changing `user_version`; a read-only open does not migrate.
//! - Migration 009 is idempotent under racing opens, and skips the re-index
//!   when no row is redacted.
//! - Every path to revision 9 (fresh, repaired, re-index skipped, racing)
//!   ends with the guarded triggers, proven by their SQL and by a repeat
//!   forget and delete.

use std::path::Path;
use std::sync::{Arc, Barrier};

use kindling_store::{open_database, SqliteKindlingStore, StoreOptions};
use rusqlite::Connection;

/// The triggers revision 8 and earlier shipped: they always send `'delete'`.
const OLD_TRIGGERS: &str = r#"
DROP TRIGGER observations_fts_update;
DROP TRIGGER observations_fts_delete;
CREATE TRIGGER observations_fts_update
AFTER UPDATE ON observations
BEGIN
  INSERT INTO observations_fts(observations_fts, rowid, content) VALUES('delete', OLD.rowid, OLD.content);
  INSERT INTO observations_fts(rowid, content) SELECT NEW.rowid, NEW.content WHERE NEW.redacted = 0;
END;
CREATE TRIGGER observations_fts_delete
AFTER DELETE ON observations
BEGIN
  INSERT INTO observations_fts(observations_fts, rowid, content) VALUES('delete', OLD.rowid, OLD.content);
END;
"#;

type Hits = Vec<(i64, Option<f64>)>;

fn hits(conn: &Connection, table: &str, term: &str) -> Hits {
    let quoted = format!("\"{}\"", term.replace('"', "\"\""));
    let mut stmt = conn
        .prepare(&format!(
            "SELECT rowid, bm25({table}) FROM {table} WHERE {table} MATCH ?1 ORDER BY rowid"
        ))
        .unwrap();
    stmt.query_map([quoted], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn vocab(conn: &Connection, vocab_table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("SELECT term FROM {vocab_table} ORDER BY term"))
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The terms on which `observations_fts` disagrees with a freshly built FTS5
/// index over the non-redacted observations, sorted and deduplicated. An empty
/// list means the two indexes rank every shared term identically.
///
/// FTS5's own `integrity-check` can't be used: it reports a selectively
/// indexed external-content table as malformed even when it is healthy.
/// Damage from a stray `'delete'` shows up as different (or NULL) `bm25`
/// scores, so compare matches and scores term by term.
fn fts_disagreements(conn: &Connection) -> Vec<String> {
    conn.execute_batch(
        "DROP TABLE IF EXISTS temp.ref_fts;
         DROP TABLE IF EXISTS temp.ref_vocab;
         DROP TABLE IF EXISTS temp.obs_vocab;
         CREATE VIRTUAL TABLE temp.ref_fts USING fts5(content, tokenize='porter unicode61');
         INSERT INTO temp.ref_fts(rowid, content)
           SELECT rowid, content FROM observations WHERE redacted = 0;
         CREATE VIRTUAL TABLE temp.ref_vocab USING fts5vocab('temp', 'ref_fts', 'row');
         CREATE VIRTUAL TABLE temp.obs_vocab USING fts5vocab('main', 'observations_fts', 'row');",
    )
    .unwrap();
    let ref_terms = vocab(conn, "temp.ref_vocab");
    let obs_terms = vocab(conn, "temp.obs_vocab");
    let mut terms = ref_terms;
    terms.extend(obs_terms);
    terms.sort();
    terms.dedup();
    assert!(!terms.is_empty(), "expected some indexed terms");
    let mut disagreements = Vec::new();
    for term in &terms {
        if hits(conn, "observations_fts", term) != hits(conn, "ref_fts", term) {
            disagreements.push(term.clone());
        }
    }
    conn.execute_batch(
        "DROP TABLE temp.obs_vocab; DROP TABLE temp.ref_vocab; DROP TABLE temp.ref_fts;",
    )
    .unwrap();
    disagreements
}

/// `observations_fts` ranks exactly like a fresh FTS5 index over the
/// non-redacted observations.
fn assert_fts_consistent(conn: &Connection) {
    let disagreements = fts_disagreements(conn);
    assert!(
        disagreements.is_empty(),
        "observations_fts disagrees with a fresh index for terms {disagreements:?}"
    );
}

/// No forgotten row is in the index (its `[redacted]` placeholder included).
fn assert_no_redacted_indexed(conn: &Connection) {
    let leaked: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM observations_fts f JOIN observations o ON o.rowid = f.rowid
              WHERE observations_fts MATCH 'redacted' AND o.redacted = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0, "redacted rows must not be indexed");
}

fn has_migration(conn: &Connection, version: i64) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
        [version],
        |row| row.get(0),
    )
    .unwrap()
}

fn user_version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

fn insert(conn: &Connection, id: &str, content: &str) {
    conn.execute(
        "INSERT INTO observations (id, kind, content, provenance, ts, scope_ids, redacted, session_id, repo_id, agent_id, user_id)
         VALUES (?1, 'message', ?2, '{}', 1000, '{}', 0, 's1', NULL, NULL, NULL)",
        rusqlite::params![id, content],
    )
    .unwrap();
}

fn seed(conn: &Connection) {
    for i in 0..5 {
        insert(conn, &format!("o{i}"), &format!("alpha beta redacted {i}"));
    }
}

fn redact(conn: &Connection, id: &str) {
    conn.execute(
        "UPDATE observations SET content = '[redacted]', redacted = 1 WHERE id = ?1",
        [id],
    )
    .unwrap();
}

/// A retrieve-style ranked query (what failed with `fts_rank` NULL).
fn ranked_ok(conn: &Connection, query: &str) -> usize {
    let mut stmt = conn
        .prepare(
            "SELECT o.id, bm25(observations_fts) AS fts_rank FROM observations_fts
               JOIN observations o ON o.rowid = observations_fts.rowid
              WHERE observations_fts MATCH ?1",
        )
        .unwrap();
    let rows: Vec<(String, f64)> = stmt
        .query_map([query], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .expect("ranked query must not return a NULL rank");
    rows.len()
}

// ===== slice 1: the guarded triggers =====

#[test]
fn repeat_redaction_keeps_fts_consistent() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let conn = store.connection();
    seed(conn);
    store.redact_observation("o1").unwrap();
    assert_fts_consistent(conn);
    store
        .redact_observation("o1")
        .expect("repeat redaction is a no-op, not an error");
    assert_fts_consistent(conn);
    // A raw repeat update (older callers, other tools) is guarded too.
    redact(conn, "o1");
    assert_fts_consistent(conn);
    assert_eq!(ranked_ok(conn, "alpha"), 4);
    assert_no_redacted_indexed(conn);
}

#[test]
fn repeat_redaction_of_missing_id_still_errors() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    assert!(store.redact_observation("ghost").is_err());
}

#[test]
fn updating_a_redacted_row_keeps_fts_consistent() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let conn = store.connection();
    seed(conn);
    store.redact_observation("o2").unwrap();
    conn.execute(
        "UPDATE observations SET ts = 2000, session_id = 's2' WHERE id = 'o2'",
        [],
    )
    .unwrap();
    assert_fts_consistent(conn);
    assert_no_redacted_indexed(conn);
}

#[test]
fn deleting_a_redacted_row_keeps_fts_consistent() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let conn = store.connection();
    seed(conn);
    store.redact_observation("o3").unwrap();
    conn.execute("DELETE FROM observations WHERE id = 'o3'", [])
        .unwrap();
    assert_fts_consistent(conn);
    // Deleting an indexed row still removes it from the index.
    conn.execute("DELETE FROM observations WHERE id = 'o4'", [])
        .unwrap();
    assert_fts_consistent(conn);
    assert_eq!(ranked_ok(conn, "alpha"), 3);
}

// ===== slice 2: migration 009 repairs damaged stores =====

/// Turn a current database into a revision-8 one: the unguarded triggers and
/// no migration row 9.
fn downgrade_to_revision_8(conn: &Connection) {
    conn.execute_batch(OLD_TRIGGERS).unwrap();
    conn.execute("DELETE FROM schema_migrations WHERE version = 9", [])
        .unwrap();
}

/// A revision-8 store damaged the way GH-321 reported: forget twice.
fn damaged_revision_8_db(path: &Path) {
    let conn = open_database(path, &StoreOptions { readonly: false }).unwrap();
    downgrade_to_revision_8(&conn);
    seed(&conn);
    redact(&conn, "o1");
    redact(&conn, "o1");
    // Prove the fixture is really damaged: `observations_fts` disagrees with a
    // fresh index for exactly these terms. The double forget sends FTS5 a
    // `'delete'` for the row it already removed, so `alpha`, `beta` and
    // `redact` (stemmed from the seeded `redacted`) rank with a NULL `bm25`
    // score where a fresh index scores them, and the digit terms' scores shift
    // because the phantom entries perturb `bm25`'s document statistics.
    let disagreements = fts_disagreements(&conn);
    assert_eq!(
        disagreements,
        ["0", "2", "3", "4", "alpha", "beta", "redact"],
        "the double forget must corrupt exactly these terms"
    );
}

/// The update and delete triggers are the guarded ones: each sends FTS5 a
/// `'delete'` only for an indexed row, and none of the revision 8 triggers'
/// unconditional `'delete'` is left.
fn assert_guarded_triggers(conn: &Connection) {
    for trigger in ["observations_fts_update", "observations_fts_delete"] {
        let sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
                [trigger],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            sql.contains("WHERE OLD.redacted = 0"),
            "{trigger} must guard its 'delete': {sql}"
        );
        assert!(
            !sql.contains("VALUES('delete'"),
            "{trigger} still sends an unguarded 'delete': {sql}"
        );
    }
}

/// The triggers in place behave like the guarded ones: forgetting `id` twice,
/// then deleting it, leaves the index intact. Under the revision 8 triggers
/// both the repeat forget and the delete corrupt it.
fn assert_guard_holds(conn: &Connection, id: &str) {
    redact(conn, id);
    redact(conn, id);
    assert_fts_consistent(conn);
    conn.execute("DELETE FROM observations WHERE id = ?1", [id])
        .unwrap();
    assert_fts_consistent(conn);
    assert_no_redacted_indexed(conn);
}

#[test]
fn fresh_database_has_guarded_triggers_and_row_9() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let conn = store.connection();
    assert!(has_migration(conn, 9));
    assert_guarded_triggers(conn);
}

#[test]
fn damaged_revision_8_database_is_repaired_on_writable_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rev8.db");
    damaged_revision_8_db(&path);

    // Read-only opens never migrate.
    let ro = open_database(&path, &StoreOptions { readonly: true }).unwrap();
    assert!(!has_migration(&ro, 9));
    let uv_before = user_version(&ro);
    drop(ro);

    let conn = open_database(&path, &StoreOptions { readonly: false }).unwrap();
    assert!(has_migration(&conn, 9));
    assert_eq!(user_version(&conn), uv_before, "009 is additive");
    assert_guarded_triggers(&conn);
    assert_fts_consistent(&conn);
    assert_no_redacted_indexed(&conn);
    assert_eq!(ranked_ok(&conn, "alpha"), 4);
    assert_eq!(ranked_ok(&conn, "redacted"), 4);

    // Writes in the old style (another forget of the same row) stay safe.
    redact(&conn, "o1");
    redact(&conn, "o2");
    redact(&conn, "o2");
    assert_fts_consistent(&conn);
    assert_no_redacted_indexed(&conn);
}

#[test]
fn migration_009_skips_reindex_without_redacted_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clean.db");
    {
        let conn = open_database(&path, &StoreOptions { readonly: false }).unwrap();
        downgrade_to_revision_8(&conn);
        seed(&conn);
    }
    let segments_before: Vec<(i64, Vec<u8>)> = {
        let conn = Connection::open(&path).unwrap();
        let mut stmt = conn
            .prepare("SELECT id, block FROM observations_fts_data ORDER BY id")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        rows
    };
    let conn = open_database(&path, &StoreOptions { readonly: false }).unwrap();
    assert!(has_migration(&conn, 9));
    let segments_after: Vec<(i64, Vec<u8>)> = {
        let mut stmt = conn
            .prepare("SELECT id, block FROM observations_fts_data ORDER BY id")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        rows
    };
    assert_eq!(
        segments_before, segments_after,
        "a store with no redacted rows must not be re-indexed"
    );
    assert_fts_consistent(&conn);
    // Skipping the re-index must not skip the trigger swap.
    assert_guarded_triggers(&conn);
    assert_guard_holds(&conn, "o2");
}

fn fts_segments(conn: &Connection) -> Vec<(i64, Vec<u8>)> {
    let mut stmt = conn
        .prepare("SELECT id, block FROM observations_fts_data ORDER BY id")
        .unwrap();
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    rows
}

/// Forgotten rows alone don't trigger the re-index: only a store whose index
/// is actually damaged pays for it.
#[test]
fn migration_009_skips_reindex_when_redacted_rows_left_index_intact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("intact.db");
    {
        let conn = open_database(&path, &StoreOptions { readonly: false }).unwrap();
        downgrade_to_revision_8(&conn);
        seed(&conn);
        // Single forgets under the old triggers are correct; no damage.
        redact(&conn, "o1");
        redact(&conn, "o3");
        assert_fts_consistent(&conn);
    }
    let before = fts_segments(&Connection::open(&path).unwrap());
    let conn = open_database(&path, &StoreOptions { readonly: false }).unwrap();
    assert!(has_migration(&conn, 9));
    assert_eq!(
        before,
        fts_segments(&conn),
        "an undamaged index must not be re-indexed"
    );
    assert_fts_consistent(&conn);
    assert_no_redacted_indexed(&conn);
    // Skipping the re-index must not skip the trigger swap.
    assert_guarded_triggers(&conn);
    assert_guard_holds(&conn, "o1");
}

#[test]
fn migration_009_is_idempotent_under_racing_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    damaged_revision_8_db(&path);

    let barrier = Arc::new(Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                open_database(&path, &StoreOptions { readonly: false }).map(|_| ())
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap().expect("racing open");
    }

    let conn = open_database(&path, &StoreOptions { readonly: false }).unwrap();
    let rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version = 9",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
    assert_fts_consistent(&conn);
    assert_no_redacted_indexed(&conn);

    // Re-opening again is a no-op.
    drop(conn);
    let conn = open_database(&path, &StoreOptions { readonly: false }).unwrap();
    assert_fts_consistent(&conn);
    assert_guarded_triggers(&conn);
    assert_guard_holds(&conn, "o2");
}
