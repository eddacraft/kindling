//! Schema revision 10 tests (GH-365, SUMM-001): `summaries.redacted`.
//!
//! - A fresh database has the column, the triggers and migration row 10, with
//!   `user_version` still at `minReader`.
//! - Redacting an observation redacts the summary of every capsule holding it;
//!   a summary written, or a link added, after the redaction is redacted too.
//!   A redacted summary's content is `[redacted]` and it is not in
//!   `summaries_fts`, which stays identical to a fresh index.
//! - A revision-9 database is backfilled on its first writable open without
//!   changing `user_version`; a read-only open does not migrate, but still
//!   hides tainted summaries through the read-time fallback.
//! - The backfill is idempotent, and migration 010 is idempotent under racing
//!   opens. A connection opened before the migration sees its result.
//! - Writes from a binary that predates revision 10 (0.5-style) keep working
//!   on a migrated database and still redact summaries.

use std::path::Path;
use std::sync::{Arc, Barrier};

use kindling_store::{open_database, SqliteKindlingStore, StoreOptions};
use kindling_types::ScopeIds;
use rusqlite::Connection;

/// The `summaries_fts` triggers revision 9 and earlier shipped.
const REVISION_9_SUMMARY_TRIGGERS: &str = r#"
DROP TRIGGER summaries_fts_insert;
DROP TRIGGER summaries_fts_update;
DROP TRIGGER summaries_fts_delete;
CREATE TRIGGER summaries_fts_insert
AFTER INSERT ON summaries
BEGIN
  INSERT INTO summaries_fts(rowid, content) VALUES (NEW.rowid, NEW.content);
END;
CREATE TRIGGER summaries_fts_update
AFTER UPDATE ON summaries
BEGIN
  INSERT INTO summaries_fts(summaries_fts, rowid, content) VALUES('delete', OLD.rowid, OLD.content);
  INSERT INTO summaries_fts(rowid, content) VALUES (NEW.rowid, NEW.content);
END;
CREATE TRIGGER summaries_fts_delete
AFTER DELETE ON summaries
BEGIN
  INSERT INTO summaries_fts(summaries_fts, rowid, content) VALUES('delete', OLD.rowid, OLD.content);
END;
"#;

const REVISION_10_TRIGGERS: [&str; 5] = [
    "summaries_fts_insert",
    "summaries_fts_update",
    "summaries_fts_delete",
    "observations_redact_summaries",
    "capsule_observations_redact_summaries",
];

/// Turn a current database into a revision-9 one: the old summary FTS
/// triggers, no redaction triggers, no `summaries.redacted`, no row 10.
fn downgrade_to_revision_9(conn: &Connection) {
    conn.execute_batch(REVISION_9_SUMMARY_TRIGGERS).unwrap();
    conn.execute_batch(
        "DROP TRIGGER observations_redact_summaries;
         DROP TRIGGER capsule_observations_redact_summaries;
         ALTER TABLE summaries DROP COLUMN redacted;
         DELETE FROM schema_migrations WHERE version = 10;",
    )
    .unwrap();
}

fn has_migration(conn: &Connection, version: i64) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
        [version],
        |row| row.get(0),
    )
    .unwrap()
}

fn has_column(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('summaries') WHERE name = 'redacted')",
        [],
        |row| row.get(0),
    )
    .unwrap()
}

fn user_version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

fn assert_triggers(conn: &Connection) {
    for trigger in REVISION_10_TRIGGERS {
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'trigger' AND name = ?1)",
                [trigger],
                |row| row.get(0),
            )
            .unwrap();
        assert!(exists, "missing trigger {trigger}");
    }
}

// ---- 0.5-style writes: the statements a revision-9 binary issues ----

fn insert_observation(conn: &Connection, id: &str, content: &str) {
    conn.execute(
        "INSERT INTO observations (id, kind, content, provenance, ts, scope_ids, redacted, session_id, repo_id, agent_id, user_id)
         VALUES (?1, 'message', ?2, '{}', 1000, '{}', 0, NULL, 'r1', NULL, NULL)",
        [id, content],
    )
    .unwrap();
}

