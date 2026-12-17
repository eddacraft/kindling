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
transaction, wire, storage and recovery contract, and it turns each open
question into named options with their kindling cost and a recommendation.
When the amendment lands, the operator picks one option per question, the
spec's status moves to Accepted, and the build can start once GEVX-001 has
shipped.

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
- All three generic-event routes share one `BODY_LIMIT` of about 366 KB
  (`crates/kindling-server/src/generic_events.rs:28`).
- No column links a tombstone to whatever removed it.
- A 0.5 client maps an unknown 4xx on forget to
  `ForgetEventError::InvalidRequest { code }`, which it does not retry
  (`crates/kindling-client/src/generic_event.rs`, `forget_result`).
- `GenericEventLookup::Redacted` and `GenericEventForget::Redacted` are
  exhaustive struct variants, so adding a field to them is a breaking change to
  `kindling-types`.

## Goals and non-goals

**Goals**

- Remove a bounded set of generic events and append one permanent receipt in a
  single durable transaction: all of it commits or none of it does.
- Give a prune the receipt, durability and recovery guarantees of keyed
  append, including a byte-identical replay.
- Let a consumer make the prune conditional on what it last read (Q3).
- Never let a prune receipt itself be forgotten or pruned (Q4).

**Non-goals**

- A general multi-operation batch, or a `generic-event@2`.
- Atomicity across project stores (Q2).
- Freeing keys for reuse. A pruned key stays reserved.
- Erasing data outside the store: backups, older bundles and copies the
  consumer made.

## Decisions settled without the ADR

| #   | Decision                                                                                                                                              | Source                  |
| --- | ----------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------- |
| P-1 | Removal is a tombstone, not a row delete. The key stays reserved, and import's "never resurrect" rule keeps working.                                  | Design comment, council |
| P-2 | A separate feature entry, `generic-event-prune@1`, requiring `generic-event@1` and `generic-event-list@1`.                                            | Design comment, council |
| P-3 | Prune ships in its own schema revision after GEVX-001's (12 at the time of writing), not shared with it.                                              | Council, 2026-12-15     |
| P-4 | The prune route has its own body limit.                                                                                                               | Council, 2026-12-15     |
| P-5 | It follows forget's `unconfirmed_hit` rule: on a keyed-suspect project whose barrier fails, nothing commits and the answer is `commit_indeterminate`. | Council, 2026-12-15     |
| P-6 | A nullable `redacted_by` column links each pruned tombstone to its receipt's `event_id`. It identifies a replay and protects the receipt.             | Design comment, council |
| P-7 | Failure, crash-window and client recovery rules are keyed append's, with prune's own terminal set.                                                    | Design comment          |
| P-8 | `maxRemoveKeys` is 256. A larger prune is split into several requests, each with its own receipt.                                                     | Design comment          |

## Questions for the ADR amendment

Each question below must be answered in ADR-116 before the build. The
recommendation is what kindling proposes to anvil.

### Q1. Logical or physical removal

A prune tombstone keeps the key, scope and payload SHA-256. For a short or
low-entropy payload, the digest can be confirmed by guessing. Kindling sets no
`secure_delete`, and checkpoints use `wal_checkpoint(FULL)`, which leaves old
page images in the WAL file until it is reused.

| Option                                 | What kindling does                                                                                                                                                                                                                                                                                                             | Cost                                                                                                                                                                                                            |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **A. Logical**                         | Tombstone as forget does.                                                                                                                                                                                                                                                                                                      | None beyond the base design. Residual bytes stay in the WAL, free pages and backups.                                                                                                                            |
| **B. Logical, unguessable digest**     | As A. anvil adds a random 128-bit nonce field to every payload it stores, so the retained digest cannot be confirmed by guessing.                                                                                                                                                                                              | None in kindling. A documented consumer obligation.                                                                                                                                                             |
| **C. Physical erasure of prune bytes** | As B, and the prune transaction runs with `PRAGMA secure_delete=ON`, set before `BEGIN` and restored on every path like `synchronous`. After COMMIT the server runs `wal_checkpoint(TRUNCATE)`. If readers block the truncate, the response reports `"erasure": "pending"` and the daemon retries at the next idle checkpoint. | A larger durable write for the prune only, a new optional response field, and a retry loop for the pending truncate. Ordinary appends pay nothing. This also delivers the physical-erasure follow-up for prune. |

