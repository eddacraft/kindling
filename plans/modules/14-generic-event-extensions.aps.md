# Generic-Event Extensions

| ID   | Owner  | Status |
| ---- | ------ | ------ |
| GEVX | @aneki | Draft  |

**Last reviewed:** 2026-12-15.

## Purpose

Plan the post-0.5.0 feature entries that anvil requested on top of
`generic-event@1`: listing with a stable cursor, and an atomic prune with a
permanent receipt. The
[generic-event design](../specs/2026-11-18-generic-event-keyed-append-design.md)
names listing as follow-up work and lists batch operations as a 0.5.0
non-goal. Both items add a schema revision, routes, capability entries and
public Rust API, so both stay `Draft` until the maintainer records the
decisions named below.

## In Scope

- `generic-event-list@1`: `POST /v1/generic-events/list`, a store-local change
  sequence, Rust client and runtime methods.
- `generic-event-prune@1`: `POST /v1/generic-events/prune`, tombstones linked
  to their receipt, Rust client and runtime methods.
- One shared additive schema revision (the next after revision 9).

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
- [x] Both still unimplemented on `main` (`54b85c9`)
- [ ] Maintainer decisions recorded for GEVX-001 and GEVX-002
- [ ] Design spec written once decisions are recorded

## Work Items

### GEVX-001: List and paginate generic events (`generic-event-list@1`)

