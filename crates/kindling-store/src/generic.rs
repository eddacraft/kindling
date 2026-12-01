//! Row access for `generic_events` (KINTEG-015b).
//!
//! Free functions over a [`Connection`] so the keyed sequence can call them
//! on the transaction inside [`crate::SqliteKindlingStore::durable_write`].
//! These are mechanism only: validation, the detector, digests, quota and the
//! durability rules live in `kindling-service`.

use rusqlite::{named_params, Connection, OptionalExtension, Row};

use kindling_types::{GenericEventReceipt, GenericEventScope};

use crate::error::{StoreError, StoreResult};

/// One `generic_events` row: the receipt fields plus the payload (absent once
/// tombstoned), the tombstone time and the detector version that screened it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredGenericEvent {
    pub receipt: GenericEventReceipt,
    pub payload: Option<Vec<u8>>,
    pub redacted_at: Option<i64>,
    pub detector_version: u32,
}

/// Live payload bytes and row count from `generic_event_usage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GenericEventUsage {
    pub payload_bytes: u64,
    pub event_count: u64,
}

const COLUMNS: &str = "event_id, envelope_version, schema_name, event_key, schema_version, \
     project_id, session_id, repo_id, agent_id, user_id, task_id, digest, payload, \
     committed_at, redacted_at, detector_version";

fn u32_column(row: &Row<'_>, idx: usize, column: &'static str) -> rusqlite::Result<u32> {
    let v: i64 = row.get(idx)?;
    u32::try_from(v).map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            idx,
            rusqlite::types::Type::Integer,
            Box::new(StoreError::UnexpectedRowValue {
                column,
                value: v.to_string(),
            }),
        )
    })
}

fn from_row(row: &Row<'_>) -> rusqlite::Result<StoredGenericEvent> {
    Ok(StoredGenericEvent {
        receipt: GenericEventReceipt {
            event_id: row.get(0)?,
            envelope_version: u32_column(row, 1, "envelope_version")?,
            schema_name: row.get(2)?,
            key: row.get(3)?,
            schema_version: u32_column(row, 4, "schema_version")?,
            scope: GenericEventScope {
                project_id: row.get(5)?,
                session_id: row.get(6)?,
                repo_id: row.get(7)?,
                agent_id: row.get(8)?,
                user_id: row.get(9)?,
                task_id: row.get(10)?,
            },
            digest: row.get(11)?,
            committed_at: row.get(13)?,
        },
        payload: row.get(12)?,
        redacted_at: row.get(14)?,
        detector_version: u32_column(row, 15, "detector_version")?,
    })
}

/// Whether this database has the `generic_events` table (revision 7+).
pub fn generic_events_table_exists(conn: &Connection) -> StoreResult<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'generic_events')",
        [],
        |r| r.get(0),
    )?)
}

/// Whether `generic_events` holds no rows.
pub fn generic_events_is_empty(conn: &Connection) -> StoreResult<bool> {
    Ok(
        !conn.query_row("SELECT EXISTS(SELECT 1 FROM generic_events)", [], |r| {
            r.get(0)
        })?,
    )
}

/// The row stored under `(schema_name, key)`, compared byte for byte.
pub fn select_generic_event(
    conn: &Connection,
    schema_name: &str,
    key: &str,
) -> StoreResult<Option<StoredGenericEvent>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM generic_events WHERE schema_name = :schema AND event_key = :key"
    );
    Ok(conn
        .query_row(
            &sql,
            named_params! { ":schema": schema_name, ":key": key },
            from_row,
        )
        .optional()?)
}

/// Insert a row exactly as given (a live row, or a tombstone from an import).
/// Fails on a duplicate `(schema_name, key)` or `event_id`.
pub fn insert_generic_event(conn: &Connection, row: &StoredGenericEvent) -> StoreResult<()> {
    let r = &row.receipt;
    let sql = format!(
        "INSERT INTO generic_events ({COLUMNS}) VALUES (:event_id, :envelope_version, :schema_name, \
         :key, :schema_version, :project_id, :session_id, :repo_id, :agent_id, :user_id, :task_id, \
         :digest, :payload, :committed_at, :redacted_at, :detector_version)"
    );
    conn.execute(
        &sql,
        named_params! {
            ":event_id": r.event_id,
            ":envelope_version": r.envelope_version,
            ":schema_name": r.schema_name,
            ":key": r.key,
            ":schema_version": r.schema_version,
            ":project_id": r.scope.project_id,
            ":session_id": r.scope.session_id,
            ":repo_id": r.scope.repo_id,
            ":agent_id": r.scope.agent_id,
            ":user_id": r.scope.user_id,
            ":task_id": r.scope.task_id,
            ":digest": r.digest,
            ":payload": row.payload,
            ":committed_at": r.committed_at,
            ":redacted_at": row.redacted_at,
            ":detector_version": row.detector_version,
        },
    )?;
    Ok(())
}

/// Tombstone a live row: clear its payload and set `redacted_at`. Returns
/// `false` when the row is absent or already tombstoned, so the original
/// `redacted_at` is never overwritten.
pub fn tombstone_generic_event(
    conn: &Connection,
    event_id: &str,
    redacted_at: i64,
) -> StoreResult<bool> {
    let changed = conn.execute(
        "UPDATE generic_events SET payload = NULL, redacted_at = :at \
         WHERE event_id = :id AND redacted_at IS NULL",
        named_params! { ":at": redacted_at, ":id": event_id },
    )?;
    Ok(changed == 1)
}

/// Live payload bytes and row count, maintained by the usage triggers.
pub fn generic_event_usage(conn: &Connection) -> StoreResult<GenericEventUsage> {
    let (bytes, count): (i64, i64) = conn.query_row(
        "SELECT payload_bytes, event_count FROM generic_event_usage WHERE id = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(GenericEventUsage {
        payload_bytes: u64::try_from(bytes).unwrap_or(0),
        event_count: u64::try_from(count).unwrap_or(0),
    })
}