fn insert_capsule(conn: &Connection, id: &str) {
    conn.execute(
        "INSERT INTO capsules (id, type, intent, status, opened_at, closed_at, scope_ids, session_id, repo_id, agent_id, user_id)
         VALUES (?1, 'session', 'work', 'closed', 1000, 2000, '{}', NULL, 'r1', NULL, NULL)",
        [id],
    )
    .unwrap();
}

fn link(conn: &Connection, capsule: &str, observation: &str, seq: i64) {
    conn.execute(
        "INSERT INTO capsule_observations (capsule_id, observation_id, seq) VALUES (?1, ?2, ?3)",
        rusqlite::params![capsule, observation, seq],
    )
    .unwrap();
}

fn insert_summary(conn: &Connection, id: &str, capsule: &str, content: &str, created_at: i64) {
    conn.execute(
        "INSERT INTO summaries (id, capsule_id, content, confidence, created_at, evidence_refs)
         VALUES (?1, ?2, ?3, 0.9, ?4, '[]')",
        rusqlite::params![id, capsule, content, created_at],
    )
    .unwrap();
}

fn forget(conn: &Connection, observation: &str) {
    conn.execute(
        "UPDATE observations SET content = '[redacted]', redacted = 1 WHERE id = ?1 AND redacted = 0",
        [observation],
    )
    .unwrap();
}

/// Two closed capsules with a summary each: `cap-secret` (summary
/// `sum-secret`, which restates `obs-secret`) and `cap-kept` (`sum-kept`).
fn seed(conn: &Connection) {
    insert_observation(conn, "obs-secret", "the password is swordfish");
    insert_observation(conn, "obs-other", "harmless note");
    insert_observation(conn, "obs-kept", "kept note");
    insert_capsule(conn, "cap-secret");
    insert_capsule(conn, "cap-kept");
    link(conn, "cap-secret", "obs-secret", 0);
    link(conn, "cap-secret", "obs-other", 1);
    link(conn, "cap-kept", "obs-kept", 0);
    insert_summary(conn, "sum-kept", "cap-kept", "kept zebra summary", 1500);
    insert_summary(
        conn,
        "sum-secret",
        "cap-secret",
        "we set swordfish as the password",
        2500,
    );
}

/// `(content, redacted)` of a summary; `redacted` is `None` without the column.
fn summary_state(conn: &Connection, id: &str) -> (String, Option<i64>) {
    let sql = if has_column(conn) {
        "SELECT content, redacted FROM summaries WHERE id = ?1"
    } else {
        "SELECT content, NULL FROM summaries WHERE id = ?1"
    };
    conn.query_row(sql, [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
}

fn assert_redacted(conn: &Connection, id: &str) {
    assert_eq!(
        summary_state(conn, id),
        ("[redacted]".to_string(), Some(1)),
        "{id}"
    );
}

/// Every term on which `summaries_fts` disagrees with a fresh FTS5 index over
/// the unredacted summaries; empty means they match and nothing redacted is
/// indexed (its placeholder included).
fn summary_fts_disagreements(conn: &Connection) -> Vec<String> {
    conn.execute_batch(
        "DROP TABLE IF EXISTS temp.ref_fts;
         DROP TABLE IF EXISTS temp.ref_vocab;
         DROP TABLE IF EXISTS temp.sum_vocab;
         CREATE VIRTUAL TABLE temp.ref_fts USING fts5(content, tokenize='porter unicode61');
         INSERT INTO temp.ref_fts(rowid, content)
           SELECT rowid, content FROM summaries WHERE redacted = 0;
         CREATE VIRTUAL TABLE temp.ref_vocab USING fts5vocab('temp', 'ref_fts', 'row');
         CREATE VIRTUAL TABLE temp.sum_vocab USING fts5vocab('main', 'summaries_fts', 'row');",
    )
    .unwrap();
    let terms = |table: &str| -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("SELECT term FROM {table} ORDER BY term"))
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let mut all = terms("temp.ref_vocab");
    all.extend(terms("temp.sum_vocab"));
    all.sort();
    all.dedup();
    let hits = |table: &str, term: &str| -> Vec<(i64, Option<f64>)> {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT rowid, bm25({table}) FROM {table} WHERE {table} MATCH ?1 ORDER BY rowid"
            ))
            .unwrap();
        stmt.query_map([format!("\"{term}\"")], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let disagreements = all
        .into_iter()
        .filter(|term| hits("summaries_fts", term) != hits("ref_fts", term))
        .collect();
    conn.execute_batch(
        "DROP TABLE temp.sum_vocab; DROP TABLE temp.ref_vocab; DROP TABLE temp.ref_fts;",
    )
    .unwrap();
    disagreements
}

fn assert_fts_consistent(conn: &Connection) {
    let disagreements = summary_fts_disagreements(conn);
    assert!(
        disagreements.is_empty(),
        "summaries_fts disagrees with a fresh index for terms {disagreements:?}"
    );
    let placeholder_hits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM summaries_fts WHERE summaries_fts MATCH 'redacted'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        placeholder_hits, 0,
        "redacted summaries must not be indexed"
    );
}