Dropping or scrubbing the digest from the tombstone is not offered. Replay
detection, import precedence and the `generic-event@1` receipt shape all depend
on the digest, so scrubbing it would be a `@2` change.

**Recommendation: C.** It is the only option that makes "the removed payload
is gone" true on disk inside kindling's control. Its cost falls on prune alone.
B is the minimum if anvil accepts residual bytes until the WAL is reused.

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

| Option                     | Shape                                                                                                                                                                                                                            | Behaviour                                                                                                                                                           |
| -------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **A. Store-wide guard**    | `ifMaxChangeSeq: n`: fail if any row changed after `n`.                                                                                                                                                                          | Simple, but any unrelated write fails the prune. It can livelock under steady write traffic, and the cursor would need to expose `n`.                               |
| **B. Per-key CAS**         | Each `remove` entry carries the `eventId` it expects.                                                                                                                                                                            | Catches changes to the removed rows only. It cannot see a hold stored under another key, which is what §4 needs.                                                    |
| **C. Filtered list guard** | `guard: { cursor, schemaNames }`. The cursor comes from a GEVX-001 list traversal with the same `schemaNames` and no time range. The prune fails if any row matching that filter has a `change_seq` above the cursor's position. | Catches exactly the changes anvil reads: a new or forgotten hold, or a settings operation. It ignores unrelated traffic and reuses GEVX-001's cursor and its index. |

**Recommendation: C.** anvil lists its hold and settings schemas to
`hasMore: false`, decides, and sends the final cursor as the guard. The guard
is checked inside the prune's write transaction, before any tombstone, so
nothing can land between the check and the commit. A failed guard returns
`409 prune_guard_failed` and changes nothing. The cursor is validated exactly
as list validates it (store epoch, project and filter digest). A replay is
identified before the guard is evaluated, so a retry of a prune that already
committed still gets 200.

### Q4. Receipts are never removable

**Recommendation: enforce it in the store.** A trigger refuses to tombstone any
row that a `redacted_by` points at:

```sql
CREATE TRIGGER IF NOT EXISTS generic_events_protect_receipt
BEFORE UPDATE OF redacted_at ON generic_events
WHEN OLD.redacted_at IS NULL AND NEW.redacted_at IS NOT NULL
 AND EXISTS (SELECT 1 FROM generic_events WHERE redacted_by = OLD.event_id)
BEGIN
  SELECT RAISE(ABORT, 'generic event is a prune receipt');
END;
```

- A forget of a receipt returns `409 key_protected`. A 0.5 client reports it as
  `ForgetEventError::InvalidRequest { code: "key_protected" }` and does not
  retry.
- A prune naming a receipt fails its precondition with the key listed under
  `protected`.
- A 0.5.x daemon serving forget on a revision-12 database hits the trigger
  before COMMIT. Its re-check finds the row still live and answers
  `commit_failed`. Nothing changes, so it fails closed.
- An import that would tombstone a receipt fails as a whole, naming the key.

## Storage (revision 12)

```sql
ALTER TABLE generic_events ADD COLUMN redacted_by TEXT;   -- receipt event_id; NULL for forget and live rows
CREATE INDEX IF NOT EXISTS idx_generic_events_redacted_by
  ON generic_events(redacted_by) WHERE redacted_by IS NOT NULL;
-- plus generic_events_protect_receipt (Q4)
```

`migrate_012` follows `migrate_011`: one `IMMEDIATE` transaction, re-check row
12 under the lock, add the column only if `pragma_table_info` lacks it, create
the index and trigger, record `(12, '012_generic_event_prune', …)`. No backfill
is needed, because no pruned rows exist before revision 12. `user_version` stays 6. `schema/schema.sql`, `schema/version.json` and the vendored copy are
updated together. As in GEVX-001, the implementer takes the next free revision
number at build time.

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