/// Every row, live and tombstoned, in `(committed_at, event_id)` order.
pub fn list_generic_events(conn: &Connection) -> StoreResult<Vec<StoredGenericEvent>> {
    let sql = format!("SELECT {COLUMNS} FROM generic_events ORDER BY committed_at, event_id");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map([], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use kindling_types::{GenericEventReceipt, GenericEventScope};

    use crate::generic::*;
    use crate::SqliteKindlingStore;

    fn row(key: &str, payload: &[u8], scope: GenericEventScope) -> StoredGenericEvent {
        StoredGenericEvent {
            receipt: GenericEventReceipt {
                event_id: format!("id-{key}"),
                envelope_version: 1,
                schema_name: "example.audit".into(),
                schema_version: 3,
                key: key.into(),
                scope,
                digest: format!("sha256:{key}"),
                committed_at: 1_000,
            },
            payload: Some(payload.to_vec()),
            redacted_at: None,
            detector_version: 1,
        }
    }

    fn project_only() -> GenericEventScope {
        GenericEventScope {
            project_id: "0123456789ab".into(),
            ..Default::default()
        }
    }

    fn full_scope() -> GenericEventScope {
        GenericEventScope {
            project_id: "0123456789ab".into(),
            session_id: Some("s".into()),
            repo_id: Some("r".into()),
            agent_id: Some("a".into()),
            user_id: Some("u".into()),
            task_id: Some("t".into()),
        }
    }

    #[test]
    fn insert_then_select_round_trips_every_field() {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        let conn = store.connection();
        for (key, scope) in [("k1", project_only()), ("k2", full_scope())] {
            let r = row(key, b"\x00\xffpayload", scope);
            insert_generic_event(conn, &r).unwrap();
            assert_eq!(
                select_generic_event(conn, "example.audit", key).unwrap(),
                Some(r)
            );
        }
        assert_eq!(
            select_generic_event(conn, "example.audit", "missing").unwrap(),
            None
        );
        assert_eq!(
            select_generic_event(conn, "other.schema", "k1").unwrap(),
            None
        );
    }

    #[test]
    fn keys_compare_byte_for_byte_and_are_unique_per_schema() {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        let conn = store.connection();
        insert_generic_event(conn, &row("Key", b"a", project_only())).unwrap();
        insert_generic_event(conn, &row("key", b"b", project_only())).unwrap();
        let mut dup = row("Key", b"c", project_only());
        dup.receipt.event_id = "another-id".into();
        assert!(
            insert_generic_event(conn, &dup).is_err(),
            "(schema, key) is unique"
        );
        dup.receipt.schema_name = "other.schema".into();
        insert_generic_event(conn, &dup).unwrap();
    }

    #[test]
    fn tombstone_clears_payload_once_and_frees_usage() {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        let conn = store.connection();
        insert_generic_event(conn, &row("k", b"12345", project_only())).unwrap();
        insert_generic_event(conn, &row("j", b"123", project_only())).unwrap();
        assert_eq!(
            generic_event_usage(conn).unwrap(),
            GenericEventUsage {
                payload_bytes: 8,
                event_count: 2
            }
        );

        assert!(tombstone_generic_event(conn, "id-k", 2_000).unwrap());
        let t = select_generic_event(conn, "example.audit", "k")
            .unwrap()
            .unwrap();
        assert_eq!(t.payload, None);
        assert_eq!(t.redacted_at, Some(2_000));
        assert_eq!(
            t.receipt,
            row("k", b"", project_only()).receipt,
            "receipt kept"
        );
        assert_eq!(
            generic_event_usage(conn).unwrap(),
            GenericEventUsage {
                payload_bytes: 3,
                event_count: 2
            }
        );

        assert!(
            !tombstone_generic_event(conn, "id-k", 3_000).unwrap(),
            "only once"
        );
        let again = select_generic_event(conn, "example.audit", "k")
            .unwrap()
            .unwrap();
        assert_eq!(again.redacted_at, Some(2_000), "original redactedAt kept");
        assert!(!tombstone_generic_event(conn, "no-such-id", 3_000).unwrap());
    }

    #[test]
    fn imported_tombstones_insert_without_payload() {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        let conn = store.connection();
        let mut t = row("k", b"", project_only());
        t.payload = None;
        t.redacted_at = Some(5);
        insert_generic_event(conn, &t).unwrap();
        assert_eq!(
            select_generic_event(conn, "example.audit", "k").unwrap(),
            Some(t)
        );
        assert_eq!(
            generic_event_usage(conn).unwrap(),
            GenericEventUsage {
                payload_bytes: 0,
                event_count: 1
            }
        );
    }

    #[test]
    fn list_returns_every_row_in_commit_order_and_empty_is_detected() {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        let conn = store.connection();
        assert!(generic_events_table_exists(conn).unwrap());
        assert!(generic_events_is_empty(conn).unwrap());
        let mut late = row("b", b"x", project_only());
        late.receipt.committed_at = 9;
        let mut early = row("a", b"y", full_scope());
        early.receipt.committed_at = 1;
        insert_generic_event(conn, &late).unwrap();
        insert_generic_event(conn, &early).unwrap();
        assert!(!generic_events_is_empty(conn).unwrap());
        assert_eq!(list_generic_events(conn).unwrap(), vec![early, late]);
    }

    #[test]
    fn a_database_without_the_table_is_reported() {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        let conn = store.connection();
        conn.execute_batch("DROP TABLE generic_events").unwrap();
        assert!(!generic_events_table_exists(conn).unwrap());
    }
}
