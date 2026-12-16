# kindling Schema Contract

This directory contains the **SQLite schema contract** for kindling: the canonical database layout. The Rust store (`kindling-store`) implements it, and any external tool that reads a kindling database can rely on it. The retired TypeScript store (`@eddacraft/kindling-store-sqlite`, now removed from this repo) was the original second implementation, which is why some comments still say "cross-language".

`kindling-store` embeds a **vendored copy** of these files under `crates/kindling-store/schema/`, `kindling-client` embeds `version.json` under `crates/kindling-client/schema/`, and `kindling-service`'s tests read copies of the frozen `fixtures/generic-event-*-v1.json` under `crates/kindling-service/tests/fixtures/`, because `cargo publish` only packages files inside the crate directory. Run `scripts/sync-vendored-schema.sh` after every change here. The `vendored-schema` CI job fails when a copy drifts.

## Files

| File           | Purpose                                                       |
| -------------- | ------------------------------------------------------------- |
| `schema.sql`   | Canonical DDL — all tables, indexes, triggers, and FTS config |
| `version.json` | Machine-readable version metadata for build/startup checks    |
| `fixtures/`    | Golden vectors for `generic-event@1` digest and detector      |
| `README.md`    | This document                                                 |

## Version stamps (`minReader`, revision, and `wireVersion`)

`version.json` separates three distinct version stamps so additive schema revisions do not break already-shipped binaries:

- **`minReader`** (`PRAGMA user_version`): the lowest schema revision a binary must know to open the database safely. Writers stamp `PRAGMA user_version` to `minReader` on fresh databases and never lower an existing database's `user_version`. Any SQLite client can read it with `PRAGMA user_version;`.
- **`version`** (schema revision): the latest applied schema revision, recorded as `MAX(schema_migrations.version)` (currently `10`). External tools that inspect the exact schema revision MUST read `MAX(schema_migrations.version)`, not `PRAGMA user_version`.
- **`wireVersion`**: the HTTP `/v1/health` `schemaVersion` contract stamp (currently `6`). Additive features (advertised via `Capability.features`) never raise `wireVersion`; only a breaking wire-protocol change bumps it.

### Additive revision rule

A schema revision is **additive** (and may keep `PRAGMA user_version` at `minReader`) **only if** every older writer's `INSERT`, `UPDATE`, and `DELETE` stays valid on every table, including new ones — for example, a new standalone table with no foreign-key, trigger, or `CHECK` coupling to existing tables. Any change that violates this rule MUST raise `minReader` (and `PRAGMA user_version`).

A trigger on an existing table is additive only when it cannot make an older writer's statement fail. Revision 8's `observation_meta` triggers qualify: each column carries the same nullability as on `observations`, and rows are keyed by `rowid` and written with `INSERT OR REPLACE`, so every valid write to `observations` still succeeds and keeps the copy current. `crates/kindling-store/tests/schema_revision_8.rs` pins this with 0.4.1-style writes.

Revision 9 replaces the `observations_fts` update and delete triggers with guarded ones that send FTS5 a `'delete'` only when `OLD.redacted = 0`. The guard only skips work, so it cannot make an older writer's statement fail. Older binaries writing to a migrated file use the guarded triggers, because triggers live in the database.

Revision 10 (GH-365) adds `summaries.redacted` with `ALTER TABLE … ADD COLUMN … DEFAULT 0`, so an older writer's `INSERT` that leaves the column out still succeeds. Its triggers only `UPDATE summaries`: `observations_redact_summaries` (an observation's `redacted` going 0→1), `capsule_observations_redact_summaries` (a redacted observation linked into a capsule), and the summary insert trigger. Each sets `redacted = 1` and overwrites `content` with `[redacted]` for the summary of a capsule holding a redacted observation. The `summaries_fts` triggers are guarded like the observation ones, so a redacted summary is never indexed. The insert-time redaction lives inside `summaries_fts_insert`, after it indexes the row, because SQLite does not define the order in which two triggers on the same event fire: a separate trigger could run its `UPDATE` first and send FTS5 a `'delete'` for a row not yet indexed. Older binaries writing to a migrated file use these triggers, so their `forget` redacts summaries too. `crates/kindling-store/tests/schema_revision_10.rs` pins this with 0.5-style writes. The migration backfills once: every summary of a capsule that already holds a redacted observation is redacted.

