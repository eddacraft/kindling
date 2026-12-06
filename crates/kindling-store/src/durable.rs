//! Fully synced write transactions for keyed generic events (KINTEG-015b).
//!
//! [`SqliteKindlingStore::durable_write`] wraps every transaction that writes
//! `generic_events`. It sets `synchronous=FULL` (plus `fullfsync=ON` on macOS)
//! on the project's existing connection, reads it back and refuses to begin
//! unless it took, sets the caller's busy timeout, then runs
//! `BEGIN IMMEDIATE`, the closure and `COMMIT`. A guard restores `NORMAL`,
//! `fullfsync=OFF` and the 5 s busy timeout on every path, including a panic,
//! so ordinary appends keep their NORMAL budget.
//!
//! Errors keep the line the keyed sequence depends on: everything before
//! `COMMIT` rolled back and committed nothing; [`DurableWriteError::Commit`]
//! and [`DurableWriteError::Panicked`] leave the outcome unknown.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior};

use crate::db::DEFAULT_BUSY_TIMEOUT;
use crate::error::{StoreError, StoreResult};
use crate::store::SqliteKindlingStore;

/// What a [`SqliteKindlingStore::durable_write`] closure decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Durable<T> {
    /// Commit the transaction (fully synced), then return the value.
    Commit(T),
    /// Roll back without writing or syncing, then return the value.
    Rollback(T),
}

/// Why a durable write did not commit.
#[derive(Debug, thiserror::Error)]
pub enum DurableWriteError {
    /// `synchronous=FULL` did not read back; nothing was begun.
    #[error("synchronous=FULL could not be confirmed on this connection")]
    NotDurable,
    /// The write lock could not be taken within the busy timeout; nothing was written.
    #[error("store busy: {0}")]
    Busy(rusqlite::Error),
    /// `SQLITE_FULL` from a statement before `COMMIT`; rolled back.
    #[error("disk full before commit: {0}")]
    Full(rusqlite::Error),
    /// Any other error before `COMMIT`; rolled back.
    #[error("write failed before commit: {0}")]
    BeforeCommit(StoreError),
    /// `COMMIT` itself returned an error. Whether the row is durable is unknown.
    #[error("commit failed: {0}")]
    Commit(StoreError),
    /// The closure panicked. The transaction was rolled back, but the caller
    /// treats it like a `COMMIT` error.
    #[error("durable write panicked")]
    Panicked,
}

static RESTORE_FAILURES: AtomicU64 = AtomicU64::new(0);

/// How many times restoring the connection's ordinary settings after a
/// durable write has failed in this process.
#[doc(hidden)]
pub fn durable_restore_failures() -> u64 {
    RESTORE_FAILURES.load(Ordering::Relaxed)
}

/// Restores the connection's ordinary settings on drop.
struct RestoreGuard<'a> {
    conn: &'a Connection,
}

impl Drop for RestoreGuard<'_> {
    fn drop(&mut self) {
        let mut result = self.conn.pragma_update(None, "synchronous", "NORMAL");
        if cfg!(target_os = "macos") && result.is_ok() {
            result = self.conn.pragma_update(None, "fullfsync", "OFF");
        }
        // Restore the ordinary wait even if resetting a durability pragma
        // failed under the keyed operation's shorter timeout.
        let timeout = self.conn.busy_timeout(DEFAULT_BUSY_TIMEOUT);
        if let Err(err) = result.and(timeout) {
            RESTORE_FAILURES.fetch_add(1, Ordering::Relaxed);
            eprintln!(
                "kindling: failed to restore connection settings after a durable write: {err}"
            );
        }
    }
}

fn sqlite_code(err: &StoreError) -> Option<ErrorCode> {
    match err {
        StoreError::Sqlite(rusqlite::Error::SqliteFailure(e, _)) => Some(e.code),
        _ => None,
    }
}

fn classify_before_commit(err: StoreError) -> DurableWriteError {
    match (sqlite_code(&err), err) {
        (Some(ErrorCode::DatabaseBusy), StoreError::Sqlite(e)) => DurableWriteError::Busy(e),
        (Some(ErrorCode::DiskFull), StoreError::Sqlite(e)) => DurableWriteError::Full(e),
        (_, err) => DurableWriteError::BeforeCommit(err),
    }
}

