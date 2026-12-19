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

This proposal covers one store and logical tombstones. It incorporates the
[design discussion](https://github.com/eddacraft/kindling/issues/296#issuecomment-7088192834)
and the council's constraints. The recommendations below remain open. After
the amendment, the operator must confirm the choices and review the revised
contract. Implementation also waits for GEVX-001 to ship. If physical removal
is required, Q1 adds a separate prerequisite.

## Context

anvil's governance record lets an operator prune retained evidence, on the
condition that the removal and a permanent prune receipt commit together
(ADR-116 §4). `generic-event@1` cannot express that. Its only removal is
single-row `forget`, a logical tombstone. A consumer-side sequence (append the
receipt, then forget row by row) leaves a crash window in which the permanent
receipt and the store disagree.

Current behaviour on `main` (`5973842`):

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

| Option                                    | What kindling does                                                     | Cost                                                                                        |
| ----------------------------------------- | ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| **A. Logical**                            | Tombstone as forget does.                                              | None beyond the base design. Residual bytes stay in the database file, the WAL and backups. |
| **B. Logical with a nonce**               | As A. anvil adds a nonce to every payload (conditions below).          | None in kindling. A documented consumer obligation. It does nothing about residual bytes.   |
| **C. Physical erasure of prune payloads** | Requires a separate storage and recovery design before prune can ship. | Must cover existing files, all writers, reader snapshots, crashes and restarts.             |

Option B requires a fresh high-entropy nonce per payload from a CSPRNG, stored
only in that payload. This does nothing for previous events or residual bytes.

**Why option C is blocked.** Setting `secure_delete=ON` for the prune and
then running `wal_checkpoint(TRUNCATE)` does not erase historical copies.
For example, insert distinct 1 KiB payloads with secure deletion off until a
B-tree split leaves a second copy in unused space. Turning secure deletion on
when tombstoning overwrites the current record. Truncating the WAL cannot
clear the earlier copy in the main file. A successful checkpoint therefore
cannot justify reporting physical removal.

An erasure design would have to reclaim historical free space, account for
legacy writers and imports, and document exactly which files and copies it
covers. It must survive busy checkpoints, crashes and concurrent prunes.
Finishing one cleanup must never clear a later obligation.
Prove this on migrated stores with prior page splits and overflow pages,
including a busy checkpoint while a reader holds the WAL open and a restart. Search both
files for distinctive removed payloads after closing the reader and reopening
the store. A negative byte search alone cannot prove erasure.

**Recommendation.** Ask anvil whether logical removal with option B meets
its retention policy, including how to treat older events. If it requires
physical erasure, keep the build blocked until option C has its own approved
and verified design. The API below makes no erasure claim. Removing digests
or keys would also change replay, import and the `generic-event@1` contract.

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
- After restoring a backup or switching between file copies, discard all
  saved guards and rebuild the projection from the beginning before pruning.
  As the [list design](./2026-12-17-generic-event-list-design.md#store-epoch)
  explains, a diverged copy can share the epoch and counter while hiding a
  hold behind the cursor. The consumer must invalidate outstanding prune plans
  when replacing a store, even if the cursor still validates.
- The filter must cover every schema that can change the decision. A caller
  may remove a resolved settings event from a guarded schema. If one batch
  changes a guarded schema (including through its receipt), the next batch must
  refresh the projection through `hasMore: false` and reassess eligibility
  before submitting a fresh guard. Reusing the stale cursor fails closed.
- The guard only detects changes in this store. The cursor is opaque to the
  client but unsigned. It cannot prove that a caller evaluated the projection
  or detect holds in another store. The ADR must establish how anvil represents
  and serialises every relevant hold and operation. Where a guard is required,
  the consumer must stop on missing, incomplete or corrupt decision inputs.
- An exact replay takes precedence over a now-stale guard. The guard controls
  a new write and does not change the identity of a committed prune.

### Q4. Receipts are permanent

**Recommendation: enforce it in the store, and check it explicitly in code.**

Three triggers protect each receipt and its linked tombstones.

```sql
-- Keep a receipt live and immutable once a tombstone names it.
CREATE TRIGGER IF NOT EXISTS generic_events_protect_receipt
BEFORE UPDATE ON generic_events
WHEN EXISTS (SELECT 1 FROM generic_events WHERE redacted_by = OLD.event_id)
BEGIN
  SELECT RAISE(ABORT, 'generic event is a prune receipt');
END;

-- The first live-to-tombstone transition can set the link. Freeze linked rows.
CREATE TRIGGER IF NOT EXISTS generic_events_redacted_by_once
BEFORE UPDATE ON generic_events
WHEN OLD.redacted_by IS NOT NULL
  OR (NEW.redacted_by IS NOT NULL AND
      (OLD.redacted_at IS NOT NULL OR NEW.redacted_at IS NULL OR NEW.payload IS NOT NULL))
BEGIN
  SELECT RAISE(ABORT, 'invalid prune link change');
END;

-- Losing even one member changes replay. Losing the last unprotects the receipt.
CREATE TRIGGER IF NOT EXISTS generic_events_protect_receipt_delete
BEFORE DELETE ON generic_events
WHEN OLD.redacted_by IS NOT NULL
  OR EXISTS (SELECT 1 FROM generic_events WHERE redacted_by = OLD.event_id)
BEGIN
  SELECT RAISE(ABORT, 'cannot delete a prune member or receipt');
END;
```

These triggers protect existing groups against supported writers. Creation
of a group, including validation of the final target and exact membership,
belongs to the transaction. Never use `REPLACE`, which can bypass delete
triggers when recursive triggers are off. Direct SQL outside the supported
writers is outside the guarantee.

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
proposal to retain `user_version` 6 requires explicit approval of this
exception before implementation: "a protect trigger may fail an older writer's tombstone, link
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
  ]
}
```

A replay in the same store rebuilds the entire success body byte-for-byte
from the immutable rows, using the same serialiser, field order and bytewise
key sort as the first answer. Only the HTTP status changes.

Rejected with `400 invalid_envelope {field}` before any store access:

- an empty `remove`, or more than `maxRemoveKeys` entries;
- a duplicate `(schemaName, key)` pair;
- the receipt's own key inside `remove`;
- a `guard` with an empty `schemaNames`, more than `maxSchemaNameFilters`, a
  duplicate or invalid name, or a missing or non-string cursor (Q3);
- the usual envelope, schema-name and key grammar errors.
  `WireError::from_json` learns the nested paths (`remove[i].key`,
  `receipt.*`, `guard.*`), or they would all report as `envelope`.

On a new write, a malformed guard cursor, one for another store, project or
filter, or one ahead of the store gives `400 cursor_invalid` with list's `details.reason` values.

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
request, built by `kindling-client`'s own serializer with distinct keys made from
`"` and `\`, fits. A body over the limit is a bare `413`, which carries no size
details.

