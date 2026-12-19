# Generic-Event Extensions

| ID   | Owner  | Status  |
| ---- | ------ | ------- |
| GEVX | @aneki | Blocked |

**Last reviewed:** 2026-12-16.

## Purpose

Plan the post-0.5.0 feature entries that anvil requested on top of
`generic-event@1`: listing with a stable cursor, and an atomic prune with a
permanent receipt. The
[generic-event design](../specs/2026-11-18-generic-event-keyed-append-design.md)
names listing as follow-up work and lists batch operations as a 0.5.0
non-goal. Both items add a schema revision, routes, capability entries and
public Rust API. GEVX-001's design is approved but its build is gated, and
GEVX-002 is blocked on a downstream retention ADR amendment; both are
`Blocked`.

## In Scope

- `generic-event-list@1`: `POST /v1/generic-events/list`, a store-local change
  sequence, Rust client and runtime methods.
- `generic-event-prune@1`: `POST /v1/generic-events/prune`, tombstones linked
  to their receipt, Rust client and runtime methods.
- Schema revisions: 7-9 shipped in 0.5.0 and SUMM-001 took 10, so GEVX-001
  takes the next free revision. GEVX-002 ships in its own later revision, not
  shared with GEVX-001.

## Out of Scope

- Any change to the `generic-event@1` envelope, digest, key rules or error
  contract.
- Search, ranking or FTS over generic events.
- Physical erasure (`secure_delete` plus checkpoint); a separate follow-up.
- Thin TypeScript client methods; generic events stay Rust-only.
- Atomicity across project stores.

## Interfaces

**Depends on:** the shipped `generic-event@1` (KINTEG-015a..e, archived as
Complete in [completed.aps.md](../completed.aps.md)). Requested by anvil
KFIT-005/KFIT-010 (`eddacraft/anvil-001`).

**Exposes:** two capability feature entries in `GET /v1/health`, new
`kindling-types` request/response types, `list_generic_events` and
`prune_generic_events` on `kindling-client::Client` and the runtime.

## Ready Checklist