impl SqliteKindlingStore {
    /// Run a keyed read with its remaining SQLite busy-wait budget.
    #[doc(hidden)]
    pub fn read_with_busy_timeout<T>(
        &self,
        busy: Duration,
        read: impl FnOnce(&Connection) -> StoreResult<T>,
    ) -> StoreResult<T> {
        struct RestoreTimeout<'a>(&'a Connection);

        impl Drop for RestoreTimeout<'_> {
            fn drop(&mut self) {
                if self.0.busy_timeout(DEFAULT_BUSY_TIMEOUT).is_err() {
                    RESTORE_FAILURES.fetch_add(1, Ordering::Relaxed);
                    eprintln!("kindling: failed to restore timeout after a keyed read");
                }
            }
        }

        let conn = self.connection();
        conn.busy_timeout(busy)?;
        let _restore = RestoreTimeout(conn);
        read(conn)
    }

    /// The durability barrier's checkpoint: `PRAGMA wal_checkpoint(FULL)`
    /// under `synchronous=FULL` (plus `fullfsync` on macOS), restored after.
    ///
    /// Returns `true` only when the WAL was fully backfilled into a synced
    /// database file (`busy = 0` and `checkpointed = log`), and `false` when a
    /// reader or writer kept it from completing within `busy`.
    #[doc(hidden)]
    pub fn durable_checkpoint(&self, busy: Duration) -> StoreResult<bool> {
        let conn = self.connection();
        let _restore = RestoreGuard { conn };
        let start = Instant::now();
        conn.busy_timeout(busy)?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        if cfg!(target_os = "macos") {
            conn.pragma_update(None, "fullfsync", "ON")?;
        }
        conn.busy_timeout(busy.saturating_sub(start.elapsed()))?;
        let (blocked, log, checkpointed): (i64, i64, i64) =
            conn.query_row("PRAGMA wal_checkpoint(FULL)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        Ok(blocked == 0 && log == checkpointed)
    }

    /// Run `f` in a fully synced `BEGIN IMMEDIATE` transaction.
    ///
    /// `busy` bounds the wait for the write lock (1 s on the daemon keyed
    /// path, 5 s for import). See the module docs for the error contract.
    #[doc(hidden)]
    pub fn durable_write<T>(
        &self,
        busy: Duration,
        f: impl FnOnce(&Transaction<'_>) -> StoreResult<Durable<T>>,
    ) -> Result<T, DurableWriteError> {
        let conn = self.connection();
        let _restore = RestoreGuard { conn };
        let start = Instant::now();
        let setup = (|| -> rusqlite::Result<bool> {
            conn.busy_timeout(busy)?;
            conn.pragma_update(None, "synchronous", "FULL")?;
            if cfg!(target_os = "macos") {
                conn.pragma_update(None, "fullfsync", "ON")?;
            }
            let sync: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
            conn.busy_timeout(busy.saturating_sub(start.elapsed()))?;
            Ok(sync == 2)
        })();
        match setup {
            Ok(true) => {}
            Ok(false) => return Err(DurableWriteError::NotDurable),
            Err(e) => return Err(classify_before_commit(e.into())),
        }

        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
            .map_err(|e| classify_before_commit(e.into()))?;
        let decided = match catch_unwind(AssertUnwindSafe(|| f(&tx))) {
            Ok(decided) => decided,
            Err(_) => {
                drop(tx); // rolls back
                return Err(DurableWriteError::Panicked);
            }
        };
        match decided {
            Ok(Durable::Commit(value)) => {
                tx.commit()
                    .map_err(|e| DurableWriteError::Commit(e.into()))?;
                Ok(value)
            }
            Ok(Durable::Rollback(value)) => {
                tx.rollback()
                    .map_err(|e| DurableWriteError::BeforeCommit(e.into()))?;
                Ok(value)
            }
            Err(err) => Err(classify_before_commit(err)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::{Durable, DurableWriteError, SqliteKindlingStore};

    fn file_store() -> (tempfile::TempDir, SqliteKindlingStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteKindlingStore::open(&dir.path().join("k.db")).unwrap();
        store
            .connection()
            .execute_batch("CREATE TABLE t(x INTEGER)")
            .unwrap();
        (dir, store)
    }

    fn pragma(store: &SqliteKindlingStore, name: &str) -> i64 {
        store
            .connection()
            .query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
            .unwrap()
    }

    fn rows(store: &SqliteKindlingStore) -> i64 {
        store
            .connection()
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
            .unwrap()
    }

    fn assert_restored(store: &SqliteKindlingStore) {
        assert_eq!(pragma(store, "synchronous"), 1, "NORMAL restored");
        assert_eq!(
            pragma(store, "busy_timeout"),
            5000,
            "5 s busy timeout restored"
        );
        if cfg!(target_os = "macos") {
            assert_eq!(pragma(store, "fullfsync"), 0, "fullfsync restored");
        }
        assert!(
            store.connection().is_autocommit(),
            "no transaction left open"
        );
    }

    #[test]
    fn writable_connections_set_checkpoint_fullfsync() {
        let (_dir, store) = file_store();
        assert_eq!(pragma(&store, "checkpoint_fullfsync"), 1);
    }

    #[test]
    fn closure_runs_in_an_immediate_full_sync_transaction_then_restores() {
        let (_dir, store) = file_store();
        let timeout = Duration::from_secs(1);
        let started = std::time::Instant::now();
        let seen = store
            .durable_write(timeout, |tx| {
                tx.execute("INSERT INTO t VALUES (1)", [])?;
                let sync: i64 = tx.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
                let busy: i64 = tx.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
                let full: i64 = tx.query_row("PRAGMA fullfsync", [], |r| r.get(0))?;
                Ok(Durable::Commit((sync, busy, full)))
            })
            .unwrap();
        assert_eq!(seen.0, 2, "synchronous=FULL inside the closure");
        let minimum = timeout.saturating_sub(started.elapsed()).as_millis() as i64;
        assert!(
            (minimum..=timeout.as_millis() as i64).contains(&seen.1),
            "closure uses the remaining busy timeout: {} ms",
            seen.1
        );
        assert_eq!(
            seen.2,
            i64::from(cfg!(target_os = "macos")),
            "fullfsync on macOS only"
        );
        assert_eq!(rows(&store), 1);
        assert_restored(&store);
    }

    #[test]
    fn rollback_outcome_writes_nothing_and_restores() {
        let (_dir, store) = file_store();
        let v = store
            .durable_write(Duration::from_millis(1000), |tx| {
                tx.execute("INSERT INTO t VALUES (1)", [])?;
                Ok(Durable::Rollback(7))
            })
            .unwrap();
        assert_eq!(v, 7);
        assert_eq!(rows(&store), 0);
        assert_restored(&store);
    }

    #[test]
    fn closure_error_rolls_back_and_restores() {
        let (_dir, store) = file_store();
        let err = store
            .durable_write(Duration::from_millis(1000), |tx| {
                tx.execute("INSERT INTO t VALUES (1)", [])?;
                tx.execute("INSERT INTO no_such_table VALUES (1)", [])?;
                Ok(Durable::Commit(()))
            })
            .unwrap_err();
        assert!(matches!(err, DurableWriteError::BeforeCommit(_)), "{err:?}");
        assert_eq!(rows(&store), 0);
        assert_restored(&store);
    }

    #[test]
    fn panic_in_closure_is_caught_rolled_back_and_restored() {
        let (_dir, store) = file_store();
        let err = store
            .durable_write(
                Duration::from_millis(1000),
                |tx| -> crate::StoreResult<Durable<()>> {
                    tx.execute("INSERT INTO t VALUES (1)", [])?;
                    panic!("injected panic");
                },
            )
            .unwrap_err();
        assert!(matches!(err, DurableWriteError::Panicked), "{err:?}");
        assert_eq!(rows(&store), 0);
        assert_restored(&store);
        // The connection stays usable.
        store
            .durable_write(Duration::from_millis(1000), |tx| {
                tx.execute("INSERT INTO t VALUES (2)", [])?;
                Ok(Durable::Commit(()))
            })
            .unwrap();
        assert_eq!(rows(&store), 1);
    }

    #[test]
    fn commit_step_error_is_reported_as_a_commit_error_and_restores() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            crate::open_database(&dir.path().join("k.db"), &crate::StoreOptions::default())
                .unwrap();
        conn.execute_batch("CREATE TABLE t(x INTEGER)").unwrap();
        conn.commit_hook(Some(|| true)).unwrap(); // every COMMIT now fails
        let store = SqliteKindlingStore::from_connection(conn);
        let err = store
            .durable_write(Duration::from_millis(1000), |tx| {
                tx.execute("INSERT INTO t VALUES (1)", [])?;
                Ok(Durable::Commit(()))
            })
            .unwrap_err();
        assert!(matches!(err, DurableWriteError::Commit(_)), "{err:?}");
        assert_eq!(rows(&store), 0);
        assert_restored(&store);
    }

    #[test]
    fn disk_full_before_commit_is_reported_as_full() {
        let (_dir, store) = file_store();
        let pages: i64 = pragma(&store, "page_count");
        store
            .connection()
            .execute_batch(&format!("PRAGMA max_page_count = {pages}"))
            .unwrap();
        let err = store
            .durable_write(Duration::from_millis(1000), |tx| {
                let blob = vec![0u8; 1 << 20];
                tx.execute("INSERT INTO t VALUES (?1)", [blob])?;
                Ok(Durable::Commit(()))
            })
            .unwrap_err();
        assert!(matches!(err, DurableWriteError::Full(_)), "{err:?}");
        assert_eq!(rows(&store), 0);
        assert_restored(&store);
    }

    #[test]
    fn a_held_write_lock_gives_busy_after_the_requested_timeout() {
        let (dir, store) = file_store();
        let other = rusqlite::Connection::open(dir.path().join("k.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let started = std::time::Instant::now();
        let err = store
            .durable_write(Duration::from_millis(50), |tx| {
                tx.execute("INSERT INTO t VALUES (1)", [])?;
                Ok(Durable::Commit(()))
            })
            .unwrap_err();
        assert!(matches!(err, DurableWriteError::Busy(_)), "{err:?}");
        assert!(started.elapsed() < Duration::from_millis(2000));
        other.execute_batch("ROLLBACK").unwrap();
        assert_restored(&store);
    }

    #[test]
    fn checkpoint_backfills_the_wal_and_restores() {
        let (_dir, store) = file_store();
        store
            .durable_write(Duration::from_millis(1000), |tx| {
                tx.execute("INSERT INTO t VALUES (1)", [])?;
                Ok(Durable::Commit(()))
            })
            .unwrap();
        assert!(store
            .durable_checkpoint(Duration::from_millis(1000))
            .unwrap());
        assert_restored(&store);
    }

    #[test]
    fn checkpoint_reports_incomplete_while_a_reader_pins_the_wal() {
        let (dir, store) = file_store();
        store
            .durable_write(Duration::from_millis(1000), |tx| {
                tx.execute("INSERT INTO t VALUES (1)", [])?;
                Ok(Durable::Commit(()))
            })
            .unwrap();
        let reader = rusqlite::Connection::open(dir.path().join("k.db")).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
            .unwrap();
        // A later commit puts frames beyond the reader's snapshot in the WAL.
        store
            .durable_write(Duration::from_millis(1000), |tx| {
                tx.execute("INSERT INTO t VALUES (2)", [])?;
                Ok(Durable::Commit(()))
            })
            .unwrap();
        assert!(!store.durable_checkpoint(Duration::from_millis(50)).unwrap());
        assert_restored(&store);
        reader.execute_batch("COMMIT").unwrap();
        assert!(store
            .durable_checkpoint(Duration::from_millis(1000))
            .unwrap());
    }

    #[test]
    fn reopen_in_place_replaces_the_connection_with_a_fresh_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        let mut store = SqliteKindlingStore::open(&path).unwrap();
        store
            .connection()
            .execute_batch("CREATE TABLE t(x INTEGER); INSERT INTO t VALUES (1)")
            .unwrap();
        store
            .connection()
            .execute_batch("PRAGMA cache_size = 7")
            .unwrap();
        store.reopen_in_place().unwrap();
        assert_eq!(
            pragma(&store, "cache_size"),
            -64000,
            "fresh, configured connection"
        );
        assert_eq!(rows(&store), 1);
        assert_eq!(pragma(&store, "checkpoint_fullfsync"), 1);
    }

    #[test]
    fn reopen_without_a_known_path_is_refused() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let mut store = SqliteKindlingStore::from_connection(conn);
        assert!(store.reopen_in_place().is_err());
    }
}