fn repo_scope() -> ScopeIds {
    ScopeIds {
        repo_id: Some("r1".to_string()),
        ..Default::default()
    }
}

fn revision_9_db(path: &Path) {
    let conn = open_database(path, &StoreOptions { readonly: false }).unwrap();
    downgrade_to_revision_9(&conn);
    seed(&conn);
    forget(&conn, "obs-secret");
    // Before revision 10 the summary keeps its text.
    assert_eq!(
        summary_state(&conn, "sum-secret").0,
        "we set swordfish as the password"
    );
}

#[test]
fn fresh_database_has_the_column_triggers_and_row_10() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let conn = store.connection();
    assert!(has_column(conn));
    assert!(has_migration(conn, 10));
    assert_triggers(conn);
    assert_eq!(user_version(conn), 6);
}

#[test]
fn forget_redacts_summaries_of_every_capsule_holding_the_observation() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let conn = store.connection();
    seed(conn);
    // A second capsule also holds the secret observation.
    insert_capsule(conn, "cap-also");
    link(conn, "cap-also", "obs-secret", 0);
    insert_summary(conn, "sum-also", "cap-also", "also swordfish", 2600);
    assert_fts_consistent(conn);

    store.redact_observation("obs-secret").unwrap();
    assert_redacted(conn, "sum-secret");
    assert_redacted(conn, "sum-also");
    assert_eq!(
        summary_state(conn, "sum-kept"),
        ("kept zebra summary".to_string(), Some(0))
    );
    assert_fts_consistent(conn);

    // A repeat forget changes nothing and keeps the index sound.
    store.redact_observation("obs-secret").unwrap();
    assert_fts_consistent(conn);

    // Retrieval paths skip the redacted summaries and fall back.
    let current = store
        .latest_closed_summary_for_scope(&repo_scope())
        .unwrap()
        .expect("fallback");
    assert_eq!(current.id, "sum-kept");
    let latest = store
        .latest_summary_for_scope(Some(&repo_scope()))
        .unwrap()
        .expect("fallback");
    assert_eq!(latest.id, "sum-kept");
    assert!(store
        .get_unredacted_summary_by_id("sum-secret")
        .unwrap()
        .is_none());
    assert_eq!(
        store
            .get_summary_by_id("sum-secret")
            .unwrap()
            .unwrap()
            .content,
        "[redacted]"
    );

    // Deleting a redacted summary sends FTS5 no stray 'delete'.
    conn.execute("DELETE FROM summaries WHERE id = 'sum-also'", [])
        .unwrap();
    assert_fts_consistent(conn);
}

