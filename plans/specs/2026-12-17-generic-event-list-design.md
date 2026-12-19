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
decisions into a buildable contract, checked against `main` at `ef42287` and
reviewed independently on 2026-12-17 (SQLite 3.55.0, the version bundled by
`libsqlite3-sys` 0.41.0). Where it differs from the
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

Current behaviour on `main` (`5973842`):

- `crates/kindling-server/src/generic_events.rs` routes only append, lookup and
  forget, under one shared `BODY_LIMIT` (about 366 KB). Each runs on the
  project's writer through `state.keyed`, holding the keyed permit.
- The schema is at revision 10 (`schema/version.json`; SUMM-001 took 10).
  `generic_events` has no change sequence. `generic_event_usage` is a
  single-row counter (`id = 1`) kept by three triggers.
- `kindling-store::generic::list_generic_events` already exists. It returns
  every row in `(committed_at, event_id)` order for export. The new paged query
  needs a different name.
- No store identity exists that a cursor could carry. The observation list
  cursor (`kindling-service/src/service.rs`, `encode`/`decode`) is URL-safe
  base64 of `"<ts>:<id>"` with no version prefix.
- Every 0.5.x write to `generic_events` and `generic_event_usage` names its
  columns (`generic.rs`, `insert_generic_event`, `tombstone_generic_event`).
  None uses `REPLACE`, `DELETE` or positional SQL.

## Goals and non-goals

**Goals**

- Enumerate every generic event in a project store, tombstones included, in
  bounded pages.
- Let a follower resume from a stored cursor and see the latest state of
  each changed key, including a forget of a row it has already passed.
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

| #    | Decision                                                                                                                                                            | Source                                              |
| ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------- |
| L-1  | Order by a store-local `change_seq` kept by triggers, not by `(committedAt, eventId)`.                                                                              | Operator, 2026-12-15                                |
| L-2  | An insert stamps the next value; a NULL-to-set `redacted_at` update re-stamps the row.                                                                              | Operator, 2026-12-15                                |
| L-3  | The counter lives in `generic_event_usage` and `RAISE(ABORT)`s if its row is missing. `recursive_triggers` is pinned OFF, with a test.                              | Operator, 2026-12-15                                |
| L-4  | Time range is half-open `[since, until)` on `committedAt`, for one-off listing only. A follower pages by cursor.                                                    | Operator, 2026-12-15                                |
| L-5  | A digest mismatch is a per-entry `digestMismatch` state, and paging continues.                                                                                      | Operator, 2026-12-15                                |
| L-6  | Limits: 1000 events, 4 MiB of decoded payload and 32 schema-name filters per page; default page 100 events.                                                         | Operator, 2026-12-15                                |
| L-7  | List takes the next free schema revision alone (11 at the time of writing). Additive, a Rust migration in the `migrate_010` pattern, with a two-opener race test.   | Operator, 2026-12-15 (renumbered: SUMM-001 took 10) |
| L-8  | The cursor carries a store epoch, the project id and a filter digest. A cursor that is malformed or from another store, project or filter returns `cursor_invalid`. | Operator, 2026-12-15                                |
| L-9  | Each page is read in one read transaction.                                                                                                                          | Operator, 2026-12-15                                |
| L-10 | Guarantee wording: "each change appears once; the final view converges".                                                                                            | Operator, 2026-12-15                                |
| L-11 | `change_seq` is never exported. Imported rows get fresh numbers.                                                                                                    | Design comment, kept                                |
| L-12 | The client never retries a list on its own. The caller retries with the same cursor.                                                                                | Design comment, kept                                |
| L-13 | `cursor_invalid` is its own client error variant, because the caller's recovery differs: it must restart the traversal.                                             | This spec                                           |
| L-14 | The store epoch lives in `generic_event_usage`, minted by the migration. A cursor whose sequence is above the store's counter is `cursor_invalid`.                  | This spec                                           |
| L-15 | The sequence lives in a narrow side table, `generic_event_changes`, kept by the triggers, not in a column on `generic_events`.                                      | This spec (review, 2026-12-17; within L-1 to L-3)   |
| L-16 | A page is read on a pooled reader. Only the durability check goes through the keyed writer, including for an empty page that advances the cursor.                   | This spec (review, 2026-12-17)                      |

