# Generic-Event Listing (`generic-event-list@1`)

| Field      | Value                                                                          |
| ---------- | ------------------------------------------------------------------------------ |
| Status     | Accepted (design); build gated                                                 |
| Owner      | @aneki                                                                         |
| Created    | 2026-12-17                                                                     |
| APS Module | [`14-generic-event-extensions`](../modules/14-generic-event-extensions.aps.md) |
| Work Item  | GEVX-001                                                                       |
| Issue      | [#295](https://github.com/eddacraft/kindling/issues/295)                       |
| Council    | Design pass, 2026-12-15 (operator decision recorded on #295)                   |

## Status and gate

The operator approved this design on 2026-12-15, after a council design pass.
The build is **gated**: no implementation starts until anvil pins kindling
0.5.x and KFIT-007 or KFIT-010 leaves Draft. This spec turns the approved
decisions into a buildable contract, checked against `main` at `ef42287`.
Where it differs from the
[2026-11-22 design comment](https://github.com/eddacraft/kindling/issues/295#issuecomment-7087773879),
the operator decision of 2026-12-15 and this spec win.

## Context

`generic-event@1` (KINTEG-015,
[keyed-append design](./2026-11-18-generic-event-keyed-append-design.md))
offers keyed append, exact lookup and forget. A consumer can read a row back
only if it already holds the key. anvil (KFIT-010) needs bounded pages of
governance history, and a way to rebuild its own projection from the store
alone. A consumer-side key index can diverge after a crash, a lost index or an
import, and then under-report evidence without any signal.

The keyed-append spec named listing as follow-up work and a non-goal for 0.5.0.

Truth on `main` (`ef42287`):

- `crates/kindling-server/src/generic_events.rs` routes only append, lookup and
  forget, under one shared `BODY_LIMIT` (about 366 KB).
- The schema is at revision 10 (`schema/version.json`; SUMM-001 took 10).
  `generic_events` has no change sequence. `generic_event_usage` is a
  single-row counter (`id = 1`) kept by three triggers.
- `kindling-store::generic::list_generic_events` already exists. It returns
  every row in `(committed_at, event_id)` order for export. The new paged query
  needs a different name.
- No store identity exists that a cursor could carry. The observation list
  cursor (`kindling-service/src/service.rs`, `encode`/`decode`) is URL-safe
  base64 of `"<ts>:<id>"` with no version prefix.

## Goals and non-goals

**Goals**

- Enumerate every generic event in a project store, tombstones included, in
  bounded pages.
- Let a follower resume from a stored cursor and see every later change,
  including a forget of a row it has already passed.
- Keep lookup's durability and integrity rules.
- Stay additive: no change to the `generic-event@1` envelope, digest, key
  rules or error contract, and `minReader` (`user_version` 6) unchanged.

**Non-goals**

- Search, ranking or FTS over generic events.
- Scope filters beyond the project store (for example `repoId`).
- A thin TypeScript client method; generic events stay Rust-only.
- Exporting the change sequence, or keeping it stable across stores.
- Prune (GEVX-002, [#296](https://github.com/eddacraft/kindling/issues/296)),
  which ships in its own later revision.

## Decisions

| #    | Decision                                                                                                                                                            | Source                                                       |
| ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------ |
| L-1  | Order by a store-local `change_seq` kept by triggers, not by `(committedAt, eventId)`.                                                                              | Operator, 2026-12-15                                         |
| L-2  | The insert trigger stamps the next value; a NULL-to-set `redacted_at` update re-stamps the row.                                                                     | Operator, 2026-12-15                                         |
| L-3  | The counter lives in `generic_event_usage` and `RAISE(ABORT)`s if its row is missing. `recursive_triggers` is pinned OFF, with a test.                              | Operator, 2026-12-15                                         |
| L-4  | Time range is half-open `[since, until)` on `committedAt`, for one-off listing only. A follower pages by cursor.                                                    | Operator, 2026-12-15                                         |
| L-5  | A digest mismatch is a per-entry `digestMismatch` state, and paging continues.                                                                                      | Operator, 2026-12-15                                         |
| L-6  | Limits: 1000 events, 4 MiB of decoded payload and 32 schema-name filters per page; default page 100 events.                                                         | Operator, 2026-12-15                                         |
| L-7  | List takes the next free schema revision alone (11 at the time of writing). Additive, a Rust migration in the `migrate_010` pattern, with a two-opener race test.   | Operator, 2026-12-15 (revision renumbered: SUMM-001 took 10) |
| L-8  | The cursor carries a store epoch, the project id and a filter digest. A cursor that is malformed or from another store, project or filter returns `cursor_invalid`. | Operator, 2026-12-15                                         |
| L-9  | Each page is read in one read transaction.                                                                                                                          | Operator, 2026-12-15                                         |
| L-10 | Guarantee wording: "each change appears once; the final view converges".                                                                                            | Operator, 2026-12-15                                         |
| L-11 | `change_seq` is never exported. Imported rows get fresh numbers.                                                                                                    | Design comment, kept                                         |
| L-12 | The client never retries a list on its own. The caller retries with the same cursor.                                                                                | Design comment, kept                                         |
| L-13 | `cursor_invalid` is its own client error variant, because the caller's recovery differs: it must restart the traversal.                                             | This spec                                                    |
| L-14 | The store epoch lives in `generic_event_usage`, minted by the migration. A cursor whose sequence is above the store's counter is `cursor_invalid`.                  | This spec                                                    |

## Storage (revision 11)

### Columns and indexes

```sql
ALTER TABLE generic_events     ADD COLUMN change_seq      INTEGER;           -- NULL only inside the inserting statement
ALTER TABLE generic_event_usage ADD COLUMN last_change_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE generic_event_usage ADD COLUMN store_epoch     TEXT;              -- 32 lowercase hex chars, set once

CREATE UNIQUE INDEX IF NOT EXISTS idx_generic_events_change_seq
  ON generic_events(change_seq);
CREATE INDEX IF NOT EXISTS idx_generic_events_schema_change_seq
  ON generic_events(schema_name, change_seq);
```

`change_seq` cannot be `NOT NULL`: `ALTER TABLE ADD COLUMN` needs a default, and
the AFTER INSERT trigger fills it in within the same statement. A unique index
allows several NULLs, and no committed row has one (a test asserts this after
every write path).

`last_change_seq` is never reset or reused, even if rows are ever physically
deleted.

### Triggers

```sql
-- Stamp a new row. Fails the INSERT if the counter row is missing.
CREATE TRIGGER IF NOT EXISTS generic_events_change_seq_insert
AFTER INSERT ON generic_events
BEGIN
  SELECT RAISE(ABORT, 'generic_event_usage row missing')
   WHERE NOT EXISTS (SELECT 1 FROM generic_event_usage WHERE id = 1);
  UPDATE generic_event_usage SET last_change_seq = last_change_seq + 1 WHERE id = 1;
  UPDATE generic_events
     SET change_seq = (SELECT last_change_seq FROM generic_event_usage WHERE id = 1)
   WHERE rowid = NEW.rowid;
END;

-- Re-stamp on the first tombstoning only, so a forget moves to the end of the log.
CREATE TRIGGER IF NOT EXISTS generic_events_change_seq_redact
AFTER UPDATE OF redacted_at ON generic_events
WHEN OLD.redacted_at IS NULL AND NEW.redacted_at IS NOT NULL
BEGIN
  SELECT RAISE(ABORT, 'generic_event_usage row missing')
   WHERE NOT EXISTS (SELECT 1 FROM generic_event_usage WHERE id = 1);
  UPDATE generic_event_usage SET last_change_seq = last_change_seq + 1 WHERE id = 1;
  UPDATE generic_events
     SET change_seq = (SELECT last_change_seq FROM generic_event_usage WHERE id = 1)
   WHERE rowid = NEW.rowid;
END;
```

Why triggers and not Rust code: a writer that does not know the column still
gets correct sequence numbers. That covers a 0.5.x binary on a revision-11
database (`user_version` stays 6, so it opens it), every import path and any
future write path.

Interaction with the existing triggers:

- The stamping `UPDATE` sets only `change_seq`, so it does not fire
  `generic_events_change_seq_redact` (`UPDATE OF redacted_at`).
- It does fire `generic_events_usage_update`, which adds
  `length(NEW.payload) - length(OLD.payload)`, which is 0. A test asserts the
  usage counters are unchanged by stamping.
- `recursive_triggers` must stay OFF (SQLite's default). The store never sets
  it. A test asserts `PRAGMA recursive_triggers` is 0 on every connection that
  `configure()` returns, and the trigger tests run with it explicitly OFF.

### Store epoch

`store_epoch` is minted once by migration 011 (or by `schema.sql` on a fresh
database) as `lower(hex(randomblob(16)))`, and never rewritten. It names one
lineage of sequence numbers. It binds a cursor to a store, so a cursor from
another project's store, or from a store that was deleted and recreated, is
rejected instead of silently skipping rows.

A file-level copy of a database (backup, `cp`, `VACUUM INTO`) keeps its epoch.
Two copies that diverge share an epoch, and a cursor from one is accepted by the
other. The server catches the common case, restoring an older copy, by
rejecting any cursor whose sequence is above the store's `last_change_seq`
(L-14). A copy that has since overtaken the cursor's position is not
detectable. This is documented as a limitation: a consumer that restores a
store from a backup must restart its traversal.

### Migration 011

`migrate_011` follows `migrate_010` (`crates/kindling-store/src/db.rs`):

1. Open one `IMMEDIATE` transaction. Re-check `schema_migrations` row 11 under
   the lock and do nothing if it is present, so a racing opener that loses is a
   no-op.
2. Add each column only if `pragma_table_info` shows it missing, so an
   interrupted or racing open never fails on a duplicate column.
3. Set `store_epoch` where it is NULL.
4. Backfill: number every existing row `1..n` in `(committed_at, event_id)`
   order (a `ROW_NUMBER()` window over that order, written back by `rowid`), and
   set `last_change_seq = n`.
5. Create the two indexes and the two triggers (`IF NOT EXISTS`).
6. Insert row `(11, '011_generic_event_change_seq', …)` and commit.

`user_version` is not written; `minReader` stays 6. `schema/schema.sql` gains
the columns, indexes, triggers and seed row 11 for fresh databases, and
`schema/version.json` moves to `"version": 11`. The vendored copy is refreshed
with `scripts/sync-vendored-schema.sh`.

The open path in `db.rs` gains a `has_rev_11` check after `has_rev_10`, in the
same shape.

### Paged query

A new store function, `page_generic_events(conn, &PageQuery) ->
StoreResult<StoredPage>`, separate from the export helper
`list_generic_events`:

```sql
SELECT <COLUMNS>, change_seq
  FROM generic_events
 WHERE change_seq > :after
   AND (:no_schema_filter OR schema_name IN (…))
   AND (:since IS NULL OR committed_at >= :since)
   AND (:until IS NULL OR committed_at <  :until)
 ORDER BY change_seq
 LIMIT :limit + 1;
```

The same read transaction also reads `last_change_seq` and `store_epoch` from
`generic_event_usage`, so the cursor check and the rows come from one snapshot
(L-9). With a schema-name filter the planner uses
`idx_generic_events_schema_change_seq`. Otherwise it uses
`idx_generic_events_change_seq`. The time range is a residual filter. A narrow
range over a large store may scan many rows to fill a page. The scan is bounded
by the project's row count, which the project quota bounds, so this is
documented rather than indexed.

## Wire contract

### `POST /v1/generic-events/list`

Routed by `X-Kindling-Project` like the other generic-event routes, with its own
small body limit (16 KiB is ample for 32 filters of at most 128 bytes and a
cursor).

```jsonc
// request: every field optional
{
  "schemaNames": ["anvil.governance.approval"], // 0..=maxSchemaNameFilters; empty or omitted = all
  "since": 1763452800000,                       // committedAt lower bound, inclusive
  "until": 1763539200000,                       // committedAt upper bound, exclusive
  "cursor": "gl1.<base64url>",                  // from a previous page
  "limit": 100,                                 // 1..=maxPageEvents; default defaultPageEvents
  "includePayload": true                        // default true; false = receipts only
}

// 200 response
{
  "events": [
    { "state": "found",          "receipt": { /* GenericEventReceipt */ }, "payload": "<base64>" },
    { "state": "found",          "receipt": { } },                              // includePayload = false
    { "state": "redacted",       "receipt": { }, "redactedAt": 1763456400000 },
    { "state": "digestMismatch", "receipt": { } }                              // payload withheld
  ],
  "cursor": "gl1.<base64url>",   // always present
  "hasMore": false
}
```

- **Order:** ascending `change_seq`. Each entry sits at the position of its
  row's latest change.
- **Tombstones:** always included, so a full traversal reserves every key.
- **`payload`:** present only on a `found` entry when `includePayload` is true.
- **`cursor`:** always present. It is the position after the last entry on the
  page, or the request's position (the cursor sent, or the start) when the page
  is empty. A follower stores it and later asks for only what changed since.
- **`hasMore`:** true when at least one more matching row was visible in this
  snapshot. `hasMore: false` means the traversal is complete as of that
  snapshot; new changes can still arrive later.
- **Page end:** a page ends at `limit` entries, or before the entry whose
  decoded payload would push the page's payload total past
  `maxPagePayloadBytes`. A page always holds at least one entry when one is
  available, so a single 256 KiB row never stalls a traversal. Only payload
  bytes count against the budget.
- **Validation:** `since` and `until` are integers ≥ 0, and `since < until`
  when both are given. Each schema name passes the `generic-event@1` schema-name
  grammar. Duplicates in `schemaNames` are rejected.

### Guarantee

Stated in `docs/integrations.md` exactly as: **each change appears once; the
final view converges.** Concretely:

- Within one traversal, a row appears once per change made after the cursor
  passed its previous position. A row forgotten mid-traversal appears again, as
  `redacted`, later in the same traversal.
- A follower that applies entries in order, with the rule "a later entry for a
  key replaces an earlier one", ends with the store's current view.
- A time range applies to `committedAt`, which a forget does not move. A
  follower must page by cursor without a range, or it misses forgets of rows
  committed outside the range.

### Cursor

`gl1.` followed by URL-safe base64 (no padding) of a JSON object:

```jsonc
{ "e": "<store_epoch>", "p": "<project id>", "f": "<filter digest>", "s": 1234 }
```

- `e`: the store's `store_epoch`.
- `p`: the routed project's id, as recorded in `generic_events.project_id`.
- `f`: lowercase hex SHA-256 of the canonical filter: the sorted, deduplicated
  `schemaNames` and `since`/`until`, serialised as JSON with fixed key order.
  `limit` and `includePayload` are not in the digest; a caller may change them
  between pages.
- `s`: the `change_seq` of the last entry returned, or the request's position on
  an empty page.

The server returns `400 cursor_invalid` when the prefix, base64 or JSON is
malformed, or when `e`, `p` or `f` does not match the store, project and
request filter, or when `s` is above the store's `last_change_seq`. The cursor
is opaque to callers and carries no MAC. The trust boundary is the same UID
(keyed-append spec, Trust boundary), and a forged cursor can only select rows
the caller may already list.

### Durability and integrity

- **Durability:** lookup's rule. If the page holds any entry and the connection
  is read-only, the answer is `500 list_failed`, `reason:
  "durability_unconfirmed"`. If the project is keyed-suspect and the page holds
  any entry, the barrier runs once inside the project's keyed permit, then the
  page is re-read. If the barrier still fails, the answer is `500 list_failed`,
  `reason: "durability_unconfirmed"`. An empty page never runs the barrier.
- **Digest:** when payloads are returned, each live row's digest is recomputed
  with `compute_generic_event_digest`. A mismatch gives that entry the state
  `digestMismatch`, with its receipt and no payload, and paging continues
  (L-5). The server counts mismatches and logs each one, with the schema name
  and key, at `warn`. Lookup and import keep failing loudly. Only list differs,
  so one corrupt row cannot block a projection rebuild.
- **Receipts-only pages** (`includePayload: false`) do not read payloads, so
  they never verify digests and never return `digestMismatch`. This is
  documented.
- **Storage failure:** `500 list_failed`, `reason: "storage"`, as lookup.

### Errors

| Status  | Code               | `details`                                                                  | Client variant   |
| ------- | ------------------ | -------------------------------------------------------------------------- | ---------------- |
| 400     | `invalid_envelope` | `{ field }` for `limit`, `schemaNames`, `since`, `until`, `includePayload` | `InvalidRequest` |
| 400     | `cursor_invalid`   | `{ reason }`: `malformed`, `store`, `project`, `filter`, `ahead`           | `CursorInvalid`  |
| 400     | `missing_project`  | as other routes                                                            | `InvalidRequest` |
| 500     | `list_failed`      | `{ reason }`: `durability_unconfirmed`, `storage`                          | `FailedList`     |
| 404/405 | (bare)             | the daemon predates the route                                              | `Unsupported`    |
| —       | —                  | nothing sent: socket absent or refused                                     | `Unavailable`    |

A bad field reuses `invalid_envelope {field}`, the code lookup and forget
already send for a bad key request (`KeyedError::InvalidRequest` in
`generic_events.rs`), so the routes answer the same way.

### Capability

`GET /v1/health` gains a second feature entry, advertised only when
`generic-event@1` is:

```json
{
  "name": "generic-event-list",
  "version": 1,
  "limits": {
    "maxPageEvents": 1000,
    "defaultPageEvents": 100,
    "maxPagePayloadBytes": 4194304,
    "maxSchemaNameFilters": 32
  }
}
```

A golden test pins the shape.

## Rust API

`kindling-types` (`generic_event.rs`, with ts-rs bindings like the existing
types):

```rust
pub const GENERIC_EVENT_LIST_FEATURE_NAME: &str = "generic-event-list";
pub const GENERIC_EVENT_LIST_FEATURE_VERSION: u32 = 1;

pub struct GenericEventListRequest {          // #[non_exhaustive], Default
    pub schema_names: Vec<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
    pub include_payload: bool,                // serde default true
}

#[serde(tag = "state", rename_all = "camelCase")]
pub enum GenericEventListEntry {
    Found { receipt: GenericEventReceipt, payload: Option<Vec<u8>> },
    Redacted { receipt: GenericEventReceipt, redacted_at: i64 },
    DigestMismatch { receipt: GenericEventReceipt },
}

pub struct GenericEventPage {
    pub events: Vec<GenericEventListEntry>,
    pub cursor: String,
    pub has_more: bool,
}

pub struct GenericEventListLimits {
    pub max_page_events: u32,
    pub default_page_events: u32,
    pub max_page_payload_bytes: u64,
    pub max_schema_name_filters: u32,
}
```

`kindling-client` and `kindling-runtime`:

```rust
pub async fn list_generic_events(
    &self,
    request: &GenericEventListRequest,
    opts: &GenericEventOptions,
) -> Result<GenericEventPage, ListEventsError>;

pub async fn generic_event_list_support(&self)
    -> Result<Option<GenericEventListLimits>, ClientError>;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ListEventsError {
    Unsupported { detail: String },
    Unavailable { message: String },
    InvalidRequest { code: String, message: String },
    CursorInvalid { reason: String, message: String },
    FailedList { reason: String, message: String },
}
```

`ListEventsError` is exhaustive, matching `LookupEventError`. The client never
retries (L-12). `GenericEventOptions`' timeout applies.

`kindling-service` gains `list_generic_events_with_busy_timeout` beside lookup.
It returns the page, or a `KeyedError` whose new `ListFailure` reason maps to
`list_failed` and whose `CursorInvalid` maps to `cursor_invalid`.

## Export and import

- Export is unchanged. The bundle never carries `change_seq` or `store_epoch`
  (L-11), and the export helper's `COLUMNS` list does not name them.
- Import gets new numbers from the triggers. A live row or tombstone inserted
  by import is stamped on insert. A tombstone that redacts an existing live row
  is a NULL-to-set update, so it re-stamps that row and a follower sees it.
- Import into the same store therefore moves nothing that was skipped. Import
  into another store starts a different epoch.

## Mixed-version matrix

| Combination                                   | Result                                                                                          |
| --------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| New client or runtime → 0.5.x daemon          | `generic-event-list` not advertised; the route is a bare 404, so `Unsupported`                  |
| 0.5.x binary writing a revision-11 database   | Appends, forgets and imports are stamped by the triggers; ordering stays correct                |
| 0.5.x binary exporting a revision-11 database | Unaffected: its export names columns explicitly                                                 |
| New binary opening a 0.5.x database           | A writable open runs migration 011 and backfills; a read-only open lists nothing until migrated |
| Downgrade, then upgrade again                 | Row 11 is already recorded; the triggers kept stamping meanwhile, so nothing re-runs            |
| Tools reading the revision                    | Read `MAX(schema_migrations.version)`, which is 11; `user_version` stays 6                      |

A read-only open of a database without revision 11 returns an empty page with
`hasMore: false` only when `generic_events` is empty. Otherwise it returns
`list_failed`, `reason: "storage"`, with a message naming the missing
migration, rather than a silently empty page.

## Test and validation plan

Store (`crates/kindling-store/tests/schema_revision_11.rs`):

- Fresh database and migrated database produce the same schema (columns,
  indexes, triggers, seed rows).
- The backfill numbers rows in `(committed_at, event_id)` order and sets
  `last_change_seq`.
- Migration 011 is idempotent under racing opens (two openers, as
  `migration_010_is_idempotent_under_racing_opens`).
- An `INSERT` that does not name `change_seq` (the 0.5.x writer shape) gets
  sequence numbers in commit order.
- A forget re-stamps once; a repeated forget does not move the row again.
- A missing `generic_event_usage` row aborts the insert.
- `recursive_triggers` is 0 on every configured connection.
- Stamping leaves `payload_bytes` and `event_count` unchanged.
- No committed row has a NULL `change_seq` after append, forget, import or
  migration.

Service and server:

- A traversal while appends and forgets run concurrently sees each change once
  and converges on the store's final view.
- The same-millisecond, lower-UUID case is not skipped.
- A wall-clock step backwards does not skip rows.
- Pages split by the byte budget, including a single maximum-size row.
- Keyed-suspect and read-only behaviour, including the barrier retry and the
  empty-page exemption.
- A tampered row gives `digestMismatch` and the next entry still arrives; a
  receipts-only page does not check digests.
- Each `cursor_invalid` reason, including a cursor from another project and one
  ahead of the counter after a restore.
- The filter digest rejects a cursor reused with a different filter, and
  accepts a changed `limit` or `includePayload`.
- Golden tests for the request, response, error bodies and capability entry.

Commands:

```bash
cargo test -p kindling-store -p kindling-service -p kindling-server -p kindling-client -p kindling-runtime
cargo test -p kindling-store -p kindling-server --features test-failpoints
cargo test -p kindling-types --features ts-rs
scripts/sync-vendored-schema.sh && git diff --exit-code
python3 scripts/check-release-docs.py
```

## Delivery

Two slices, each its own commit on the GEVX-001 branch:

1. Migration 011, `schema/` updates and the store query, with the store tests.
2. Service method, route, capability entry, types, client and runtime methods,
   docs (`docs/integrations.md`, `docs/architecture.md` v1 API list,
   `docs/data-model.md`, `schema/README.md`), CHANGELOG and
   ENGINEERING-HISTORY.

Revision 11 is the next free revision only if nothing else claims it first. The
implementer takes the next free number at build time and renames the
migration, test file and seed row to match.

## Open questions

None block the design. To confirm when the gate lifts:

1. **anvil:** that `digestMismatch` entries (no payload) are acceptable to its
   projection rebuild, and that it will page without a time range when
   following.
2. **anvil:** that restarting a traversal after restoring a store from backup
   is acceptable (see [Store epoch](#store-epoch)).
