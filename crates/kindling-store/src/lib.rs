//! SQLite persistence layer for kindling.
//!
//! Implements the cross-language schema contract from `schema/schema.sql`
//! against `rusqlite` with bundled SQLite + FTS5. WAL mode enabled,
//! per-project DB isolation under `~/.kindling/projects/<hash>/`.
//!
//! The public surface mirrors `SqliteKindlingStore` in
//! `packages/kindling-store-sqlite` — a database written by either
//! implementation is readable by the other.

mod db;
mod durable;
mod error;
#[doc(hidden)]
pub mod generic;
mod paths;
mod schema;
mod store;

pub use db::{open_database, open_in_memory, validate_db_path, StoreOptions};
// Keyed durable-write internals for kindling-service; not a semver-covered API.
#[doc(hidden)]
pub use durable::{durable_restore_failures, Durable, DurableWriteError};
pub use error::{StoreError, StoreResult};
pub use paths::{default_kindling_home, project_db_path, project_id, resolve_db_path};
pub use schema::{schema_revision, schema_version, wire_version, SchemaVersion, SCHEMA_SQL};
pub use store::summary_unredacted_sql;
pub use store::{
    CapsuleStats, DatabaseStats, EvidenceSnippet, MemoryStats, ObservationStats, PinStats,
    SqliteKindlingStore, DEFAULT_SNIPPET_MAX_CHARS,
};