### Transaction

Prepare the request before admission. Hold the project's keyed permit for
the barrier and one `durable_write`. Steps 3–10 share its write transaction.

1. **Before the lock:** validate, run the detector on the receipt and keep the
   result (as `PreparedGenericEvent` does), compute the receipt digest and
   refresh the free-space cache.
2. **Barrier:** prune always touches existing rows, so on a keyed-suspect
   project the barrier runs once. If the project is still suspect, the
   transaction rolls back with `unconfirmed_hit` (`commit_indeterminate`), as
   forget does (P-5).
3. **Receipt key:**
   - Present and live with matching scope and digest, and the tombstones whose `redacted_by` is
     its `event_id` exactly match the request's `remove` set: **replay**. Roll
     back and return 200, rebuilt from those rows.
   - Present otherwise: `409 key_conflict`, or `key_redacted` if the receipt
     key is a tombstone. A key a plain append already used lands here, because
     `remove` is never empty and no tombstone points at it.
   - Absent: continue.
4. **Detector:** on a receipt-key miss only, a detector hit from step 1 gives
   `422 secret_detected` and a rollback (P-9). A replay is never refused by a
   detector that changed between attempts.
5. **Guard (Q3):** if supplied, validate the cursor against this store and
   fail with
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
   of the change sequence. Require one affected row per pair or roll back.