#[test]
fn summary_written_or_linked_after_the_forget_is_redacted() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let conn = store.connection();
    // Forget, then close: the summary insert sees the redacted observation.
    insert_observation(conn, "obs-1", "swordfish");
    insert_capsule(conn, "cap-1");
    link(conn, "cap-1", "obs-1", 0);
    store.redact_observation("obs-1").unwrap();
    insert_summary(conn, "sum-1", "cap-1", "swordfish again", 2000);
    assert_redacted(conn, "sum-1");

    // A redacted observation linked into a capsule that already has a
    // summary (as an import can do) redacts it.
    insert_observation(conn, "obs-2", "fine");
    insert_capsule(conn, "cap-2");
    link(conn, "cap-2", "obs-2", 0);
    insert_summary(conn, "sum-2", "cap-2", "swordfish summary", 2100);
    assert_eq!(summary_state(conn, "sum-2").1, Some(0));
    link(conn, "cap-2", "obs-1", 1);
    assert_redacted(conn, "sum-2");

    // A row inserted already flagged keeps no other content.
    insert_capsule(conn, "cap-3");
    conn.execute(
        "INSERT INTO summaries (id, capsule_id, content, confidence, created_at, redacted)
         VALUES ('sum-3', 'cap-3', 'swordfish flagged', 0.5, 2200, 1)",
        [],
    )
    .unwrap();
    assert_redacted(conn, "sum-3");
    assert_fts_consistent(conn);
}

#[test]
fn every_summary_in_the_probe_window_redacted_still_falls_back() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let conn = store.connection();
    insert_observation(conn, "obs-old", "old");
    insert_capsule(conn, "cap-old");
    link(conn, "cap-old", "obs-old", 0);
    insert_summary(conn, "sum-old", "cap-old", "the eligible one", 1);
    insert_observation(conn, "obs-secret", "secret");
    // More redacted summaries than the probe examines (256).
    for i in 0..300 {
        let cap = format!("cap-{i}");
        insert_capsule(conn, &cap);
        link(conn, &cap, "obs-secret", 0);
        insert_summary(conn, &format!("sum-{i}"), &cap, "secret", 10 + i);
    }
    store.redact_observation("obs-secret").unwrap();
    let current = store
        .latest_closed_summary_for_scope(&repo_scope())
        .unwrap()
        .expect("fallback");
    assert_eq!(current.id, "sum-old");
    let current = store
        .latest_closed_summary_for_scope(&ScopeIds::default())
        .unwrap()
        .expect("fallback");
    assert_eq!(current.id, "sum-old");
}

#[test]
fn revision_9_database_is_backfilled_on_writable_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rev9.db");
    revision_9_db(&path);

    // A read-only open does not migrate, but hides the tainted summary.
    let ro =
        SqliteKindlingStore::open_with_options(&path, &StoreOptions { readonly: true }).unwrap();
    assert!(!has_column(ro.connection()));
    assert!(!has_migration(ro.connection(), 10));
    let uv_before = user_version(ro.connection());
    let current = ro
        .latest_closed_summary_for_scope(&repo_scope())
        .unwrap()
        .expect("fallback");
    assert_eq!(current.id, "sum-kept");
    assert!(ro
        .get_unredacted_summary_by_id("sum-secret")
        .unwrap()
        .is_none());
    drop(ro);

    let rw = open_database(&path, &StoreOptions { readonly: false }).unwrap();
    assert!(has_migration(&rw, 10));
    assert_triggers(&rw);
    assert_eq!(
        user_version(&rw),
        uv_before,
        "an additive revision keeps user_version"
    );
    assert_redacted(&rw, "sum-secret");
    assert_eq!(summary_state(&rw, "sum-kept").1, Some(0));
    assert_fts_consistent(&rw);

    // The recreated triggers work on the migrated database.
    forget(&rw, "obs-kept");
    assert_redacted(&rw, "sum-kept");
    assert_fts_consistent(&rw);
}