**Never repair `observations_fts` with FTS5's `'rebuild'` command.** The table is external-content and selectively indexed (redacted rows are left out). `'rebuild'` re-indexes every row of `observations`, including the redacted ones, so forgotten observations would become searchable again under their `[redacted]` placeholder. Use `'delete-all'`, then re-insert `SELECT rowid, content FROM observations WHERE redacted = 0`, as migration 009 does. For the same reason, FTS5's `'integrity-check'` reports this table as malformed even when it is healthy, so it can't be used to detect damage. Migration 009 instead compares the indexed-row count in FTS5's averages record (the first varint of `observations_fts_data` block 1) with the number of non-redacted observations.

**Writers must not use `REPLACE` conflict resolution on `observations`** (`INSERT OR REPLACE`, `REPLACE INTO`). With SQLite's default `recursive_triggers = OFF`, the implicit delete fires no triggers, so it already leaves a stale `observations_fts` entry, and from revision 8 a stale `observation_meta` row that makes search fail with a row-mismatch error. kindling's own writers use plain `INSERT` or `INSERT OR IGNORE`.

## How to add a migration

1. Update `schema/schema.sql` so that it describes the schema **after** every migration has run, which is what a fresh database gets. Add a row to the `schema_migrations` seed. Keep `PRAGMA user_version = <minReader>;` unchanged for additive revisions, or bump `PRAGMA user_version` if the revision is non-additive.
2. Update `schema/version.json`: bump `"version"` to `<N>`. Bump `"minReader"` only if the revision is non-additive; bump `"wireVersion"` only on a breaking wire change; bump `"minCompatible"` on a breaking read change.
3. In `crates/kindling-store/src/db.rs`, add a forward migration (a `MIGRATION_<NNN>_<NAME>` SQL constant, run inside `BEGIN IMMEDIATE … COMMIT`, or a `migrate_<NNN>` function that opens an immediate transaction and re-checks its `schema_migrations` row first, as 009 and 010 do) and apply it in `ensure_schema`. Keep it additive and idempotent (`CREATE … IF NOT EXISTS`, `INSERT OR IGNORE` for `schema_migrations`; guard an `ALTER TABLE … ADD COLUMN` with `pragma_table_info`), and do not write `PRAGMA user_version` in an additive migration.
4. Run `scripts/sync-vendored-schema.sh` and `node packages/kindling/scripts/sync-types.mjs` and commit the vendored copies.
5. Add tests: cover migration idempotence (including racing opens), open rules for every `user_version` tier, and backward compatibility with older binaries.
6. If the change affects the wire types or the observation `kind` `CHECK` list, regenerate the bindings with `cargo test -p kindling-types --features ts-rs` and sync them with `node packages/kindling/scripts/sync-types.mjs`.

A schema bump is a public contract change. Open an issue first (see [CONTRIBUTING.md](../CONTRIBUTING.md#discuss-first)).

## Breaking changes

The following changes are **breaking** for consumers:

- **Column removal or rename** — the Rust crate queries columns by name.
- **Column type change** — e.g. `INTEGER` → `TEXT` for an existing column.
- **FTS tokenizer change** — different tokenizers produce different token streams, so search results will diverge. The current tokenizer is `porter unicode61` (Porter stemming + Unicode normalization). This is documented in `schema.sql` and pinned in `version.json` as `ftsTokenizer`.
- **CHECK constraint change** — e.g. adding/removing allowed `kind` values changes what rows are valid.

When making a breaking change, bump `minCompatible` (and `minReader` as appropriate) in `version.json` to the migration version that introduced the break. The Rust crate checks these bounds at startup and refuses to open a database it cannot safely read.

## How the Rust crate uses these files

1. At **build time**, `kindling-store` embeds its vendored `schema.sql` and `version.json` with `include_str!`.
2. When it **opens a database**:
   - A fresh database gets `schema.sql` applied (writable open only; read-only fails with `UninitializedDatabase`).
   - An existing database whose `PRAGMA user_version` is `0` or below `minCompatible` is refused (`SchemaTooOld`).
   - A database whose `PRAGMA user_version` exceeds `version` is refused (`SchemaTooNew`).
   - On writable open, `user_version = 5` runs migration 006 (raising `user_version` to 6), any database missing `schema_migrations` row 7 runs migration 007, any database missing row 8 runs migration 008, any database missing row 9 runs migration 009 (which re-indexes `observations_fts` once if its index is damaged), and any database missing row 10 runs migration 010 (which adds `summaries.redacted` and redacts the summaries of capsules holding a redacted observation), none of them altering `user_version`.
   - On read-only open, no migration runs. Reads of a database below revision 10 opened this way have no `summaries.redacted`, so they apply the summary-redaction rule at query time instead (see `summary_unredacted_sql`).
3. The daemon reports `wireVersion` as `schemaVersion` and `version` as `schemaRevision` in the `/v1/health` capability handshake. Clients validate `schemaVersion` against their supported wire range.