9. **Quota:** add the receipt size to the remaining payload bytes after
   removal. Roll back with `507 quota_exceeded` if that would exceed quota.
10. **Insert and COMMIT:** insert the receipt after all its tombstones.
    An unfiltered follower sees them in that order, possibly across pages.
    A snapshot sees either the whole commit or none of it. Return 201.

**Re-check.** Follow `keyed.rs` within the remaining busy budget. Map
`Busy` to `503 store_busy` and `Full` to `507 low_disk`. On `BeforeCommit` or
`NotDurable`, check the receipt and all its links in one fresh read snapshot.
If the service is suspect or the read fails, return `commit_indeterminate`.
An absent receipt key gives `commit_failed`. For a present key use step 3, including
its conflict cases. A COMMIT error or panic goes through the existing suspect
handling and returns `commit_indeterminate` without claiming rollback.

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
after sending bytes, an ambiguous deadline, an invalid success body,
`commit_indeterminate` or an unknown 5xx. If no bytes were sent on the first
attempt, return `Unavailable`.
On that re-send, 200, 201, `key_conflict` and `key_redacted` are terminal.
Anything else, including `prune_precondition_failed` and `prune_guard_failed`,
is `Indeterminate`. A failed second attempt cannot rule out an earlier
commit, even on the same daemon. The table describes a single attempt.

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

A prune group consists of a live receipt and the complete, non-empty set of
tombstones pointing to its `eventId`. In a `"2.0"` bundle each member carries
`redactedBy`. The receipt carries `pruneMembers`, a sorted list of the group's
`(schemaName, key)` pairs derived from the links at export. This redundant
list lets an importer detect a missing member even in an empty destination.
Omit both fields for ordinary events. They are bundle metadata and do not
alter envelope digests.

**Export.** Read the group in one snapshot. Apply the existing `in_scope`
predicate to each row. If the filter selects some but not all of a group,
fail the export before emitting a bundle. Never pull out-of-scope data into
the result or silently omit matching rows. A full export includes every
group. `omit_generic_events` still excludes them all.

**Import.** Validate the whole bundle independent of row order. A failure
rejects the entire import, including unrelated entities. Preserve the existing
grammar, digest, scope, key and event ID checks.

1. Reject duplicate keys or IDs. Only a tombstone can carry `redactedBy`.
   Its target must be a live receipt in this bundle. Require 1–256 distinct
   member pairs per receipt, excluding its own key, exactly matching the
   reverse links. Reject dangling, self-referential, missing or extra links.
   Run these checks during dry run too.
2. Inside the import's `durable_write`, resolve **all** keys and IDs before
   writing. Map bundle IDs to destination IDs by matching key, scope and
   digest. Check incoming IDs for collisions with other keys. A receipt
   must remain live in the final state. Reject a tombstoned destination
   receipt even when normal import precedence would skip the live row.
3. For an existing receipt key, compare the complete stored set of linked
   pairs with the incoming set. Require equality, including when the stored
   set is empty (a plain append). Never promote a plain event to a receipt,
   extend a group or accept a subset. Reject any attempt to redact a receipt.
4. For every incoming member already tombstoned, require its stored link
   to equal the resolved receipt ID. A NULL link (ordinary forget) or a
   different target fails the import. An unchanged group is a no-op. Keep
   its local IDs, timestamps and links so earlier replies still replay.
5. For a new group, insert missing tombstones or redact matching live rows
   with their links, then insert the receipt. Check the final live target
   and exact reverse set before commit. No receipt can be left unprotected.
   For ordinary incoming rows keep the existing precedence, including
   preserving any destination tombstone and its link.

A restore into an empty store preserves the exported receipt data. A merge
into a populated store may retain local IDs and times. Replay identity is
local to a store and never changes for a prune already committed there.

## Mixed-version matrix