**Why L-15.** Stamping a column with an `UPDATE` in an AFTER INSERT trigger
rewrites the whole record, including a 256 KiB payload's overflow chain. The
review measured 20 appends of 256 KiB at 5.70 MB of WAL without stamping and
11.14 MB with a stamped column. With the side table the same appends wrote
6.04 MB against a 5.74 MB baseline. Keyed appends commit with
`synchronous=FULL`, and the parent spec's latency and checkpoint figures
assume one write per row. A side table also follows the revision-8 precedent
(`observation_meta`, kept by triggers; `schema/README.md`, Additive revision
rule) and leaves `generic_events` untouched.

**Why L-16.** Running a whole page on the writer would hold the single keyed
permit while it reads up to 1000 rows and 4 MiB and hashes them. That breaks
the parent spec's bound that an ordinary append waits for at most one keyed
transaction or barrier attempt. See
[Execution and durability](#execution-and-durability).

## Storage (revision 11)

### Tables and columns

```sql
ALTER TABLE generic_event_usage ADD COLUMN last_change_seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE generic_event_usage ADD COLUMN store_epoch     TEXT;   -- 32 lowercase hex chars, set once

-- One row per generic event, at the position of its latest change.
CREATE TABLE IF NOT EXISTS generic_event_changes (
  change_seq   INTEGER PRIMARY KEY,        -- assigned from last_change_seq, never reused
  event_id     TEXT    NOT NULL UNIQUE,    -- generic_events.event_id
  schema_name  TEXT    NOT NULL,           -- copy, immutable
  committed_at INTEGER NOT NULL            -- copy, immutable
);
CREATE INDEX IF NOT EXISTS idx_generic_event_changes_schema
  ON generic_event_changes(schema_name, change_seq);
```

`schema_name` and `committed_at` are copied because they never change after
insert, and the copies let filters and ordering use the side table's indexes
without touching payload pages. `last_change_seq` is never reset or reused,
even if rows are ever physically deleted.

### Triggers

```sql
CREATE TRIGGER IF NOT EXISTS generic_events_change_insert
AFTER INSERT ON generic_events
BEGIN
  SELECT RAISE(ABORT, 'generic_event_usage row missing')
   WHERE NOT EXISTS (SELECT 1 FROM generic_event_usage WHERE id = 1);
  UPDATE generic_event_usage SET last_change_seq = last_change_seq + 1 WHERE id = 1;
  INSERT INTO generic_event_changes(change_seq, event_id, schema_name, committed_at)
    VALUES ((SELECT last_change_seq FROM generic_event_usage WHERE id = 1),
            NEW.event_id, NEW.schema_name, NEW.committed_at);
END;

-- The first tombstoning only: a forget moves the row to the end of the log.
CREATE TRIGGER IF NOT EXISTS generic_events_change_redact
AFTER UPDATE OF redacted_at ON generic_events
WHEN OLD.redacted_at IS NULL AND NEW.redacted_at IS NOT NULL
BEGIN
  SELECT RAISE(ABORT, 'generic_event_usage row missing')
   WHERE NOT EXISTS (SELECT 1 FROM generic_event_usage WHERE id = 1);
  UPDATE generic_event_usage SET last_change_seq = last_change_seq + 1 WHERE id = 1;
  DELETE FROM generic_event_changes WHERE event_id = NEW.event_id;
  INSERT INTO generic_event_changes(change_seq, event_id, schema_name, committed_at)
    VALUES ((SELECT last_change_seq FROM generic_event_usage WHERE id = 1),
            NEW.event_id, NEW.schema_name, NEW.committed_at);
END;

-- No path deletes generic events today; keep the side table consistent if one ever does.
CREATE TRIGGER IF NOT EXISTS generic_events_change_delete
AFTER DELETE ON generic_events
BEGIN
  DELETE FROM generic_event_changes WHERE event_id = OLD.event_id;
END;
```

Why triggers and not Rust code: a writer that does not know the side table
still keeps it correct. That covers a 0.5.x binary on a revision-11 database
(`user_version` stays 6, so it opens it), every import path and any future
write path.

Checked by experiment (2026-12-17, SQLite 3.55.0):

- Inserts, including multi-row inserts and inserts that name only the 0.5.x
  columns, are numbered in commit order.
- A first forget re-stamps the row. A repeat forget changes 0 rows and does not
  move it.
- `generic_event_usage.payload_bytes` and `event_count` are unchanged by the
  triggers, because nothing updates `generic_events` itself.
- A missing `generic_event_usage` row aborts the insert.
- Numbers are assigned under the write lock and roll back with their
  transaction. Forget removes the earlier position, so gaps are normal.
- No inner statement matches a trigger's event. Set
  `PRAGMA recursive_triggers = OFF` explicitly in `configure()` for both
  writable and read-only connections and test the setting (L-3).

`schema/README.md`'s additive-revision rule gains one note: the new
`RAISE(ABORT)` can fail an older writer's insert or first forget only when the
counter row is missing. That state already makes the barrier fallback fail
(`keyed.rs`, `run_barrier`), and it is accepted under L-3.

### Store epoch

`store_epoch` is minted once, by migration 011 or by `schema.sql` on a fresh
database, as `lower(hex(randomblob(16)))`, and never rewritten. It names one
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

`migrate_011` follows `migrate_010` (`crates/kindling-store/src/db.rs`). Every
step is idempotent, so a partly applied state from any earlier attempt is
completed rather than failed:

1. Open one `IMMEDIATE` transaction. Re-check `schema_migrations` row 11 under
   the lock and do nothing if it is present, so a racing opener that loses is a
   no-op.
2. Ensure the counter row exists:
   `INSERT OR IGNORE INTO generic_event_usage (id, payload_bytes, event_count)`
   with both values recomputed from `generic_events`.
3. Add each `generic_event_usage` column only if `pragma_table_info` shows it
   missing, so an interrupted or racing open never fails on a duplicate
   column. Create the side table and index (`IF NOT EXISTS`).
4. Set `store_epoch` where it is NULL.
5. Reconcile the counter **before** assigning numbers. A partial migration
   can leave a missing or stale counter alongside an existing sequence.
   Coalesce the maximum to zero because SQLite's scalar `max(0, NULL)` is NULL.

   ```sql
   UPDATE generic_event_usage
      SET last_change_seq = max(last_change_seq,
          COALESCE((SELECT MAX(change_seq) FROM generic_event_changes), 0))
    WHERE id = 1;
   ```

6. Backfill only missing events, then repeat step 5. Existing positions
   never change and the counter never decreases, even on an empty store.

   ```sql
   INSERT INTO generic_event_changes(change_seq, event_id, schema_name, committed_at)
   SELECT (SELECT last_change_seq FROM generic_event_usage WHERE id = 1)
            + ROW_NUMBER() OVER (ORDER BY e.committed_at, e.event_id),
          e.event_id, e.schema_name, e.committed_at
     FROM generic_events AS e
    WHERE NOT EXISTS (
      SELECT 1 FROM generic_event_changes AS c WHERE c.event_id = e.event_id
    );
   ```

7. Create the three triggers (`IF NOT EXISTS`).
8. Insert row `(11, '011_generic_event_changes', …)` and commit.

`user_version` is not written; `minReader` stays 6. `schema/schema.sql` gains
the columns, table, index, triggers and seed row 11 for fresh databases. The
seed sets `store_epoch` in the same `INSERT OR IGNORE` that creates the counter
row. `schema/version.json` moves to `"version": 11`, and the vendored copy is
refreshed with `scripts/sync-vendored-schema.sh`. The open path in `db.rs`
gains a `has_rev_11` check after `has_rev_10`, in the same shape.

Other revision touch-points: `const _: () = assert!(KNOWN_SCHEMA_REVISION == 10)`
in `crates/kindling-client/src/config.rs` and its test, and the revision
assertions in `crates/kindling-store/src/schema.rs`.

### Paged query

Keep the export helper `list_generic_events` separate. The service uses
store helpers for positions and individual rows on the caller's single read
transaction (L-9). The helpers neither start a nested transaction nor apply
digest policy.

1. **Select positions.** Read `last_change_seq` and `store_epoch` from
   `generic_event_usage`. Then select up to `limit + 1` rows of
   `(change_seq, event_id)` from `generic_event_changes` after the cursor,
   with the time range applied to the copied `committed_at`. The SQL is built
   to fit the filter, never with an `(:no_filter OR …)` parameter trick, which
   stops the planner using the schema index:
   - no schema filter: `WHERE change_seq > ? ORDER BY change_seq LIMIT ?`,
     which searches the primary key;
   - one schema name: `WHERE schema_name = ? AND change_seq > ? ORDER BY
     change_seq LIMIT ?`, which searches `idx_generic_event_changes_schema`;
   - two or more names: one such query per name, merged in memory by
     `change_seq`, keeping the first `limit + 1`. A single `IN (…)` query would
     sort every matching row after the cursor in a temporary B-tree on each
     page; the merge reads at most 32 × 1001 small tuples.
2. **Read rows.** Fetch each receipt by `event_id` in order. Skip payload
   reads for tombstones and receipts-only requests. For live payloads, check
   the blob length before allocating. End the page before exceeding 4 MiB
   of decoded bytes inspected, including bytes withheld on a digest mismatch.
   Hash each payload in the service as it arrives and drop mismatched bytes
   immediately. A NULL or oversized live payload yields `digestMismatch`
   without fetching the blob. Stop at `limit` entries. A position left
   unread by either limit sets `hasMore`, and remains eligible for the next
   page unless a later change supersedes it.
   A missing event for a selected position is a storage error.

The time range is a residual filter. A narrow range can scan the entire
remaining side table, even for an empty page. The optional quota covers live
payload bytes only, so it cannot bound row count. Keep scans off the writer.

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
- **`hasMore`:** true when at least one more matching position was visible in
  this snapshot. `hasMore: false` means the traversal is complete as of that
  snapshot; new changes can still arrive later.
- **`cursor`:** always present.
  - With `hasMore: true`, it is the position of the last entry on the page.
  - With `hasMore: false`, it is the snapshot's `last_change_seq`. Every
    matching row in the snapshot has been covered, including when there
    were no matches. Confirm the advance before returning this cursor.
- **Page end:** see [Paged query](#paged-query). A page always holds at least
  one entry when one is available, so a single 256 KiB row never stalls a
  traversal. The decoded byte budget bounds both digest work and returned
  payload bytes.
- **Validation:** `since` and `until` are integers ≥ 0, and `since < until`
  when both are given. Each schema name passes the `generic-event@1` schema-name
  grammar. Reject duplicates, more than 32 names and limits outside
  `1..=1000`. Omitted fields use the defaults above. Explicit nulls are
  invalid. The body must be a JSON object.

### Guarantee

Stated in `docs/integrations.md` exactly as: **each change appears once; the
final view converges.** Concretely:

- A change here means a visible latest state in a forward traversal. A key
  appended and forgotten before its first read appears only as `redacted`.
  If the follower already saw `found`, the forget moves the row past the
  cursor and a later page includes the tombstone. This is a
  projection of current state, with no history of superseded positions.
- Apply entries in order by `(schemaName, key)`, replacing the previous state.
  Save the cursor with the projection or after applying the page. Retrying
  from the previous cursor can repeat entries or see newer states. The
  projection converges when the follower catches up.
- A time range applies to `committedAt`, which a forget does not move. A
  follower must page by cursor without a range, or it misses forgets of rows
  committed outside the range.

### Cursor

`gl1.` followed by URL-safe base64 (no padding) of a JSON object with this key
order:

```jsonc
{ "e": "<store_epoch>", "p": "<routed project id>", "f": "<filter digest>", "s": 1234 }
```

- `e`: the store's `store_epoch`.
- `p`: the project id the request was routed to (from `X-Kindling-Project`).
  It is not taken from rows: import keeps a row's original `project_id`, so
  rows in one store can carry other ids.
- `f`: lowercase hex SHA-256 of the canonical filter
  `{"n":[…],"s":<since|null>,"u":<until|null>}`, with `n` the schema names
  sorted bytewise, an absent bound written as `null`, and no whitespace.
  `limit` and `includePayload` are not in the digest; a caller may change them
  between pages.
- `s`: the cursor position, an integer from zero through `i64::MAX`.
  The initial position is zero.

The server checks a cursor in this order and returns `400 cursor_invalid` with
`details.reason` naming the first failure:

1. `malformed`: wrong prefix, encoding, fields, types or ranges. Require
   exactly one of each field and 32, 12 and 64 lowercase hex digits for
   `e`, `p` and `f` respectively.
2. `store`: `e` is not this store's epoch.
3. `project`: `p` is not the routed project. Because each project has its own
   store, this is reachable only when a database file was copied between
   projects.
4. `filter`: `f` does not match the request's filter.
5. `ahead`: `s` is above the store's `last_change_seq` (a restored backup).

A `cursor` that is not a JSON string is `invalid_envelope {field: "cursor"}`.
The cursor carries no MAC. The trust boundary is the same UID (keyed-append
spec, Trust boundary), and a forged cursor can only select rows the caller may
already list. A backup restore can invalidate even a confirmed cursor
(see [Store epoch](#store-epoch)).

### Execution and durability

1. **Read.** Resolve one `Arc<Project>` through `keyed_project_for_request`
   and retain it through confirmation. On the blocking pool, acquire only a
   reader from that project's pool. Use `read_in_snapshot` for the cursor
   checks and both query phases. Do not use `AppState::read`, which can fall
   back to the writer. Reader acquisition failure returns `500 list_failed`
   with reason `storage`. Release the snapshot and reader before queuing for
   confirmation.
2. **Confirm.** Every page with entries or a cursor advance goes through
   `run_keyed` on that same project. Under the keyed permit and writer
   admission, retry a pending reopen and check the writer's current suspect
   state. If suspect, run lookup's barrier once, sharing its busy budget
   with any cold open and reopen. Only an empty page at the input position
   can skip confirmation.
3. **Answer.** On failed confirmation discard the page and cursor and
   return `500 list_failed` with reason `durability_unconfirmed`. Otherwise
   serialise the response outside the permit. Never advance beyond the
   snapshot, even if writes arrived during confirmation.

A failing commit can overlap the read. A reader might see position 42 before
the writer reports an I/O error. Recovery could lose 42 and a new append
could reuse it before confirmation. Checking only the current counter or a
cached suspect flag would then vouch for the wrong snapshot. Track an
in-memory recovery generation on the project writer, shared with its readers.
Sample it before the snapshot. Advance it on each commit failure and completed
reopen under the writer lock. At confirmation reject a changed generation,
a different store epoch or a counter below the snapshot's high-water mark,
even if another request already cleared the suspect state. The caller retries
from its previous cursor. Normal appends and forgets leave the generation
unchanged.

The same rule covers a filtered page with no matches. If the only new event
is an unrelated, unconfirmed append at 42, returning 42 without a barrier
could skip a matching event at 42 after a power loss. A read-only **service**
without a writer therefore returns `durability_unconfirmed` for both non-empty
pages and empty advances. A daemon's pooled reader has the project writer
for confirmation.

Integrity:

- **Digest:** use `compute_generic_event_digest` on each live payload during
  the read. A mismatch gives `digestMismatch` with the receipt and no payload.
  Count mismatches and emit at most one warning per page with the count only.
  Keep keys, schema names, cursors and payloads out of logs. Lookup and import
  retain their existing failure behaviour.
- **Receipts-only pages** (`includePayload: false`) do not read payloads, so
  they never verify digests and never return `digestMismatch`. This is
  documented.
- **Unmigrated store:** a store without revision 11 has no epoch and no
  sequence, so no cursor can be minted. A writable open always migrates first.
  A read-only service on an unmigrated store answers `list_failed`,
  `reason: "unmigrated"`, whether or not it holds generic events.
- **Storage failure:** `500 list_failed`, `reason: "storage"`, as lookup.

### Errors

| Status  | Code                | `details`                                                                                                             | Client variant                                       |
| ------- | ------------------- | --------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| 400     | `invalid_envelope`  | `{ field }`: `limit`, `schemaNames`, `since`, `until`, `includePayload`, `cursor`, or `envelope` for a malformed body | `InvalidRequest`                                     |
| 400     | `cursor_invalid`    | `{ reason }`: `malformed`, `store`, `project`, `filter`, `ahead`                                                      | `CursorInvalid`                                      |
| 400     | `missing_project`   | as other routes                                                                                                       | `InvalidRequest`                                     |
| 413     | `payload_too_large` | the request body is over the route's limit                                                                            | `InvalidRequest`                                     |
| 500     | `list_failed`       | `{ reason }`: `durability_unconfirmed`, `unmigrated`, `storage`                                                       | `FailedList`                                         |
| 500/503 | other               | unrecognised server error                                                                                             | `FailedList { reason: "transport" }`                 |
| 404/405 | (bare)              | the daemon predates the route                                                                                         | `Unsupported`                                        |
| —       | —                   | sent, then no valid reply (transport failure, deadline, unparsable body)                                              | `FailedList { reason: "transport" }`, as lookup does |
| —       | —                   | nothing sent: socket absent or refused                                                                                | `Unavailable`                                        |

Map project, reader and blocking task failures to `list_failed` with reason
`storage`, as lookup maps a keyed task failure.

A bad field reuses `invalid_envelope {field}`, the code lookup and forget
already send for a bad key request (`KeyedError::InvalidRequest` in
`generic_events.rs`), so the routes answer the same way. `WireError::from_json`
learns the new request fields, or a type error in them would report as
`envelope`.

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

#[non_exhaustive]
#[serde(default, rename_all = "camelCase")]
pub struct GenericEventListRequest {
    pub schema_names: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    pub include_payload: bool,
}

#[serde(tag = "state", rename_all = "camelCase")]
pub enum GenericEventListEntry {
    #[non_exhaustive]
    #[serde(rename_all = "camelCase")]
    Found {
        receipt: GenericEventReceipt,
        #[serde(default, skip_serializing_if = "Option::is_none", with = "base64_option")]
        payload: Option<Vec<u8>>,
    },
    #[non_exhaustive]
    #[serde(rename_all = "camelCase")]
    Redacted { receipt: GenericEventReceipt, redacted_at: i64 },
    #[non_exhaustive]
    #[serde(rename_all = "camelCase")]
    DigestMismatch { receipt: GenericEventReceipt },
}

#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub struct GenericEventPage {
    pub events: Vec<GenericEventListEntry>,
    pub cursor: String,
    pub has_more: bool,
}

#[serde(rename_all = "camelCase")]
pub struct GenericEventListLimits {
    pub max_page_events: u32,
    pub default_page_events: u32,
    pub max_page_payload_bytes: u64,
    pub max_schema_name_filters: u32,
}
```

Implement `Default` manually with an empty schema list, `None` for every
optional value and `include_payload: true`. Serde uses that default for
missing fields. Reject explicit nulls for these fields during wire decoding.
Provide public constructors in `kindling-types` for the page and each
variant so sibling crates can construct them.

The entry variants are `#[non_exhaustive]` so later fields are additive.
GEVX-002 adds `redacted_by` to `Redacted`. `base64_option` is the
`Option<Vec<u8>>` form of the existing `base64_bytes` helper.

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
    FailedList { reason: String, message: String },   // reasons as the table, plus "transport"
}
```

`ListEventsError` is exhaustive, matching `LookupEventError`. The client never
retries (L-12). `GenericEventOptions`' timeout applies.

`kindling-service` gains `list_generic_events_with_busy_timeout` for embedded
use. Keep list failures and cursor validation in a separate service error
type so the existing exhaustive `KeyedError` stays unchanged. Map them to
`list_failed` and `cursor_invalid` respectively.

## Export and import

- Export is unchanged. The bundle never carries `change_seq` or `store_epoch`
  (L-11), and the export helper's column list does not name them.
- Import gets new numbers from the triggers. A live row or tombstone inserted
  by import is numbered on insert. A tombstone that redacts an existing live
  row is a NULL-to-set update, so it re-stamps that row and a follower sees it.
- Import into another store starts from that store's epoch and counter.

## Mixed-version matrix

| Combination                                   | Result                                                                                                |
| --------------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| New client or runtime → 0.5.x daemon          | `generic-event-list` not advertised; the route is a bare 404, so `Unsupported`                        |
| 0.5.x binary writing a revision-11 database   | Appends, forgets and imports are numbered by the triggers; ordering stays correct                     |
| 0.5.x binary exporting a revision-11 database | Unaffected: its export names columns explicitly and never reads the side table                        |
| New binary opening a 0.5.x database           | A writable open runs migration 011 and backfills; a read-only service answers `unmigrated` until then |
| Downgrade, then upgrade again                 | Row 11 is already recorded; the triggers kept numbering meanwhile, so nothing re-runs                 |
| Tools reading the revision                    | Read `MAX(schema_migrations.version)`, which is 11; `user_version` stays 6                            |

## Test and validation plan

Store (`crates/kindling-store/tests/schema_revision_11.rs`):

- Fresh and migrated databases produce the same schema (columns, table,
  index, triggers, seed rows), comparing everything except the random
  `store_epoch`.
- The backfill numbers rows in `(committed_at, event_id)` order and sets
  `last_change_seq`.
- Migration 011 is idempotent under racing opens (two openers, as
  `migration_010_is_idempotent_under_racing_opens`), and completes a
  partly applied state without renumbering or lowering the counter.
- An empty migration leaves a zero counter. With position 1 already present,
  a missing or stale counter and one missing event, migration preserves 1,
  assigns 2 and restores the correct totals. A counter ahead of the maximum
  remains the allocation floor.
- An `INSERT` naming only the 0.5.x columns is numbered in commit order.
- A forget re-stamps once; a repeated forget does not move the row again.
- A missing `generic_event_usage` row aborts the insert.
- `recursive_triggers` is 0 on every configured connection.
- The triggers leave `payload_bytes` and `event_count` unchanged.
- Every `generic_events` row has exactly one `generic_event_changes` row after
  append, forget, import and migration.
- The query plans: no filter uses the primary key, one name uses the schema
  index, and neither sorts in a temporary B-tree.

Service and server:

- Concurrent appends and forgets converge. Forget before the first read
  yields only a tombstone, and forget after a read yields a later tombstone.
  Retrying a page leaves the projection correct.
- A same-millisecond lower UUID and a backwards clock step skip no rows.
- Exercise both page limits with maximum-size valid and mismatched payloads.
  A page inspects at most 4 MiB, plus bounded per-row digest scratch space.
  Test NULL and oversized payloads, continuation, count-only warnings and
  receipts-only reads that never fetch payloads.
- Force reader-open failure and assert no writer fallback. Hold a reader in a
  narrow time-range scan and verify append admission remains within its bound.
- Test a suspect writer with a non-empty page and an empty filtered advance.
  A failed barrier withholds both page and cursor. Retry after losing an
  unconfirmed append and reusing its position for a matching row. Check that
  a read-only service refuses both cases and permits an unchanged empty page.
- Pause a reader while a commit fails, reopen and clear the suspect state
  with another request. The old page must fail confirmation even if the
  original counter is reached again. An ordinary concurrent append remains
  visible on a later page.
- Each `cursor_invalid` reason, including a copied database for `project` and
  a restored backup for `ahead`.
- The filter digest rejects a cursor reused with a different filter, and
  accepts a changed `limit` or `includePayload`.
- A filtered follower whose page ends with `hasMore: false` gets the
  snapshot's `last_change_seq` as its cursor.
- Golden tests for `{}`, omitted fields, explicit nulls, invalid limits,
  the response, error bodies and capability entry.

Commands:

```bash
cargo test -p kindling-store -p kindling-service -p kindling-server -p kindling-client -p kindling-runtime
cargo test -p kindling-store -p kindling-server --features test-failpoints
cargo test -p kindling-types --features ts-rs
scripts/sync-vendored-schema.sh && git diff --exit-code
python3 scripts/check-release-docs.py
```

A `kindling-bench` workload measures keyed-append p95 with and without the
revision-11 triggers. The change is accepted only within the parent spec's
latency contract.

## Delivery

Two slices, each its own commit on the GEVX-001 branch:

1. Migration 011, `schema/` updates, the revision touch-points and the store
   query, with the store tests and the bench workload.
2. Service method, route, capability entry, types, client and runtime methods,
   docs (`docs/integrations.md`, `docs/architecture.md` v1 API list,
   `docs/data-model.md`, `schema/README.md`), CHANGELOG and
   ENGINEERING-HISTORY.

Revision 11 is the next free revision only if nothing else claims it first. The
implementer takes the next free number at build time and renames the
migration, test file and seed row to match.

## Open questions

None block the design. To confirm with anvil when the gate lifts:

1. That `digestMismatch` entries (no payload) are acceptable to its projection
   rebuild, and that it will page without a time range when following.
2. That restarting a traversal after restoring a store from backup is
   acceptable (see [Store epoch](#store-epoch)).