#[test]
fn backfill_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rev9.db");
    revision_9_db(&path);
    drop(open_database(&path, &StoreOptions { readonly: false }).unwrap());

    let snapshot = |conn: &Connection| -> Vec<(String, String, i64)> {
        let mut stmt = conn
            .prepare("SELECT id, content, redacted FROM summaries ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let conn = open_database(&path, &StoreOptions { readonly: false }).unwrap();
    let before = snapshot(&conn);
    // Forget row 10 so the next open runs the whole migration again over an
    // already-migrated database.
    conn.execute("DELETE FROM schema_migrations WHERE version = 10", [])
        .unwrap();
    drop(conn);
    let conn = open_database(&path, &StoreOptions { readonly: false }).unwrap();
    assert!(has_migration(&conn, 10));
    assert_eq!(snapshot(&conn), before);
    assert_triggers(&conn);
    assert_fts_consistent(&conn);
}

#[test]
fn migration_010_is_idempotent_under_racing_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    revision_9_db(&path);

    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));
    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let p = path.clone();
            let b = Arc::clone(&barrier);
            std::thread::spawn(move || {
                b.wait();
                let conn = open_database(&p, &StoreOptions { readonly: false }).unwrap();
                assert!(has_migration(&conn, 10));
            })
        })
        .collect();
    for h in handles {
        h.join().expect("racing open thread must succeed");
    }

    let conn = open_database(&path, &StoreOptions { readonly: true }).unwrap();
    let rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version = 10",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
    assert_triggers(&conn);
    assert_redacted(&conn, "sum-secret");
    assert_fts_consistent(&conn);
}

/// Two connections open at once: one opened (read-only) before another
/// migrates the file sees the column and the redaction afterwards.
#[test]
fn connection_open_across_the_migration_sees_its_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rev9.db");
    revision_9_db(&path);

    let early =
        SqliteKindlingStore::open_with_options(&path, &StoreOptions { readonly: true }).unwrap();
    let current = early
        .latest_closed_summary_for_scope(&repo_scope())
        .unwrap()
        .unwrap();
    assert_eq!(current.id, "sum-kept");

    let writer = SqliteKindlingStore::open(&path).unwrap();
    assert!(has_migration(writer.connection(), 10));

    // The early connection now reads through the column.
    let current = early
        .latest_closed_summary_for_scope(&repo_scope())
        .unwrap()
        .unwrap();
    assert_eq!(current.id, "sum-kept");
    assert_eq!(
        early
            .get_summary_by_id("sum-secret")
            .unwrap()
            .unwrap()
            .content,
        "[redacted]"
    );
    writer.redact_observation("obs-kept").unwrap();
    assert!(early
        .latest_closed_summary_for_scope(&repo_scope())
        .unwrap()
        .is_none());
}

/// A binary that predates revision 10 issues the statements above without
/// knowing `summaries.redacted`. On a migrated database every one of them
/// still succeeds, and the triggers redact the summaries it touches.
#[test]
fn older_writer_on_a_migrated_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rev10.db");
    drop(SqliteKindlingStore::open(&path).unwrap());

    let conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    let uv = user_version(&conn);
    assert!(
        (1..=6).contains(&uv),
        "a 0.4/0.5 gate rejects user_version {uv}"
    );

    seed(&conn);
    assert_fts_consistent(&conn);
    forget(&conn, "obs-secret");
    assert_redacted(&conn, "sum-secret");
    // Forget, then close, as the older binary does it.
    insert_observation(&conn, "obs-late", "late swordfish");
    insert_capsule(&conn, "cap-late");
    link(&conn, "cap-late", "obs-late", 0);
    forget(&conn, "obs-late");
    insert_summary(
        &conn,
        "sum-late",
        "cap-late",
        "late swordfish summary",
        3000,
    );
    assert_redacted(&conn, "sum-late");
    // Imports use INSERT OR IGNORE; repeats are ignored.
    conn.execute(
        "INSERT OR IGNORE INTO summaries (id, capsule_id, content, confidence, created_at, evidence_refs)
         VALUES ('sum-late', 'cap-late', 'again', 0.9, 3000, '[]')",
        [],
    )
    .unwrap();
    assert_redacted(&conn, "sum-late");
    // Updates and deletes of redacted and live summaries succeed.
    conn.execute(
        "UPDATE summaries SET confidence = 0.5 WHERE id IN ('sum-late', 'sum-kept')",
        [],
    )
    .unwrap();
    conn.execute("DELETE FROM summaries WHERE id = 'sum-late'", [])
        .unwrap();
    conn.execute("DELETE FROM capsules WHERE id = 'cap-secret'", [])
        .unwrap();
    conn.execute("DELETE FROM observations WHERE id = 'obs-other'", [])
        .unwrap();
    assert_fts_consistent(&conn);
}
