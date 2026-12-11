# Downstream Integration Surface (kindling)

| ID     | Owner  | Status      |
| ------ | ------ | ----------- |
| KINTEG | @aneki | In Progress |

**Last reviewed:** 2026-12-11.

## Purpose

Maintain the mechanism contract consumed by anvil and other integrations.
Thirteen delivered items are in the [archive](../archive/modules/06-downstream-integration-surface.aps.md)
and [completed index](../completed.aps.md). KINTEG-007, KINTEG-015a..d and
KINTEG-016 are merged and await release inclusion. KINTEG-015e owns the
remaining 0.5.0 release prep
([design](../specs/2026-11-18-generic-event-keyed-append-design.md)).

## Current contract

- The client spool, daemon dedup, filtered enumeration, handshake and kind registry,
  observability, redaction evidence, TCP authentication, atomic capsule close,
  daemon/db routing checks and scoped-read indexes ship through v0.4.1.
- `kindling-runtime` is published on crates.io starting at 0.3.0, including
  0.4.0 and 0.4.1. It composes the server and client; it is not a replacement
  for the shared daemon contract. There is no `kindling-spool` crate.
- Keep governance policy in anvil. No remote, multi-tenant, subscription or
  server-side aggregation contract is added here.
- KINTEG-003's claim of completeness under arbitrary concurrent inserts needs
  correction via [GH-186](https://github.com/eddacraft/kindling/issues/186).
  Archiving its delivered API does not close that defect.
- Dependencies on the Rust implementation and KINTEG-001/004 are delivered;
  PORT's separate platform/lifecycle closeout does not block work on those APIs.

## Ready Checklist

- [x] Delivered dependencies reconciled against publication
- [x] Open fixture acceptance and next-minor scope distinguished
- [x] KINTEG-015 design and release scope approved before implementation
      ([#282](https://github.com/eddacraft/kindling/pull/282), merged 2026-11-19)

## Work Items

### KINTEG-007: Publish adapter fixtures (+ export compatibility doc if missing)

- **Intent:** Give adapter authors public hook-payload fixtures to test against
  so they stop copying doc examples. Import/export itself is **confirmed
  mostly-done by anvil** (2026-06-22) — no functional work requested there.
- **Expected Outcome:** (a) A published set of hook-payload fixtures (Claude Code
  / OpenCode / PocketFlow) that downstream adapters can test against. (b) Only if
  missing: a written export-bundle compatibility guarantee. (Today `data-model.md`
  notes "export bundles include version for forward compatibility" but states no
  explicit stability promise — so this is a small docs task, not a no-op.)
- **Validation:** A consumer test that loads the published fixtures and
  round-trips them; doc lint that the compatibility note is reachable.
- **Delivered dependencies:** KINTEG-004 (Complete; [archive](../archive/modules/06-downstream-integration-surface.aps.md)); its kind registry anchors fixture validity.
- **Status:** Merged — [#502](https://github.com/eddacraft/kindling/pull/502)
  (`3821d41`, 2026-12-10); not yet released.
- **Reconciliation (2026-12-11):** PR #502 completes the OpenCode and
  PocketFlow scope left open by PR #135. The published fixture families and
  consumer round-trips are on `main`; all PR checks passed and independent
  verification was pass-with-advisories. Keep active until 0.5.0 release inclusion.
- **Earlier reconciliation (2026-11-13):** PR #135's Claude Code fixtures and compatibility documentation ship in v0.4.0/v0.4.1. fixtures/hook-payloads contains only claude-code.json; the expected OpenCode/PocketFlow fixture families and their consumer round-trips are not delivered. Keep the full item active rather than silently narrow its outcome.
- **Historical status:** Merged — PR #135 (`feat/publish-adapter-fixtures`, merged
  2026-07-12). Versioned Claude Code hook fixtures now ship from the repository
  and the `@eddacraft/kindling` package, with deterministic sync and consumer
  round-trip tests; `docs/data-model.md` defines the export-bundle compatibility
  contract.
- **Notes:** The fixture set is derived from
  `crates/kindling/tests/fixtures/capture-cases.json`; `check:fixtures` gates drift
  between the internal source, repository fixture, and package copy.

### KINTEG-015: Publish `generic-event@1` and a keyed direct-retained append in the next minor

- **Intent:** Downstream Rust consumers can store an opaque, versioned event
  under a key and hold a receipt proving it is durably retained, without kindling
  learning their policy.
- **Design:** [Generic events and keyed durable append](../specs/2026-11-18-generic-event-keyed-append-design.md)
  (council plan-9ad9b830, revised after the Phase 4 review). The spec is
  authoritative for numbers, codes and mechanisms. Its
  [Amendments](../specs/2026-11-18-generic-event-keyed-append-design.md#amendments-to-the-original-kinteg-015-wording)
  section changes this item's original wording.
- **Expected Outcome:** Final 0.5.0 ships through `kindling-runtime`,
  `kindling-client` and v1 endpoints, behind one capability feature:
  - A consumer can append an opaque, versioned event under a key. It gets a
    receipt only once the row is durable. An identical retry returns the same
    receipt and never creates a second row. Different content under the key, or
    any append to a forgotten key, is a conflict
    ([Wire contract](../specs/2026-11-18-generic-event-keyed-append-design.md#wire-contract-t2),
    [Durability](../specs/2026-11-18-generic-event-keyed-append-design.md#durability-concurrency-and-failure-handling-t3)).
  - After a restart, the consumer can look up the exact row and its receipt. It
    can also forget the row while the key stays reserved
    ([Forget](../specs/2026-11-18-generic-event-keyed-append-design.md#forget)).
  - Every failure is one of the spec's closed outcomes. A failure never returns
    a receipt and never writes to the spool
    ([Error codes](../specs/2026-11-18-generic-event-keyed-append-design.md#error-codes-and-invariants),
    [Recovery](../specs/2026-11-18-generic-event-keyed-append-design.md#recovery-flow)).
  - A consumer can tell before writing whether the attached daemon supports the
    contract, and 0.4.x answers "unsupported"
    ([Capability](../specs/2026-11-18-generic-event-keyed-append-design.md#capability-and-versioning)).
  - 0.4.x binaries keep working against 0.5 databases and daemons. Ordinary
    append, replay, masking and redaction are unchanged
    ([Mixed-version matrix](../specs/2026-11-18-generic-event-keyed-append-design.md#mixed-version-matrix-t1)).
- **Delivery:** Five sequential PRs (015a to 015e) ship together as one 0.5.0
  release behind one capability. Nothing is advertised until 015d merges.
  - No release is cut from `main` between the 015a and 015d merges. Any 0.4.x
    patch comes from `release/0.4`.
  - Each sub-item adds its own `Unreleased` CHANGELOG and ENGINEERING-HISTORY
    entries.
  - See [Delivery and release](../specs/2026-11-18-generic-event-keyed-append-design.md#delivery-and-release).
- **Validation:** Every sub-item's validation passes. The last check is 015e's
  packaged check and post-publish install, which reproduce anvil's fixture:
  commit one keyed event, restart, and look up the exact row with the project id
  asserted
  ([Test plan](../specs/2026-11-18-generic-event-keyed-append-design.md#test-and-validation-plan)).
- **Performance contract:** Inherits the KINTEG-013/014 budgets unchanged. The
  keyed-durable gate, the gating platform, the action if the gate fails and the
  APFS reporting are defined in
  [Performance](../specs/2026-11-18-generic-event-keyed-append-design.md#performance-contract-and-bench-t3-g-2).
- **Out of scope:** The spec's
  [non-goals](../specs/2026-11-18-generic-event-keyed-append-design.md#goals-and-non-goals):
  anvil schemas, kinds or policy; unkeyed events, listing, pagination and batch;
  a TypeScript client method, a CLI verb or an embedded-service API; a detector
  allow-list; physical erasure; retention or prune changes; cloud or sync.
- **Requested by:** anvil KFIT-005 (`eddacraft/anvil-001`,
  `plans/modules/kindling-product-fit.aps.md`). Its Track B (KFIT-007, -009,
  -010, -011, -013) waits on this release. anvil validates the release with a
  cross-repository fixture that commits one keyed opaque event, restarts the
  runtime and retrieves the exact row. anvil answered the spec's open
  questions 1–2 on 2026-11-19 (both resolved).
- **Dependencies:** None upstream. Design approval is recorded in the Ready
  Checklist (#282). This item is not coupled to C14.
- **Repositories:** `eddacraft/kindling`
- **Confidence:** medium. The main risk is macOS full-fsync cost; anvil has
  confirmed the per-project key domain and the settings surface is resolved
  (open questions 1 and 4).
- **Status:** Draft

### KINTEG-015a: Generic-event types, detector profile and schema revision 7

- **Intent:** The `generic-event@1` contract exists as shared types, published
  fixtures and an additive schema revision. There is no new reachable behaviour
  yet.
- **Expected Outcome:**
  - The wire shapes and detail enums in
    [Rust API](../specs/2026-11-18-generic-event-keyed-append-design.md#rust-api)
    exist in `kindling-types`. Their TypeScript bindings follow the spec's type
    mapping.
  - The rules in
    [GenericEventDetector v1](../specs/2026-11-18-generic-event-keyed-append-design.md#genericeventdetector-v1-rules)
    and their fixture file are published. Observation masking output is
    unchanged.
  - Fresh and migrated stores carry the revision described in
    [Storage](../specs/2026-11-18-generic-event-keyed-append-design.md#storage-and-schema-compatibility-t1),
    and a 0.4.1 binary still opens them.
  - The Rust and TS clients accept any daemon within the spec's wire range.
    `/v1/health` and `kindling status` report the wire and revision stamps.
  - The server digest reproduces the golden vectors in
    [Digest framing](../specs/2026-11-18-generic-event-keyed-append-design.md#digest-framing).
  - `Unreleased` records describe the schema-contract change.
- **Validation:** All of the following pass:
  - `cargo test -p kindling-types --features ts-rs`, with no bindings drift.
  - `cargo test -p kindling-store`: migration idempotence, the rewritten pin
    tests, the no-coupling golden test, the frozen 0.4.1 open check, and each
    open-rule row.
  - `cargo test -p kindling-service`: the detector fixtures, the equality check
    between the fixture and the spec block, masking parity, and the digest
    vectors.
  - `cargo test -p kindling-client`: the wire range and the parse trap.
  - `pnpm --filter @eddacraft/kindling test`
  - `scripts/sync-vendored-schema.sh && git diff --exit-code`
  - `cargo clippy --all-targets --all-features -- -D warnings`
  - `python3 scripts/check-release-docs.py`
- **Dependencies:** KINTEG-015 design approval (Ready Checklist, #282); the
  spec's open questions 1–2, resolved by anvil on 2026-11-19
- **Repositories:** `eddacraft/kindling`
- **Confidence:** high
- **Status:** Merged — [#297](https://github.com/eddacraft/kindling/pull/297)
  (`ebf8b55`, 2026-11-20); not yet released. The release freeze up to the
  015d merge is in effect.

### KINTEG-015b: Keyed durable write path, durability barrier, forget tombstone and export/import

- **Intent:** The service durably reserves, replays, rejects and tombstones
  keyed generic events. It never vouches for a row whose durability it has not
  confirmed, and it exports and imports these events losslessly.
- **Expected Outcome:**
  - Every generic-event write is fully synced. Ordinary connection settings are
    left as they were, as described in
    [Durable write](../specs/2026-11-18-generic-event-keyed-append-design.md#durable-write).
  - After any open, reopen, commit-step error or panic, no existing row is
    receipted, found or forgotten until its durability is confirmed, as
    described in
    [Durability barrier and keyed-suspect state](../specs/2026-11-18-generic-event-keyed-append-design.md#durability-barrier-and-keyed-suspect-state).
  - Keyed append, forget and their failures follow
    [Sequences and server errors](../specs/2026-11-18-generic-event-keyed-append-design.md#sequences-and-server-errors).
    An existing key always wins. Only the failures the spec marks as definite
    report "not committed".
  - Lookup returns a row only when its recomputed digest matches.
  - The optional quota and the low-disk floor reject new rows but never a
    replay. The quota and floor are set through `RuntimeConfig` only, and the
    floor's default and probe follow the spec (open questions 3–5, resolved).
  - Bundles and imports follow
    [Export bundles](../specs/2026-11-18-generic-event-keyed-append-design.md#export-bundles)
    and [Import](../specs/2026-11-18-generic-event-keyed-append-design.md#import).
    Bundles without generic events, and their import, behave exactly as in 0.4.
  - Ordinary observation behaviour is unchanged.
  - `Unreleased` records are updated.
- **Validation:** `cargo test -p kindling-store` and
  `cargo test -p kindling-service` pass, covering:
  - the pragma-state test (success, error and panic);
  - the barrier test: reopen a DB whose WAL holds an unsynced commit frame and
    assert the barrier runs before any replay;
  - commit-error and panic tests: never a receipt, the project becomes suspect,
    and the mutex is not poisoned;
  - the keyed outcome matrix;
  - a tampered row returning `digest_mismatch`;
  - a read-only open returning `notFound`;
  - the generic path never calling the hook-filter heuristic;
  - export byte-identity, and import all-or-nothing behaviour and precedence.

  `cargo clippy --all-targets --all-features -- -D warnings` and
  `python3 scripts/check-release-docs.py` also pass.

- **Dependencies:** KINTEG-015a (merged, #297)
- **Repositories:** `eddacraft/kindling`
- **Confidence:** medium
- **Status:** Merged — [#326](https://github.com/eddacraft/kindling/pull/326)
  (`8bc77b5`, 2026-12-01), pending the v0.5.0 release.

### KINTEG-015c: Daemon append and lookup routes, concurrency and client recovery

- **Intent:** A daemon-backed client can append and look up keyed generic events
  with typed outcomes, bounded waits and one safe recovery attempt. The keyed
  path does not stall the daemon beyond the stated bound.
- **Expected Outcome:**
  - The append and lookup routes answer with the codes, statuses and details in
    [Error codes and invariants](../specs/2026-11-18-generic-event-keyed-append-design.md#error-codes-and-invariants).
    Existing endpoints are unchanged.
  - Keyed work never runs on the async workers. An ordinary request waits no
    longer than the bound in
    [Concurrency and shutdown](../specs/2026-11-18-generic-event-keyed-append-design.md#concurrency-and-shutdown),
    and a poisoned lock never takes the daemon down.
  - The capability entry is built, but advertised only under the test-only
    feature named in
    [Capability](../specs/2026-11-18-generic-event-keyed-append-design.md#capability-and-versioning).
  - `kindling-client` exposes the append and lookup methods and the per-call
    options in
    [Rust API](../specs/2026-11-18-generic-event-keyed-append-design.md#rust-api).
    It resolves ambiguous outcomes exactly as in
    [Recovery flow](../specs/2026-11-18-generic-event-keyed-append-design.md#recovery-flow).
  - Keyed counters and logs exist, and they never contain payload bytes.
  - `Unreleased` records are updated.
- **Validation:**
  - `cargo test -p kindling-server`: every code, status and `details` shape; a
    413 with and without a body; the capability golden shape; tolerance of
    unknown features. With more concurrent ordinary appends than workers during
    an injected slow keyed commit, `/v1/health` still responds. When a client
    deadline fires mid-fsync, the ordinary wait stays within one keyed
    transaction. With several keyed requests queued, an ordinary append still
    waits for at most one keyed transaction.
  - `cargo test -p kindling-client`: the recovery matrix (404, 413, 401, 503,
    507 or 500 on the recovery attempt returns `Indeterminate`); the send
    boundary; the negative tests (no receipt, spool untouched).
  - `cargo test -p eddacraft-kindling`
  - `cargo clippy --all-targets --all-features -- -D warnings`
  - `python3 scripts/check-release-docs.py`
- **Dependencies:** KINTEG-015b (merged, #326)
- **Repositories:** `eddacraft/kindling`
- **Confidence:** medium
- **Status:** Merged — [#432](https://github.com/eddacraft/kindling/pull/432) (`5896683`)
- **Note:** Build capability responses from the current schema revision (9 on
  `main`). See [ISS-006](../issues.md#iss-006-spec-examples-pin-schema-revision-7).

### KINTEG-015d: Forget route, runtime facade, advertising and crash tests

- **Intent:** A `kindling-runtime` consumer can append, look up and forget keyed
  generic events against an advertised capability, with crash behaviour proven
  in CI.
- **Expected Outcome:**
  - Forget is reachable through the daemon, the client and the runtime, with the
    spec's closed outcomes (gate G-3).
  - The runtime exposes the methods, the feature check and the project id listed
    in
    [Rust API](../specs/2026-11-18-generic-event-keyed-append-design.md#rust-api).
    It reports when its settings were not applied to an attached daemon. It
    never falls back to the spool, and its shutdown waits for in-flight keyed
    work.
  - The daemon advertises `generic-event@1`.
  - Failpoint crash tests run in CI, including on a new macOS job, and a new
    nightly crash workflow exists, scoped as in the spec (open question 6,
    resolved).
  - `Unreleased` records are updated.
- **Validation:**
  - `cargo test -p kindling-runtime --all-features`: feature checks;
    `Unsupported` against a 0.4-like daemon; `settings_applied`; `project_id()`
    matching the receipt; a lookup under a different root returning `notFound`;
    shutdown waiting for in-flight work; the negative tests.
  - `cargo clippy -p kindling-runtime --all-features -- -D warnings`
  - `cargo test -p kindling-store -p kindling-server --features test-failpoints`
    (the crash suite) on Linux and macOS, and its `failpoints` test target over
    TCP on Windows. Each crash test asserts that the daemon process died at the
    named failpoint. The nightly Linux crash workflow exists and runs against a
    release `kindling` binary
    ([Test plan](../specs/2026-11-18-generic-event-keyed-append-design.md#test-and-validation-plan)).
  - The forget tests in `cargo test -p kindling-server` and
    `cargo test -p kindling-client`.
  - `python3 scripts/check-release-docs.py`
- **Dependencies:** KINTEG-015c (merged, #432). The runtime's re-check after a
  reconnect is KINTEG-016, which follows slice 2b (see
  [ISS-007](../issues.md#iss-007-no-reconnect-signal-for-the-runtime-re-check))
- **Repositories:** `eddacraft/kindling`
- **Confidence:** medium
- **Status:** Merged — slice 1 [#450](https://github.com/eddacraft/kindling/pull/450),
  2a [#459](https://github.com/eddacraft/kindling/pull/459),
  2b [#466](https://github.com/eddacraft/kindling/pull/466),
  3 [#465](https://github.com/eddacraft/kindling/pull/465),
  4 [#470](https://github.com/eddacraft/kindling/pull/470) (`d519c18`)

### KINTEG-016: Daemon instance signal for the runtime's re-check after reconnect

- **Intent:** `kindling-runtime` can tell that a different daemon process now
  answers, so it re-checks `generic-event@1` support and `settings_applied`
  after a reconnect, as the spec requires.
- **Problem:** The spec says the runtime "checks before the first write and
  after any reconnect"
  ([Rust API](../specs/2026-11-18-generic-event-keyed-append-design.md#rust-api)).
  The client opens one connection per request with no pooling
  (`crates/kindling-client/src/transport.rs:3`), so it has no reconnect event.
  It knows only when its own spawner fires. It cannot see a daemon that was
  replaced from outside, for example when the runtime's daemon idles out and a
  hook or `kindling serve` starts another. Health carries nothing unique to the
  daemon process: `Capability` has version, schema stamps, storage path, kinds
  and features (`crates/kindling-types/src/capability.rs:48`).
- **Why it matters:** Correctness of a write does not depend on it. A 0.4
  daemon answers the keyed routes with a bare 404 (`Unsupported`), and any 0.5
  daemon applies its own quota and floor, so a receipt is always real. Since
  KINTEG-015d slice 2b, `generic_event_support()` asks the daemon on every call
  and a cached limit never rejects a write on its own. What can still go wrong
  without a signal: the write path keeps using limits learned from a daemon
  that has gone, and the own-daemon ground of `settings_applied` is not tied to
  the daemon that answered (one daemon's answer can be paired with a separate
  check on another).
- **Options:**
  1. **Client-only spawn counter.** `Client` counts the times its spawner
     fired. No wire change, but it misses a daemon replaced from outside.
  2. **Daemon instance id (chosen).** Each serve call mints a random id, and
     every response carries it in an additive `X-Kindling-Instance` header.
     The runtime re-checks support when the observed identity changes. (As
     first proposed it also put `instanceId` in health and on `Capability`,
     had the client record "the last id it saw", and read a missing header as
     a 0.4 daemon; the Decision and design below replace all three.)
  3. **Health call before every keyed write.** No new surface, but it adds a
     round trip to every write, and it still races a replacement between the
     check and the write.
- **Residual:** Any option leaves a window in which the daemon is replaced
  between the check and the write. Because writes stay correct (see above), the
  runtime reports the change on its next support check instead of blocking.
  The runtime never checks between a write's two attempts; recovery's outcomes
  are unchanged.
- **Decision (maintainer, #451 review, 2026-12-07):** option 2, without the
  `Capability` change. The `X-Kindling-Instance` response header is the only
  signal; `Capability` gets no `instanceId` field, so there is no Rust API break
  and daemon identity stays separate from capabilities. Constraints:
  - One id per daemon lifetime, not per OS process: an embedded daemon can
    restart inside the same process.
  - Detection is by the first response from a replacement daemon. A change
    cannot be guaranteed to be detected before that first write.
  - Concurrency: a delayed response from an old daemon must not overwrite newer
    capability state. Capability results are tied to the daemon that answered.
    When observations conflict, invalidate and revalidate; never infer order
    from opaque ids.
  - A missing header means unknown identity, not necessarily a 0.4 daemon.
  - Identity is not settings proof: knowing which daemon answered does not show
    the requested settings were applied.
  - Cached capabilities must not prevent discovery: revalidate before rejecting
    an operation only because of a cached unsupported answer or a restrictive
    cached limit.
  - No extra round trips in steady state: the header is passive lifecycle
    detection.
  - No extra write replay because the identity changed: the existing bounded
    recovery protocol and receipt guarantees stay as they are.
  - Daemon identity, capabilities, configuration assurance and operation
    outcomes are distinct concerns; none is inferred from another alone.
  - Stays in 0.5.0 scope, without growing into broader daemon lifecycle
    management.
- **Design:** council plan-56f99c9d (PASS), recorded in the spec's
  [Rust API](../specs/2026-11-18-generic-event-keyed-append-design.md#rust-api)
  "Daemon instance" bullet: an id per serve call, the header on every response
  from the outermost layer, a generation-counting tracker shared by client
  clones (a missing header always counts as a change), support answers tied to
  the response that carried them, cached limits valid only for their
  generation, and the own-daemon ground of `settings_applied` tied to the
  answering instance. This removes the runtime's unattributed own-daemon check.
- **Expected Outcome:** `Client` exposes the observation and an observed
  support check; `ServeHandle` exposes the instance id; `Runtime` re-checks
  support before the next keyed operation after the identity changes, makes no
  extra call in steady state, and computes `settings_applied` from the
  answering instance. Recovery, replay and receipts are unchanged. Every
  runtime test asserts health and send counts and fails on the slice 2b code:
  tests that assert only results pass without this item, because `@1` limits
  are constants and support is already fetched on every call.
- **Validation:**
  - `cargo test -p kindling-server`: the header on every response class (200,
    400, 401 over TCP, the 404 fallback, 405, 413, the draining 503, 5xx); a new
    id per serve call, including two in one process; the id unrelated to the
    TCP secret; no `instanceId` in the health body; `ServeHandle::instance_id()`
    `None` before ready and `Some` after.
  - `cargo test -p kindling-client`: the generation is unchanged across
    same-id responses and rises on a new id and on every missing header; clones
    share one tracker; no record on a transport failure without a response; a
    record from the status-only fallback and from a failed body read; the
    bounded parse; the observed support check returns its own response's
    observation while a clone records concurrently; recovery sends exactly two
    requests across an identity change.
  - `cargo test -p kindling-runtime --all-features`: 50 writes to a stable
    daemon make no health call after the first; exactly one re-check after an
    in-process embedded restart and after an external 0.5 replacement with a
    different quota (`settings_applied` recomputed from the answering
    instance); a 0.4-like replacement gives a local `Unsupported` after one
    check and nothing is sent; a headerless daemon with the feature costs one
    check per write; a late old-daemon response leaves the cache invalid; an
    own-daemon answer is attributed by instance; no replay across an identity
    change.
  - `cargo test -p kindling-types --features ts-rs` with no bindings drift (no
    `Capability` change), `cargo clippy --all-targets --all-features -- -D
    warnings` and `python3 scripts/check-release-docs.py`.
- **Dependencies:** KINTEG-015d slice 2b (the runtime facade it changes). One
  PR after that merges, with no stacking.
- **Repositories:** `eddacraft/kindling`
- **Confidence:** medium. Option 2 adds a response header to the wire
  (CONTRIBUTING "Discuss first"); the maintainer approved it in the #451 review.
- **Status:** Merged — [#472](https://github.com/eddacraft/kindling/pull/472) (`0bd732a`)

### KINTEG-015e: Release prep and 0.5.0 publication

- **Intent:** The published 0.5.0 crates deliver the contract as specified, and
  this is proven both before and after publishing.
- **Expected Outcome:**
  - The ext4 bench gate in
    [Performance](../specs/2026-11-18-generic-event-keyed-append-design.md#performance-contract-and-bench-t3-g-2)
    passes on the release commit. Its results, with the APFS report, are
    recorded in ENGINEERING-HISTORY. A gate failure blocks the release and
    returns the decision to the maintainer. The gate runs the
    `keyed-durable` group in `kindling-bench`.
  - Every document listed in
    [Documentation and release notes](../specs/2026-11-18-generic-event-keyed-append-design.md#documentation-and-release-notes)
    is current, including the macOS caveat and the upgrade note.
  - The pre-publish packaged check in
    [Delivery and release](../specs/2026-11-18-generic-event-keyed-append-design.md#delivery-and-release)
    passes before anything is published.
  - Final 0.5.0 is published, with no release candidate, and tagged. A clean
    install from crates.io repeats the anvil round-trip.
- **Reconciliation (2026-12-11):** The `keyed-durable` group (#474), docs sweep
  (#475) and report-only APFS evidence (#503) are on `main`. PR #496 carries
  the 0.5.0 version bump and ext4 gate evidence. Merge, the release-commit
  failpoint matrix, notes promotion, crates.io publication, the `v0.5.0` tag,
  GitHub Release and post-publish install remain.
- **Validation:**
  - `cargo run -p kindling-bench --release -- --profile standard --only-group keyed-durable`
    meets the gate on ext4.
  - `cargo package --workspace`
  - The scratch crate runs commit, restart and lookup against the packaged
    crates.
  - `cargo test -p kindling-store -p kindling-server --features test-failpoints`
    passes on ubuntu, macOS and Windows at the release commit, shown by a
    manually dispatched run whose head is the release commit.
  - `DRY_RUN=1 scripts/publish.sh`
  - `python3 scripts/check-release-docs.py`
  - Then `scripts/publish.sh`, followed by the post-publish scratch install.
- **Dependencies:** KINTEG-015d (merged); KINTEG-016 (merged, #472; in 0.5.0
  scope, per the #451 review)
- **Repositories:** `eddacraft/kindling`
- **Confidence:** medium
- **Status:** Ready
