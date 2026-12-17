# Generic-Event Prune with Receipt (`generic-event-prune@1`)

| Field      | Value                                                                          |
| ---------- | ------------------------------------------------------------------------------ |
| Status     | Proposed; blocked on a downstream retention ADR amendment                      |
| Owner      | @aneki                                                                         |
| Created    | 2026-12-17                                                                     |
| APS Module | [`14-generic-event-extensions`](../modules/14-generic-event-extensions.aps.md) |
| Work Item  | GEVX-002                                                                       |
| Issue      | [#296](https://github.com/eddacraft/kindling/issues/296)                       |
| Council    | Design pass, 2026-12-15 (verdict recorded on #296)                             |
| Depends on | GEVX-001, [list design](./2026-12-17-generic-event-list-design.md)             |

## Status and gate

The council design pass of 2026-12-15 found that kindling cannot settle prune
semantics alone. It blocked GEVX-002 on an amendment to anvil's ADR-116
(downstream issue #8761, a private repository). That amendment must answer four
questions (Q1–Q4 below).

This spec does everything that does not wait on the answers: it fixes the
transaction, wire, storage, import and recovery contract, and it turns each
open question into named options with their kindling cost and a
recommendation. It was reviewed independently against `main` on 2026-12-17,
and the findings are applied. When the amendment lands, the operator picks one
option per question, the spec's status moves to Accepted, and the build can
start once GEVX-001 has shipped.

Where this spec differs from the
[2026-11-23 design comment](https://github.com/eddacraft/kindling/issues/296#issuecomment-7088192834),
the council verdict of 2026-12-15 and this spec win.

## Context

anvil's governance record lets an operator prune retained evidence, on the
condition that the removal and a permanent prune receipt commit together
(ADR-116 §4). `generic-event@1` cannot express that. Its only removal is
single-row `forget`, a logical tombstone. A consumer-side sequence (append the
receipt, then forget row by row) leaves a crash window in which the permanent
receipt and the store disagree.

Truth on `main` (`ef42287`):

- Forget is the only removal. It runs in one `durable_write`. On a
  keyed-suspect project, a forget that hits a row returns `unconfirmed_hit`
  (`commit_indeterminate`) and rolls back
  (`crates/kindling-service/src/keyed.rs`, `forget_generic_event_with_busy_timeout`).
- Keyed append checks the existing key first, and enforces the detector only
  on a key miss (`keyed.rs`, append steps 4–5). `secret_detected` is "append,
  key miss only" in the parent contract.
- All three generic-event routes share one `BODY_LIMIT` of 365,912 bytes
  (`crates/kindling-server/src/generic_events.rs:28`).
- No column links a tombstone to whatever removed it.
- A 0.5 client maps an unknown 4xx on forget to
  `ForgetEventError::InvalidRequest { code }`, and does not retry it
  (`crates/kindling-client/src/generic_event.rs`, `forget_result`).
- `GenericEventLookup::Redacted` and `GenericEventForget::Redacted` are
  exhaustive struct variants, so adding a field to them is a breaking change to
  `kindling-types`.
- Import matches rows on key, scope and digest, not on `event_id`, and makes no
  reference checks (`crates/kindling-service/src/export.rs`).
- Nothing sets `secure_delete`, and the bundled SQLite is not built with
  `SQLITE_SECURE_DELETE`. The barrier checkpoints with `wal_checkpoint(FULL)`;
  every other checkpoint is SQLite's automatic PASSIVE one. No
  `journal_size_limit` is set, so a reused WAL keeps its old tail frames.

## Goals and non-goals

**Goals**

- Remove a bounded set of generic events and append one permanent receipt in a
  single durable transaction: all of it commits or none of it does.
- Give a prune the receipt, durability and recovery guarantees of keyed
  append, including a byte-identical replay.
- Let a consumer make the prune conditional on what it last read (Q3).
- Never let a prune receipt itself be forgotten, pruned or unlinked (Q4).

**Non-goals**

- A general multi-operation batch, or a `generic-event@2`.
- Atomicity across project stores (Q2).
- Freeing keys for reuse. A pruned key stays reserved.
- Erasing data outside the store's database and WAL files: backups, older
  bundles, copies the consumer made, and filesystem blocks freed by a
  truncate.

## Decisions settled without the ADR

| #   | Decision                                                                                                                                                        | Source                  |
| --- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------- |
| P-1 | Removal is a tombstone, not a row delete. The key stays reserved, and import's "never resurrect" rule keeps working.                                            | Design comment, council |
| P-2 | A separate feature entry, `generic-event-prune@1`, requiring `generic-event@1` and `generic-event-list@1`.                                                      | Design comment, council |
| P-3 | Prune ships in its own schema revision after GEVX-001's (12 at the time of writing), not shared with it.                                                        | Council, 2026-12-15     |
| P-4 | The prune route has its own body limit.                                                                                                                         | Council, 2026-12-15     |
| P-5 | It follows forget's `unconfirmed_hit` rule: on a keyed-suspect project whose barrier fails, nothing commits and the answer is `commit_indeterminate`.           | Council, 2026-12-15     |
| P-6 | A nullable `redacted_by` column links each pruned tombstone to its receipt's `event_id`. It identifies a replay and protects the receipt.                       | Design comment, council |
| P-7 | Failure, crash-window, re-check and client recovery rules are keyed append's, with prune's own terminal set.                                                    | Design comment          |
| P-8 | `maxRemoveKeys` is 256. A larger prune is split into several requests, each with its own receipt.                                                               | Design comment          |
| P-9 | The detector result is computed before the lock but enforced only when the receipt key is absent, as in keyed append, so a replay never meets a newer detector. | This spec (review)      |

## Questions for the ADR amendment

Each question below must be answered in ADR-116 before the build. The
recommendation is what kindling proposes to anvil.

### Q1. Logical or physical removal

A prune tombstone keeps the key, scope and payload SHA-256. For a short or
low-entropy payload, the digest can be confirmed by guessing. Old payload
bytes also stay in the database file's freed space and in WAL frames until
they are overwritten, which a reused WAL may never do for its tail.

| Option                                    | What kindling does                                                                                                                   | Cost                                                                                                                        |
| ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------- |
| **A. Logical**                            | Tombstone as forget does.                                                                                                            | None beyond the base design. Residual bytes stay in the database file, the WAL and backups.                                 |
| **B. Logical, unguessable digest**        | As A. anvil adds a nonce to every payload (conditions below).                                                                        | None in kindling. A documented consumer obligation. It does nothing about residual bytes.                                   |
| **C. Physical erasure of prune payloads** | As B, plus `secure_delete=ON` for the prune transaction and a WAL truncate after it, with a persisted pending state (details below). | A larger durable write for the prune only, one optional response field, and a persisted flag. Ordinary appends pay nothing. |

Option B holds only if the nonce comes from a CSPRNG, is fresh for each
payload, and is stored nowhere but that payload (not in the receipt, other
events or logs). Events written before anvil adopts the nonce keep guessable
digests.

Option C in detail:

- The prune's `durable_write` sets `PRAGMA secure_delete=ON` before `BEGIN`,
  reads it back, and restores it on every path, as it does for `synchronous`.
  `ON` is required: `FAST` leaves overflow-page payloads in the file. Measured
  on 2026-12-17 after an UPDATE that cleared a payload:

  | `secure_delete` | Checkpoint | Copies in the database file | Copies in the WAL    |
  | --------------- | ---------- | --------------------------- | -------------------- |
  | ON              | FULL       | 0                           | 40 (WAL still 28 KB) |
  | ON              | TRUNCATE   | 0                           | 0                    |
  | FAST, 20 KB     | any        | 1632                        | —                    |
  | OFF             | TRUNCATE   | 19                          | 0                    |

- After COMMIT the server runs `wal_checkpoint(TRUNCATE)`. TRUNCATE holds the
  writer lock while it waits for readers, bounded by the keyed busy timeout. If
  a reader holds an older snapshot, it returns busy and the response reports
  `"erasure": "pending"`.
- **Pending is persisted.** The prune transaction sets
  `generic_event_usage.erasure_pending = 1`, and only a successful TRUNCATE
  clears it. While the flag is set, the barrier and every writable open run
  TRUNCATE instead of FULL, so a restart cannot leave the payload in the WAL's
  tail.
- "Erased" means absent from the database and WAL files. A truncate frees
  filesystem blocks but does not overwrite them, and backups are untouched.

Dropping or scrubbing the digest from the tombstone is not offered. Replay
detection, import precedence and the `generic-event@1` receipt shape all depend
on the digest, so scrubbing it would be a `@2` change.

**Recommendation: C.** It is the only option that makes the removed payload
absent from the store's files, within kindling's control. Its cost falls on
prune alone. B is the minimum if anvil accepts residual bytes.

### Q2. Repository-wide prune across stores

kindling routes one store per project root (one per anvil worktree), and
atomicity across stores is a non-goal.

**Recommendation:** each store gets its own prune request and its own receipt.
anvil carries a shared prune-plan id in every receipt payload, and its
projection treats a plan as complete only when every store's receipt is present.
kindling adds nothing for this. The ADR must accept that a crash can leave a
plan partly applied, each part valid and receipted.

### Q3. Rechecks inside the transaction

ADR-116 §4 requires holds and unresolved settings operations to be rechecked
inside the prune transaction. The design comment checked only that each named
key is live.

| Option                     | Shape                                                                                                                                                                                                                            | Behaviour                                                                                                                                             |
| -------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| **A. Store-wide guard**    | `ifMaxChangeSeq: n`: fail if any row changed after `n`.                                                                                                                                                                          | Simple, but any unrelated write fails the prune, including the previous request of a split prune. It can livelock under steady write traffic.         |
| **B. Per-key CAS**         | Each `remove` entry carries the `eventId` it expects.                                                                                                                                                                            | Catches changes to the removed rows only. It cannot see a hold stored under another key, which is what §4 needs.                                      |
| **C. Filtered list guard** | `guard: { cursor, schemaNames }`. The cursor comes from a GEVX-001 list traversal with the same `schemaNames` and no time range. The prune fails if any row matching that filter has a `change_seq` above the cursor's position. | Catches exactly the changes anvil reads: a new or forgotten hold, or a settings operation. It ignores unrelated traffic and reuses GEVX-001's cursor. |

**Recommendation: C.** anvil lists its hold and settings schemas to
`hasMore: false`, decides, and sends the final cursor as the guard. The guard
is checked inside the prune's write transaction, before any tombstone, so
nothing can land between the check and the commit. A failed guard returns
`409 prune_guard_failed` and changes nothing.

- The cursor is validated exactly as list validates it (store epoch, project,
  filter digest, not ahead).
- **The guard schemas must be disjoint from the receipt's schema and from
  every removed schema** (`400 invalid_envelope {field: "guard.schemaNames"}`).
  Otherwise the first request of a split prune (P-8) would advance
  `change_seq` in a guarded schema and fail every later request that reuses
  the cursor. Concurrent prunes of the same keys are already caught by the
  live-row precondition.
- A replay is identified before the guard is evaluated, so a retry of a prune
  that already committed still gets 200.

### Q4. Receipts are permanent

**Recommendation: enforce it in the store, and check it explicitly in code.**

Three triggers make a receipt, and its links, permanent:

```sql
-- A receipt cannot be tombstoned.
CREATE TRIGGER IF NOT EXISTS generic_events_protect_receipt
BEFORE UPDATE OF redacted_at ON generic_events
WHEN OLD.redacted_at IS NULL AND NEW.redacted_at IS NOT NULL
 AND EXISTS (SELECT 1 FROM generic_events WHERE redacted_by = OLD.event_id)
BEGIN
  SELECT RAISE(ABORT, 'generic event is a prune receipt');
END;

-- A link, once written, never changes.
CREATE TRIGGER IF NOT EXISTS generic_events_redacted_by_once
BEFORE UPDATE OF redacted_by ON generic_events
WHEN OLD.redacted_by IS NOT NULL AND NEW.redacted_by IS NOT OLD.redacted_by
BEGIN
  SELECT RAISE(ABORT, 'redacted_by is write-once');
END;

-- A receipt cannot be deleted.
CREATE TRIGGER IF NOT EXISTS generic_events_protect_receipt_delete
BEFORE DELETE ON generic_events
WHEN EXISTS (SELECT 1 FROM generic_events WHERE redacted_by = OLD.event_id)
BEGIN
  SELECT RAISE(ABORT, 'generic event is a prune receipt');
END;
```

The trigger is the backstop. New code checks for a receipt before it writes,
so it can answer precisely:

- **Forget** (new daemon): after the suspect check and before the tombstone,
  `EXISTS (… WHERE redacted_by = :event_id)` answers `409 key_protected` and
  rolls back. A new client treats `key_protected` as terminal, including on a
  re-send: it proves the row exists and nothing changed.
- **Prune:** a named receipt fails the precondition, listed under `protected`.
- **Import:** a tombstone that would redact a receipt fails the whole import,
  naming the key.

On a **0.5.x daemon** serving a revision-12 database, the trigger fails the
forget's UPDATE before COMMIT. Its re-check finds the row still live and
answers `commit_failed`, or `commit_indeterminate` on a suspect project. A 0.5
caller therefore sees `FailedCommit { Storage }` on a first attempt, which
reads as a transient fault and may be retried indefinitely, or `Indeterminate`
on a re-send. Nothing changes in either case, so it fails closed. This is
documented in the mixed-version table, and anvil must not forget receipts
through a 0.5.x daemon. A 0.5.x import that would tombstone a receipt fails as
a whole.

## Storage (revision 12)

```sql
ALTER TABLE generic_events ADD COLUMN redacted_by TEXT;   -- receipt event_id; NULL for forget and live rows
ALTER TABLE generic_event_usage ADD COLUMN erasure_pending INTEGER NOT NULL DEFAULT 0;   -- Q1 option C only
CREATE INDEX IF NOT EXISTS idx_generic_events_redacted_by
  ON generic_events(redacted_by) WHERE redacted_by IS NOT NULL;
-- plus the three Q4 triggers
```

The protect trigger's lookup uses the partial index as a covering index
(checked with `EXPLAIN QUERY PLAN`).

`migrate_012` follows `migrate_011`: one `IMMEDIATE` transaction, re-check row
12 under the lock, add each column only if `pragma_table_info` lacks it,
create the index and triggers, record `(12, '012_generic_event_prune', …)`. No
backfill is needed, because no pruned rows exist before revision 12.
`user_version` stays 6. `schema/schema.sql`, `schema/version.json`, the
vendored copy and `KNOWN_SCHEMA_REVISION` in
`crates/kindling-client/src/config.rs` are updated together. As in GEVX-001,
the implementer takes the next free revision number at build time.

**Additive rule exception.** `schema/README.md` says a trigger on an existing
table is additive only when it cannot make an older writer's statement fail.
The Q4 triggers exist to fail an older writer's tombstone of a receipt. The
revision stays additive (`user_version` 6) under a written exception added to
that section: "a protect trigger may fail an older writer's tombstone, link
change or delete of a protected row; the failure is a rollback, and nothing
else an older writer does is affected." `schema_revision_12.rs` pins it with
0.5-style writes: an ordinary forget succeeds, a receipt forget rolls back.

## Wire contract

### `POST /v1/generic-events/prune`

```jsonc
// request
{
  "remove": [                                     // 1..=maxRemoveKeys, no duplicate pair
    { "schemaName": "anvil.governance.approval", "key": "…" }
  ],
  "receipt": { /* generic-event@1 envelope, exactly as for POST /v1/generic-events */ },
  "guard": {                                      // optional (Q3, option C)
    "cursor": "gl1.<base64url>",
    "schemaNames": ["anvil.governance.hold", "anvil.settings.operation"]
  }
}

// 201 committed, 200 replay
{
  "receipt": { /* GenericEventReceipt of the appended row */ },
  "removed": [                                    // sorted by (schemaName, key)
    { "receipt": { /* receipt of the removed row */ }, "redactedAt": 1763456400000 }
  ],
  "erasure": "complete"                           // Q1 option C only: "complete" | "pending"
}
```

A replay rebuilds `receipt` and `removed` from the stored rows, byte-identical
to the first answer. `erasure` is outside byte identity: it reports the current
state, and a replay while erasure is pending retries the truncate first.

Rejected with `400 invalid_envelope {field}` before any store access:

- an empty `remove`, or more than `maxRemoveKeys` entries;
- a duplicate `(schemaName, key)` pair;
- the receipt's own key inside `remove`;
- a `guard` with an empty `schemaNames`, more than `maxSchemaNameFilters`, a
  duplicate name, or a name equal to the receipt's schema or a removed schema
  (Q3);
- the usual envelope, schema-name and key grammar errors.
  `WireError::from_json` learns the nested paths (`remove[i].key`,
  `receipt.*`, `guard.*`), or they would all report as `envelope`.

A malformed guard cursor, or one for another store, project or filter, or one
ahead of the store, is `400 cursor_invalid` with list's `details.reason` values.

### Body limit

The prune route has its own `DefaultBodyLimit`. The key grammar allows `"` and
`\`, which JSON escapes to two bytes, so a 256-byte key can take 512 bytes on
the wire. Per `remove` entry the allowance is 128 (schema name) + 2 × 256 (key)
\+ 32 (framing) = 672 bytes.

```text
BODY_LIMIT (one maximum receipt)   365,912
256 entries × 672                  172,032
guard                               16,384
total                              554,328 bytes (about 554 KB)
```

A unit test derives the limit from the constants and checks that a maximum
request, built by `kindling-client`'s own serializer with keys made entirely of
`"`, fits. A body over the limit is a bare `413`, which carries no size
details.

### Transaction

All inside the project's keyed permit and one `durable_write`:

1. **Before the lock:** validate, run the detector on the receipt and keep the
   result (as `PreparedGenericEvent` does), compute the receipt digest, decode
   the guard cursor's shape, refresh the free-space cache.
2. **Barrier:** prune always touches existing rows, so on a keyed-suspect
   project the barrier runs once. If the project is still suspect, the
   transaction rolls back with `unconfirmed_hit` (`commit_indeterminate`), as
   forget does (P-5).
3. **Receipt key:**
   - Present with a matching digest, and the tombstones whose `redacted_by` is
     its `event_id` exactly match the request's `remove` set: **replay**. Roll
     back and return 200, rebuilt from those rows.
   - Present otherwise: `409 key_conflict`, or `key_redacted` if the receipt
     key is a tombstone. A key a plain append already used lands here, because
     `remove` is never empty and no tombstone points at it.
   - Absent: continue.
4. **Detector:** on a receipt-key miss only, a detector hit from step 1 gives
   `422 secret_detected` and a rollback (P-9). A replay is never refused by a
   detector that changed between attempts.
5. **Guard (Q3):** validate the cursor against this store, then fail with
   `409 prune_guard_failed` if any row matching `schemaNames` has a
   `change_seq` above the cursor's position. This is one indexed probe per name
   on GEVX-001's `generic_event_changes(schema_name, change_seq)`.
6. **Preconditions:** every pair in `remove` must be a live row that no
   `redacted_by` points at. Otherwise `409 prune_precondition_failed` with
   `details { notFound: [...], redacted: [...], protected: [...] }`, listing
   every failing pair, sorted.
7. **Floor:** the cached free-space value is checked before any write, as
   append does; `507 low_disk` rolls back.
8. **Tombstones:** in `(schemaName, key)` order, set `payload = NULL`,
   `redacted_at = now`, `redacted_by = <new receipt event_id>`. The usage
   trigger frees the bytes. GEVX-001's trigger moves each tombstone to the end
   of the change sequence. Under Q1 option C, set `erasure_pending = 1`.
9. **Quota:** measured after the removals, so a prune works on a project at
   its quota; `507 quota_exceeded` rolls back.
10. **Insert and COMMIT:** the receipt row is numbered after every tombstone,
    so a list follower sees the tombstones and then the receipt, in one
    snapshot. Return 201.
11. **Q1 option C only:** after COMMIT, `wal_checkpoint(TRUNCATE)`. On success,
    clear `erasure_pending` and answer `complete`; otherwise answer `pending`.

**Re-check.** After a `BeforeCommit`, `Full` or `NotDurable` failure, prune
re-runs step 3 as a read, mirroring `recheck_append`: a matching replay returns
the original answer; a receipt key that is absent, or present with no matching
tombstones, gives `commit_failed`; an error, or a suspect project, gives
`commit_indeterminate`.

### Errors and recovery

| Status | Code                           | Meaning                                              | Nothing changed |
| ------ | ------------------------------ | ---------------------------------------------------- | --------------- |
| 400    | `invalid_envelope`             | request shape (above)                                | yes             |
| 400    | `unsupported_envelope_version` | receipt envelope version                             | yes             |
| 400    | `missing_project`              | as other routes                                      | yes             |
| 400    | `cursor_invalid`               | guard cursor                                         | yes             |
| 409    | `key_conflict`, `key_redacted` | receipt key taken by something else                  | yes             |
| 409    | `prune_precondition_failed`    | a named key is missing, already removed or protected | yes             |
| 409    | `prune_guard_failed`           | a guarded row changed after the cursor               | yes             |
| 413    | `payload_too_large`            | receipt payload over `maxPayloadBytes`               | yes             |
| 413    | (bare)                         | request body over the route's limit                  | yes             |
| 422    | `secret_detected`              | detector hit on the receipt, receipt key absent      | yes             |
| 503    | `store_busy`                   | as append                                            | yes             |
| 507    | `quota_exceeded`, `low_disk`   | as append                                            | yes             |
| 500    | `commit_failed`                | as append                                            | yes             |
| 500    | `commit_indeterminate`         | outcome unknown, including `unconfirmed_hit`         | unknown         |

The server-error table and crash windows W0–W3 are keyed append's. The client
sends **exactly one** re-send of the identical request after a transport failure
that follows sent bytes, a deadline, `commit_indeterminate` or an unknown 5xx.
On that re-send, 200, 201, `key_conflict` and `key_redacted` are terminal.
Anything else, including `prune_precondition_failed` and `prune_guard_failed`,
is `Indeterminate`. Any prune-capable daemon on the same store answers an
already-committed prune with 200, so another answer means the re-send reached a
daemon bound to another store, or an older one, and only the row's own state
counts.

## Capability

```json
{
  "name": "generic-event-prune",
  "version": 1,
  "limits": { "maxRemoveKeys": 256 }
}
```

It is advertised only when `generic-event@1` and `generic-event-list@1` are.
The guard's filter limit is list's `maxSchemaNameFilters`.

## Additive fields elsewhere

- **Wire:** `redacted` answers from lookup, forget and list gain an optional
  `redactedBy` (the receipt's `eventId`), serialised only when set, so
  lookup and forget bytes stay the same for unpruned rows. 0.5 clients ignore
  unknown fields.
- **Rust types:** GEVX-001's `GenericEventListEntry::Redacted` gains
  `redacted_by: Option<String>`. GEVX-001 marks its entry variants
  `#[non_exhaustive]`, so this is not a breaking change.
  `GenericEventLookup::Redacted` and `GenericEventForget::Redacted` are
  exhaustive in 0.5, so adding the field there breaks `kindling-types`.
  **Recommendation:** add it to those two in the same minor release that ships
  prune, which as a 0.x minor may break, and mark both variants
  `#[non_exhaustive]` at the same time so later fields are additive.
- **Store:** `generic.rs` `COLUMNS` and `from_row` gain `redacted_by`.

## Export and import

`"2.0"` tombstones gain an optional `redactedBy`.

**Export.** A full export carries every receipt and its tombstones. A
scope-filtered export (`in_scope`) could split them, so it keeps a prune
together: when any tombstone with a `redactedBy`, or any receipt such a
tombstone points at, is in scope, every row of that prune is exported.

**Import** validates links before any write, inside the existing
all-or-nothing generic-event checks, and fails the whole import naming the key
when a check fails:

1. `redactedBy` on a live-shape row is malformed (`well_formed` rejects it).
2. Each `redactedBy` must name the `eventId` of a live row in the same bundle.
   That row is the receipt. A dangling or non-live target fails.
3. Import matches rows on key, scope and digest, so the bundle's receipt may
   match a stored row with a different `event_id`. Import maps each link to the
   stored `event_id` of the receipt's key, inserted or skipped, so links always
   point at the receipt as stored.
4. An incoming linked tombstone that redacts a matching live row writes the
   mapped link. A link is never written to a row that is not being tombstoned
   by that bundle's own prune.
5. An incoming tombstone that would redact a stored receipt fails (Q4).

Import precedence is otherwise unchanged: an incoming tombstone that matches an
existing tombstone on key, scope and digest is skipped, whatever `redactedBy`
says. Import never un-tombstones, so it cannot resurrect a pruned row.

## Mixed-version matrix

| Combination                                               | Result                                                                                                                         |
| --------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| New client → daemon without `generic-event-prune@1`       | Not advertised; the route is a bare 404, so `Unsupported`                                                                      |
| 0.5.x daemon, forget of a receipt on revision 12          | Trigger rollback: `FailedCommit { Storage }` or `Indeterminate`; nothing changes (fails closed)                                |
| 0.5.x daemon, ordinary forget or append on revision 12    | Unaffected                                                                                                                     |
| 0.5.x export of a revision-12 store                       | Drops `redactedBy`: its export names its columns. Importing that bundle elsewhere loses the links and the receipt's protection |
| 0.5.x import of a bundle with `redactedBy`                | Drops the unknown field, with the same loss. Import never un-tombstones, so nothing is resurrected                             |
| Pre-revision-12 binary after a downgrade, then re-upgrade | Row 12 stays recorded and the triggers stay in place                                                                           |

anvil must export and import prune-bearing stores with a prune-capable binary.
This goes in `docs/integrations.md`.

## Rust API

```rust
pub struct GenericEventKeyRef { pub schema_name: String, pub key: String }

#[non_exhaustive]
pub struct GenericEventPruneGuard {
    pub cursor: String,
    pub schema_names: Vec<String>,
}

#[non_exhaustive]
pub struct GenericEventPruneReceipt {
    pub receipt: GenericEventReceipt,
    pub removed: Vec<GenericEventRemoved>,
    pub erasure: Option<GenericEventErasure>,   // Q1 option C only
}

pub async fn prune_generic_events(
    &self,
    remove: &[GenericEventKeyRef],
    receipt: &GenericEvent,
    guard: Option<&GenericEventPruneGuard>,
    opts: &GenericEventOptions,
) -> Result<GenericEventPruneReceipt, PruneEventsError>;

pub enum PruneEventsError {
    // AppendEventError's variants:
    Unsupported { detail: String },
    Unavailable { message: String },
    RejectedPayload(RejectReason),
    Conflict(ConflictKind),
    Quota { limit_bytes: u64, used_bytes: u64 },
    LowDisk { free_bytes: u64, floor_bytes: u64 },
    FailedCommit { kind: CommitFailure, message: String },
    Indeterminate { message: String },
    // prune's own:
    Precondition { not_found: Vec<GenericEventKeyRef>, redacted: Vec<GenericEventKeyRef>,
                   protected: Vec<GenericEventKeyRef> },
    GuardFailed,
    CursorInvalid { reason: String, message: String },
}
```

`PruneEventsError` is exhaustive, matching `AppendEventError`. On
`kindling-client::Client` and `kindling-runtime`, with a matching
`generic_event_prune_support()`. `ForgetEventError` reports `key_protected`
through its existing `InvalidRequest { code }`.

## Test and validation plan

- **Store:** migration 012 fresh versus migrated, idempotent under racing
  opens. The Q4 triggers refuse a receipt's tombstone, link change and delete,
  and let ordinary forgets through. 0.5-style writes pin the additive-rule
  exception.
- **Transaction:** every row of the prototype table in the design comment; the
  step order (replay before detector, guard and preconditions); a replay under
  a stricter detector version succeeds; a guard failing on a new hold and on a
  forgotten hold, and passing on unrelated traffic; a guard naming the receipt
  or a removed schema is rejected; a replay after the guard would now fail;
  precondition reporting of all three lists at once; quota at its limit; each
  re-check outcome.
- **Forget:** a new daemon answers `key_protected` for a receipt; a 0.5.x-shape
  forget fails closed.
- **Ordering:** a list follower sees the tombstones, then the receipt, in one
  page or across pages.
- **Crash suite:** the keyed-append failpoints applied to prune
  (`--features test-failpoints`), covering W0–W3 and the single re-send.
- **Import and export:** each import check (dangling link, link on a live row,
  receipt matched under another `event_id`, tombstoning a stored receipt), and
  a scope-filtered export keeping a prune together.
- **Wire:** golden request, response, error and capability bodies; the body
  limit derived from the constants with all-`"` keys; `redactedBy` absent for
  unpruned rows.
- **Q1 option C, if chosen:** after a prune and a successful truncate, the
  payload bytes are absent from the database file and the WAL (byte search);
  `secure_delete` reads back as 1 during the prune; `erasure` is `pending` while
  a reader holds an old snapshot; a restart with `erasure_pending` set
  truncates the WAL.

Commands: as GEVX-001, plus the failpoint suite above.

## Delivery

After GEVX-001 ships and the amendment is recorded:

1. Migration 012, `schema/` (with the README exception), the Q4 triggers,
   `KNOWN_SCHEMA_REVISION`, `COLUMNS` and `from_row`, with store tests.
2. Service transaction, forget's `key_protected` check, route, capability,
   types, client and runtime methods, and export and import of `redactedBy`.
3. Docs (`docs/integrations.md`, `docs/data-model.md`, `docs/architecture.md`,
   `SECURITY.md` trust-boundary wording on removal), CHANGELOG and
   ENGINEERING-HISTORY.

## Open questions

1. Q1–Q4, answered in the ADR-116 amendment (downstream issue #8761).
2. Whether `maxRemoveKeys` 256 is right once Q1 is chosen. Under option C the
   durable write grows with the number of pages touched; the bench should
   measure p95 at 256 keys before the limit is fixed.