// 201 committed, 200 replay (byte-identical)
{
  "receipt": { /* GenericEventReceipt of the appended row */ },
  "removed": [                                    // sorted by (schemaName, key)
    { "receipt": { /* receipt of the removed row */ }, "redactedAt": 1763456400000 }
  ],
  "erasure": "complete"                           // only under Q1 option C: "complete" | "pending"
}
```

Rejected with `400 invalid_envelope {field}` before any store access:

- an empty `remove`, or more than `maxRemoveKeys` entries;
- a duplicate `(schemaName, key)` pair;
- the receipt's own key inside `remove`;
- a `guard` with an empty `schemaNames`, more than `maxSchemaNameFilters`, or
  a duplicate name;
- the usual envelope, schema-name and key grammar errors.

A malformed guard cursor, or one for another store, project or filter, is
`400 cursor_invalid` with list's `details.reason` values.

The detector runs on the receipt envelope only. Keys in `remove` already exist,
so they get the grammar check alone.

### Body limit

The prune route has its own `DefaultBodyLimit`: the generic-event
`BODY_LIMIT` (one maximum receipt), plus `maxRemoveKeys × 448` bytes (a
128-byte schema name, a 256-byte key and JSON framing per entry), plus 16 KiB
for the guard. That is about 494 KB at 256 keys. A unit test derives the
limit from the constants and checks that a maximum request fits.

### Transaction

All inside the project's keyed permit and one `durable_write`:

1. **Before the lock:** validate, run the detector on the receipt, compute its
   digest, decode the guard cursor's shape, refresh the free-space cache.
2. **Barrier:** prune always touches existing rows, so on a keyed-suspect
   project the barrier runs once. If the project is still suspect, the
   transaction rolls back with `unconfirmed_hit` (`commit_indeterminate`), as
   forget does (P-5).
3. **Receipt key:**
   - Absent: continue.
   - Present with a matching digest, and the tombstones whose `redacted_by` is
     its `event_id` exactly match the request's `remove` set: **replay**.
     Roll back and return 200 with the response rebuilt from those rows.
   - Otherwise: `409 key_conflict`, or `key_redacted` if the receipt key is a
     tombstone. A key that a plain append already used lands here, because no
     tombstone points at it.
4. **Guard (Q3):** validate the cursor against this store, then fail with
   `409 prune_guard_failed` if any row matching `schemaNames` has a
   `change_seq` above the cursor's position. This is one indexed probe per
   name on GEVX-001's `generic_event_changes(schema_name, change_seq)`.
5. **Preconditions:** every pair in `remove` must be a live row that no
   `redacted_by` points at. Otherwise `409 prune_precondition_failed` with
   `details { notFound: [...], redacted: [...], protected: [...] }`, listing
   every failing pair, sorted.
6. **Tombstones:** in `(schemaName, key)` order, set `payload = NULL`,
   `redacted_at = now`, `redacted_by = <new receipt event_id>`. The usage
   trigger frees the bytes. GEVX-001's trigger moves each tombstone to the end
   of the change sequence.
7. **Quota and floor:** quota is measured after the removals, so a prune works
   on a project at its quota. The low-disk floor still applies, because the WAL
   needs room.
8. **Insert and COMMIT:** the receipt row is stamped after every tombstone, so
   a list follower sees the tombstones and then the receipt, in one snapshot.
   Return 201.
9. **Q1 option C only:** after COMMIT, `wal_checkpoint(TRUNCATE)`; set
   `erasure` from its result.

The detector check runs at step 1, so a detector hit never reaches the lock. A
replay with a secret in its receipt cannot exist, because the original append
would have been refused.

### Errors and recovery

| Status | Code                           | Meaning                                              | Nothing changed |
| ------ | ------------------------------ | ---------------------------------------------------- | --------------- |
| 400    | `invalid_envelope`             | request shape (above)                                | yes             |
| 400    | `cursor_invalid`               | guard cursor                                         | yes             |
| 422    | `secret_detected`              | detector hit on the receipt                          | yes             |
| 409    | `key_conflict`, `key_redacted` | receipt key taken by something else                  | yes             |
| 409    | `prune_precondition_failed`    | a named key is missing, already removed or protected | yes             |
| 409    | `prune_guard_failed`           | a guarded row changed after the cursor               | yes             |
| 413    | `payload_too_large`            | receipt payload                                      | yes             |
| 503    | `store_busy`                   | as append                                            | yes             |
| 507    | `quota_exceeded`, `low_disk`   | as append                                            | yes             |
| 500    | `commit_failed`                | as append                                            | yes             |
| 500    | `commit_indeterminate`         | outcome unknown, including `unconfirmed_hit`         | unknown         |

The server-error table and crash windows W0–W3 are keyed append's. The client
sends **exactly one** re-send of the identical request after a transport failure
that follows sent bytes, a deadline, `commit_indeterminate` or an unknown 5xx.
On that re-send, 200, 201, `key_conflict` and `key_redacted` are terminal.
Anything else, including `prune_precondition_failed` and `prune_guard_failed`,
is `Indeterminate`: after an ambiguous first attempt, a missing key may mean the
first attempt committed under a different daemon.

## Capability

```json
{ "name": "generic-event-prune", "version": 1, "limits": { "maxRemoveKeys": 256 } }
```

It is advertised only when `generic-event@1` and `generic-event-list@1` are.
The guard's filter limit is list's `maxSchemaNameFilters`.

## Additive fields elsewhere

- **Wire:** `redacted` answers from lookup, forget and list gain an optional
  `redactedBy` (the receipt's `eventId`), present only for pruned rows. 0.5
  clients ignore unknown fields.
- **Bundles:** `"2.0"` tombstones gain an optional `redactedBy`. Import writes
  it. An incoming tombstone that matches an existing tombstone on key, scope and
  digest is still skipped, whatever `redactedBy` says. Import precedence is
  otherwise unchanged.
- **Rust types:** GEVX-001's `GenericEventListEntry::Redacted` gains
  `redacted_by: Option<String>`. GEVX-001 marks its entry variants
  `#[non_exhaustive]`, so this is not a breaking change. `GenericEventLookup::Redacted` and `GenericEventForget::Redacted` are
  exhaustive in 0.5, so adding the field there breaks `kindling-types`.
  **Recommendation:** add it to those two in the same minor release that ships
  prune, which as a 0.x minor may break, and mark both variants
  `#[non_exhaustive]` at the same time so later fields are additive.