- **Issue:** [#295](https://github.com/eddacraft/kindling/issues/295)
- **Status:** Draft
- **Still applies:** `crates/kindling-server/src/generic_events.rs:28-34`
  routes only append, lookup and forget. The schema (revision 9,
  `schema/schema.sql:30-39`) has no change sequence.
- **Intent:** A consumer can rebuild and incrementally follow a complete view
  of a project's generic events, tombstones included, from the store alone.
- **Proposed design:** the
  [design comment of 2026-11-22](https://github.com/eddacraft/kindling/issues/295#issuecomment-7087773879),
  updated for the shipped schema:
  - A store-local `change_seq` maintained by triggers: an insert stamps the
    next value; a NULL-to-set `redacted_at` update re-stamps the row, so a
    forget moves to the end of the log. Triggers keep sequence numbers correct
    for a 0.5.x writer that does not know the column. It is not exported;
    imported rows get fresh numbers.
  - Revision 7 shipped in 0.5.0, so the column, counter, indexes and backfill
    (in `(committed_at, event_id)` order) land in the next additive revision
    with `minReader` unchanged.
  - `POST /v1/generic-events/list` takes optional `schemaNames`, a
    `[since, until)` `committedAt` range, an opaque versioned cursor, `limit`
    and `includePayload`. It returns `found` and `redacted` entries, a cursor
    that is always present and `hasMore`. A page also ends at a decoded
    payload byte budget, and holds at least one event when one is available.
  - Durability follows lookup: the barrier runs once for a non-empty page on a
    keyed-suspect project; otherwise `500 list_failed`.
  - Capability entry `generic-event-list@1` with limits `maxPageEvents` 1000,
    `defaultPageEvents` 100, `maxPagePayloadBytes` 4 MiB and
    `maxSchemaNameFilters` 32.
  - Exhaustive `ListEventsError` (`Unsupported`, `Unavailable`,
    `InvalidRequest`, `FailedList`); the client never retries a list.
  - Delivered in two slices: (1) migration and store query; (2) route, client,
    runtime, capability, docs, CHANGELOG and ENGINEERING-HISTORY.
- **Rejected alternatives:** a `(committedAt, eventId)` keyset cursor. The
  prototype showed it skips rows committed in the same millisecond, rows after
  a wall-clock step backwards, and every forget behind the cursor.
- **Decision needed (maintainer):**
  1. Approve `change_seq` in place of time ordering (recommended: yes; it is
     the only ordering that lets a projection follow forgets).
  2. Range: half-open `[since, until)` to match `/v1/observations/list`
     (recommended) or the closed range in the request.
  3. Digest mismatch on a payload page: fail the whole page as lookup and
     import do (recommended), or flag the entry and continue.
  4. Limits: accept 1000 events, 4 MiB payload and 32 filters (recommended),
     or set others.
- **Expected Outcome:** A full traversal returns each key once at the position
  of its latest change, including during concurrent appends and forgets. A
  forget behind the cursor appears on the next page. Pages respect both limits.
  A 0.5.x writer on the new revision still produces correct sequence numbers.
- **Validation:** `cargo test -p kindling-store -p kindling-service -p kindling-server -p kindling-client -p kindling-runtime`;
  `cargo test -p kindling-store -p kindling-server --features test-failpoints`;
  `cargo test -p kindling-types --features ts-rs`;
  `scripts/sync-vendored-schema.sh && git diff --exit-code`;
  `python3 scripts/check-release-docs.py`
- **Files:** `schema/`, `crates/kindling-store/src/generic.rs`,
  `crates/kindling-service/src/keyed.rs`,
  `crates/kindling-server/src/generic_events.rs`,
  `crates/kindling-types/src/generic_event.rs`,
  `crates/kindling-client/src/generic_event.rs`,
  `crates/kindling-runtime/src/lib.rs`, `docs/integrations.md`
- **Confidence:** medium

### GEVX-002: Prune generic events and append a receipt atomically (`generic-event-prune@1`)

- **Issue:** [#296](https://github.com/eddacraft/kindling/issues/296)
- **Status:** Draft
- **Still applies:** the only removal is single-row forget
  (`/v1/generic-events/forget`, `generic_events.rs:32`). There is no
  multi-row operation and no `redacted_by` column. anvil has blocked prune
  (anvil ADR-116 §4) until this exists.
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
    replay check, live-row preconditions (`409 prune_precondition_failed`
    listing `notFound` and `redacted`), detector on the receipt, tombstones,
    quota measured after removal, then the insert. It returns 201, or 200 on
    an exact replay.
  - Failure, crash-window and retry rules are those of keyed append.
  - Optional `redactedBy` on lookup, forget and list answers and on bundle
    `"2.0"` tombstones; import precedence is unchanged.
  - Capability entry `generic-event-prune@1` (requires `generic-event@1`) with
    `maxRemoveKeys` 256. Exhaustive `PruneEventsError`.
- **Rejected alternatives:**
  - True delete: frees the key, so a later append could reuse it, and an
    import of an earlier bundle could bring the row back.
  - A general multi-operation batch, or folding this into
    `generic-event@2`: a much larger contract with only this consumer.
  - Consumer-side append-then-forget: leaves a crash window between a
    permanent receipt and the store.
- **Decision needed (maintainer):**
  1. Approve tombstone semantics and a separate `generic-event-prune@1`
     feature (recommended).
  2. Is logical removal enough, or must the bytes leave the disk (WAL, free
     pages)? If anvil ADR-116 needs physical erasure, that follow-up becomes a
     dependency. Recommended: ship logical removal and confirm with anvil.
  3. Ship `redacted_by` in the same schema revision as GEVX-001's
     `change_seq` (recommended: one revision, one migration).
  4. `maxRemoveKeys` 256 (recommended) or another value.
- **Expected Outcome:** A prune naming any missing or already-removed key
  changes nothing and reports every failing key. A valid prune tombstones each
  row and appends the receipt in one commit. Under GEVX-001 the tombstones
  appear before the receipt in the same snapshot. Retrying the identical
  request (keys in any order) replays byte-identically, while the same receipt
  with a different set is a `key_conflict`.
- **Validation:** as GEVX-001, plus the keyed-append crash suite with the
  prune failpoints (`cargo test -p kindling-store -p kindling-server --features test-failpoints`)
- **Dependencies:** GEVX-001 (shared schema revision and change sequence)
- **Files:** as GEVX-001, plus `crates/kindling-service/src/export.rs`
- **Confidence:** medium