| Combination                                               | Result                                                                                                                              |
| --------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| New client → daemon without `generic-event-prune@1`       | Not advertised; the route is a bare 404, so `Unsupported`                                                                           |
| 0.5.x daemon, forget of a receipt on revision 12          | Trigger rollback: `FailedCommit { Storage }` or `Indeterminate`; nothing changes (fails closed)                                     |
| 0.5.x daemon, ordinary forget or append on revision 12    | Unaffected                                                                                                                          |
| 0.5.x export of a revision-12 store                       | Drops both group fields: its export names its columns. Importing that bundle elsewhere loses the links and the receipt's protection |
| 0.5.x import of a prune-bearing bundle                    | Drops both unknown fields, with the same loss. Import never un-tombstones, so nothing is resurrected                                |
| Pre-revision-12 binary after a downgrade, then re-upgrade | Row 12 stays recorded and the triggers stay in place                                                                                |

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

impl GenericEventPruneGuard {
    pub fn new(cursor: String, schema_names: Vec<String>) -> Self {
        Self { cursor, schema_names }
    }
}

pub struct GenericEventRemoved {
    pub receipt: GenericEventReceipt,
    pub redacted_at: i64,
}

#[non_exhaustive]
pub struct GenericEventPruneReceipt {
    pub receipt: GenericEventReceipt,
    pub removed: Vec<GenericEventRemoved>,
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

Provide a public constructor for the non-exhaustive response in
`kindling-types`. Use camelCase on the wire. `PruneEventsError` is exhaustive,
matching `AppendEventError`. Expose the method on
`kindling-client::Client` and `kindling-runtime`, with a matching
`generic_event_prune_support()`. `ForgetEventError` reports `key_protected`
through its existing `InvalidRequest { code }`.

## Test and validation plan

- **Store.** Compare fresh and migrated schemas under racing opens. Exercise
  the three triggers with 0.5-style writes. Try forgetting a receipt, unlinking
  or deleting a member (including the last one), modifying the receipt and
  forgetting an ordinary event. Check rollback and usage counters.
- **Transaction.** Replay with reordered keys, a stricter detector and a stale
  guard. Change one key and expect conflict. Report missing, redacted and
  protected keys together. Check low disk and quota after removals. Force
  failure after the first tombstone and before receipt insert.
- **Guard.** Race a new hold and a forgotten hold against a prune. Allow
  unrelated traffic. Split a batch that changes a guarded schema and require
  a fresh decision for the next batch. Test wrong project, filter and epoch.
  Restore a copy with a different hold at the same position and verify that
  the consumer rebuilds its projection and refuses the obsolete plan.
- **Recovery.** Pin each re-check outcome and run keyed-append crash windows
  W0–W3 with prune failpoints. Drop or corrupt the first success reply, then
  exercise every terminal and indeterminate second reply.
- **Ordering.** List tombstones followed by the receipt across a page break.
  Verify the same order after restoring a shuffled bundle to a fresh store.
- **Import and export.** Round-trip a complete group twice. Test remapped IDs,
  mismatched membership in diverged copies, a forgotten target, an ordinary
  append at the receipt key, missing members, NULL and conflicting links,
  and all members already forgotten. After rejection compare every table
  and replay the local prune. Test filters selecting none, all, just the
  receipt or just a member, and verify no unrelated content escapes.
- **Wire.** Pin request, response, error and capability bodies including
  `key_protected` on forget. Derive the limit with 256 distinct maximally
  escaped keys. Verify unpruned rows omit the optional fields.
- **Q1.** Reproduce the historical copy case before accepting any design
  for physical erasure. The logical API cannot report erasure completion.

Commands: as GEVX-001, plus the failpoint suite above.

## Delivery

After GEVX-001 ships and the amendment is recorded:

1. Migration 012, `schema/` (with the README exception), the Q4 triggers,
   `KNOWN_SCHEMA_REVISION`, `COLUMNS` and `from_row`, with store tests.
2. Service transaction, forget's `key_protected` check, route, capability,
   types, client and runtime methods, and bundle support for both group fields.
3. Docs (`docs/integrations.md`, `docs/data-model.md`, `docs/architecture.md`,
   `SECURITY.md` trust-boundary wording on removal), CHANGELOG and
   ENGINEERING-HISTORY.

## Open questions

1. Q1–Q4, answered in the ADR-116 amendment (downstream issue #8761).
2. Whether `maxRemoveKeys` 256 is right once Q1 is chosen. Under option C the
   durable write grows with the number of pages touched; the bench should
   measure p95 at 256 keys before the limit is fixed.