## Rust API

```rust
pub struct GenericEventKeyRef { pub schema_name: String, pub key: String }

pub struct GenericEventPruneGuard {      // #[non_exhaustive]
    pub cursor: String,
    pub schema_names: Vec<String>,
}

pub struct GenericEventPruneReceipt {    // #[non_exhaustive]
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
`generic_event_prune_support()`.

## Test and validation plan

- **Store:** migration 012 fresh versus migrated, idempotent under racing
  opens. The protect trigger refuses forget, prune and import tombstoning of a
  receipt, and lets ordinary forgets through.
- **Transaction:** every row of the prototype table in the design comment; a
  guard failing on a new hold, on a forgotten hold, and passing on unrelated
  traffic; a replay after the guard would now fail; precondition reporting of
  all three lists at once; quota at its limit.
- **Ordering:** a list follower sees the tombstones, then the receipt, in one
  page or across pages.
- **Crash suite:** the keyed-append failpoints applied to prune
  (`--features test-failpoints`), covering W0–W3 and the single re-send.
- **Mixed version:** a 0.5.x forget of a receipt on revision 12 fails closed.
- **Wire:** golden request, response, error and capability bodies, and the body
  limit derived from the constants.
- **Q1 option C, if chosen:** after a prune and a successful truncate, the
  pruned payload bytes are absent from the database file and the WAL (byte
  search), and `erasure` is `pending` while a reader holds the WAL.

Commands: as GEVX-001, plus the failpoint suite above.

## Delivery

After GEVX-001 ships and the amendment is recorded:

1. Migration 012, `schema/` and the protect trigger, with store tests.
2. Service transaction, route, capability, types, client and runtime methods,
   export and import of `redactedBy`.
3. Docs (`docs/integrations.md`, `docs/data-model.md`, `docs/architecture.md`,
   `SECURITY.md` trust-boundary wording on removal), CHANGELOG and
   ENGINEERING-HISTORY.

## Open questions

1. Q1–Q4, answered in the ADR-116 amendment (downstream issue #8761).
2. Whether `maxRemoveKeys` 256 is right once Q1 is chosen. Under option C the
   durable write grows with the number of pages touched; the bench should
   measure p95 at 256 keys before the limit is fixed.