- [x] Requests and designs linked
- [x] Both still unimplemented on `main` (`407c019`)
- [x] GEVX-001 decisions recorded (operator, 2026-12-15, on #295)
- [ ] GEVX-002 decisions recorded (blocked on a downstream retention ADR amendment)
- [x] GEVX-001 design spec written
- [ ] GEVX-001 downstream build gate met

## Work Items

### GEVX-001: List and paginate generic events (`generic-event-list@1`)

- **Issue:** [#295](https://github.com/eddacraft/kindling/issues/295)
- **Status:** Blocked. Design APPROVED by the operator (2026-12-15, after a
  council design pass); the build is gated.
- **Gate:** anvil pins kindling 0.5.x and KFIT-007 or KFIT-010 leaves Draft.
  Until both hold, no build starts.
- **Approved decisions** ([#295](https://github.com/eddacraft/kindling/issues/295)):
  - Ordering: `change_seq` maintained by triggers (AFTER INSERT stamp;
    re-stamp when `redacted_at` goes NULL to non-NULL), backfilled in
    `(committed_at, event_id)` order, with a counter in `generic_event_usage`
    that `RAISE(ABORT)`s if its row is missing. `recursive_triggers` pinned OFF
    with a test.
  - Time range: half-open `[since, until)`, for one-off listing only. A
    follower must page by cursor, because forgets move `change_seq` but not
    `committed_at`.
  - A digest mismatch returns a per-entry `digestMismatch` state and paging
    continues, instead of failing the whole page.
  - Limits: 1000 events, 4 MiB and 32 filters per page.
  - The next free schema revision carries list alone. It is additive
    (`user_version` stays 6), written as a Rust migration in the `migrate_009`
    pattern, with a two-opener race test. (The operator note said 10; SUMM-001
    took 10 first, so this is the next free revision at build time.)
  - Cursor: carries a store epoch, the project id and a filter digest. An
    invalid cursor or one from another store returns `cursor_invalid`. Each
    page is read in one transaction.
  - Wording: "each change appears once; the final view converges".
- **Still applies:** `crates/kindling-server/src/generic_events.rs:28-34`
  routes only append, lookup and forget. The schema (revision 10,
  `schema/version.json`, `schema/schema.sql`) has no change sequence.
- **Intent:** A consumer can rebuild and incrementally follow a complete view
  of a project's generic events, tombstones included, from the store alone.
- **Proposed design:** the
  [design comment of 2026-11-22](https://github.com/eddacraft/kindling/issues/295#issuecomment-7087773879),
  updated for the shipped schema:
  - Triggers maintain one position per event in `generic_event_changes`,
    including for older writers. A first forget moves the event to the end.
    Imported rows get fresh positions. The sequence is never exported.
  - Revisions 7-9 shipped in 0.5.0 and SUMM-001 took 10. The side table,
    counter, epoch, index and backfill land in the next free additive
    revision with `minReader` unchanged.
  - `POST /v1/generic-events/list` takes optional `schemaNames`, a
    `[since, until)` `committedAt` range, an opaque versioned cursor, `limit`
    and `includePayload`. It returns `found`, `redacted` or `digestMismatch`
    entries, a cursor that is always present and `hasMore`. A page also ends
    at a decoded payload byte budget and holds at least one event when one
    is available.
  - Read on a pooled reader only. The same project's writer confirms each
    non-empty page and every cursor advance, even on an empty filtered page.
    If suspect, run the barrier once. Failed confirmation returns
    `500 list_failed` without a cursor.
  - Capability entry `generic-event-list@1` with limits `maxPageEvents` 1000,
    `defaultPageEvents` 100, `maxPagePayloadBytes` 4 MiB and
    `maxSchemaNameFilters` 32.
  - Exhaustive `ListEventsError` (`Unsupported`, `Unavailable`,
    `InvalidRequest`, `CursorInvalid`, `FailedList`). The client never retries.
  - Delivered in two slices. First the migration and store query, then the
    route, client, runtime, capability, docs, CHANGELOG and ENGINEERING-HISTORY.
- **Rejected alternatives:** a `(committedAt, eventId)` keyset cursor. The
  prototype showed it skips rows committed in the same millisecond, rows after
  a wall-clock step backwards, and every forget behind the cursor.
- **Design spec:**
  [2026-12-17-generic-event-list-design.md](../specs/2026-12-17-generic-event-list-design.md)
  writes up the approved decisions as a buildable contract: revision 11
  storage, store epoch, cursor, wire, errors, Rust API and tests. The
  maintainer decisions listed in earlier drafts were settled on 2026-12-15
  (above).
- **Expected Outcome:** In a forward traversal each visible change appears
  once and the final view converges. A forget before the first read yields
  only the tombstone. A forget behind the cursor appears on a later page.
  Pages respect both limits, and a corrupt
  row is reported as `digestMismatch` without stopping the traversal.
  A 0.5.x writer on the new revision still produces correct sequence numbers.
- **Validation:** `cargo test -p kindling-store -p kindling-service -p kindling-server -p kindling-client -p kindling-runtime`;
  `cargo test -p kindling-store -p kindling-server --features test-failpoints`;
  `cargo test -p kindling-types --features ts-rs`;
  `scripts/sync-vendored-schema.sh && git diff --exit-code`;
  `python3 scripts/check-release-docs.py`
- **Files:** `schema/`, `crates/kindling-store/src/generic.rs`,
  `crates/kindling-service/src/keyed.rs`,
  `crates/kindling-server/src/generic_events.rs`, `crates/kindling-server/src/state.rs`,
  `crates/kindling-types/src/generic_event.rs`,
  `crates/kindling-client/src/generic_event.rs`,
  `crates/kindling-runtime/src/lib.rs`, `docs/integrations.md`
- **Confidence:** medium

### GEVX-002: Prune generic events and append a receipt atomically (`generic-event-prune@1`)

- **Issue:** [#296](https://github.com/eddacraft/kindling/issues/296)
- **Status:** Blocked on a downstream retention ADR amendment (requested
  2026-12-15; tracked in downstream issue #8761, a private repository). The
  design is to be re-shaped once the amendment lands.
- **Still applies:** the only removal is single-row forget
  (`/v1/generic-events/forget`, `generic_events.rs:32`). There is no
  multi-row operation and no `redacted_by` column. anvil has blocked prune
  until this exists.
- **Intent:** A consumer removes a bounded set of generic events and appends a
  permanent receipt in one durable transaction: all of it commits or none of it
  does.
- **Proposed design:** the
  [design comment of 2026-11-23](https://github.com/eddacraft/kindling/issues/296#issuecomment-7088192834):
  - Removal is a tombstone, like forget: the payload becomes NULL, `redacted_at`
    is set and the key stays reserved. A nullable `redacted_by` column records
    the receipt's `event_id`. It lets a replay prove it is the same request and
    rebuild a byte-identical response.
  - `POST /v1/generic-events/prune` takes `remove` (1..=`maxRemoveKeys`
    distinct `schemaName`/key pairs, never the receipt's own key) and a
    `receipt` envelope. It runs one `durable_write` inside the project permit:
    check replay first, enforce the detector on a receipt miss, check the
    optional guard and live-row preconditions, check the disk floor, write
    tombstones, check quota and insert the receipt. Return 201 for a commit
    or 200 for exact replay. A failed precondition returns
    `409 prune_precondition_failed` listing `notFound`, `redacted` and `protected`.
  - Failure, crash-window and retry rules are those of keyed append.
  - Optional `redactedBy` on lookup, forget and list answers and on bundle
    `"2.0"` tombstones. The proposal adds `pruneMembers` to exported receipts
    and validates complete groups on import to preserve replay.
  - Capability entry `generic-event-prune@1` requires `generic-event@1` and
    `generic-event-list@1`, with `maxRemoveKeys` 256. Exhaustive `PruneEventsError`.
- **Rejected alternatives:**
  - True delete: frees the key, so a later append could reuse it, and an
    import of an earlier bundle could bring the row back.
  - A general multi-operation batch, or folding this into
    `generic-event@2`: a much larger contract with only this consumer.
  - Consumer-side append-then-forget: leaves a crash window between a
    permanent receipt and the store.
- **Design spec:**
  [2026-12-17-generic-event-prune-design.md](../specs/2026-12-17-generic-event-prune-design.md)
  (Proposed) covers the transaction, wire, storage and recovery contract
  with the council amendments of 2026-12-15: own revision, own body limit,
  forget's `unconfirmed_hit` rule, receipts protected in the store, and a
  guard inside the transaction. It turns the four ADR-116 questions into named
  options with recommendations.
- **Decision needed (after the ADR-116 amendment):** pick one option each for
  Q1 removal (logical with a consumer nonce if acceptable, otherwise blocked
  on a separate erasure design), Q2 cross-store
  prune (recommended: one receipt per store), Q3 recheck (recommended: a
  filtered list-cursor guard) and Q4 receipt protection (recommended: a store
  trigger).
- **Expected Outcome:** A prune naming any missing or already-removed key
  changes nothing and reports every failing key, including protected
  receipts. A valid prune tombstones each
  row and appends the receipt in one commit. Under GEVX-001 the tombstones
  appear before the receipt in the same snapshot. Retrying the identical
  request (keys in any order) replays byte-identically, while the same receipt
  with a different set is a `key_conflict`.
- **Validation:** as GEVX-001, plus the keyed-append crash suite with the
  prune failpoints (`cargo test -p kindling-store -p kindling-server --features test-failpoints`)
- **Dependencies:** GEVX-001 (change sequence). It ships in its own schema
  revision after GEVX-001's, not shared with it.
- **Files:** as GEVX-001, plus `crates/kindling-service/src/export.rs`
- **Confidence:** medium
