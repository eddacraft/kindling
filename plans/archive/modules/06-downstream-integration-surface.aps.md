# Downstream Integration Surface — Delivered Work

| ID     | Owner  | Status   |
| ------ | ------ | -------- |
| KINTEG | @aneki | Complete |

**Reconciled:** 2026-12-14.

## Purpose

Completed work is indexed in [completed.aps.md](../../completed.aps.md).
Release receipts and the full inventory are in the
[reconciliation report](../reconciliation/2026-11-13-aps-cleanup.md).
Original outcomes, validation commands, implementation notes and earlier status
receipts below are historical. Removed TypeScript packages and superseded crate
layouts are not current setup instructions. Completion records delivery at the
stated boundary; it does not close later defects or claim fresh native tests.

KINTEG-007, KINTEG-015a..e and KINTEG-016 are Complete in v0.5.0; their detail is below.
KINTEG-015e closed on 2026-12-14 with the post-publish crates.io round-trip
[receipt](../reviews/post-merge/kinteg-015e-post-publish-roundtrip.md), and the
module has no active items.
KINTEG-003 ships deterministic keyset pagination. Its old completeness-under-concurrent-inserts
claim was corrected by [GH-186](https://github.com/eddacraft/kindling/issues/186)
(closed by #304, in v0.5.0), which documents the cursor's snapshot semantics.
The runtime is published: crates.io carries kindling-runtime from 0.3.0 through 0.5.0.
Historical unpublished-runtime and next-publish notes below have been superseded.

## Contract at close (2026-12-14)

- The client spool, daemon dedup, filtered enumeration, handshake and kind
  registry, observability, redaction evidence, TCP authentication, atomic
  capsule close, daemon/db routing checks and scoped-read indexes ship through
  v0.5.0.
- `generic-event@1` ships in v0.5.0: keyed append, lookup and logical forget,
  capability advertisement, the `kindling-runtime` facade, daemon instance
  labelling, and export bundle `"2.0"`. The schema revision is 9
  (`MAX(schema_migrations.version)`); `PRAGMA user_version` stays at 6 so 0.4
  binaries can still open the database.
- `kindling-runtime` is published on crates.io from 0.3.0 through 0.5.0. It
  composes the server and client; it is not a replacement for the shared daemon
  contract. There is no `kindling-spool` crate.
- Keep governance policy in anvil. No remote, multi-tenant, subscription or
  server-side aggregation contract is added here.
- KINTEG-003's claim of completeness under arbitrary concurrent inserts was
  corrected by [GH-186](https://github.com/eddacraft/kindling/issues/186): #304
  (in v0.5.0) documents the list cursor's snapshot semantics instead.
- Adapter fixtures for Claude Code, OpenCode and PocketFlow ship in v0.5.0
  (`fixtures/hook-payloads/`, with matching package exports).
- PORT's separate platform and lifecycle closeout does not block work on these
  APIs.

## Work Items

### KINTEG-001: Publish kindling 0.2.0 (client + spool) to crates.io

- **Intent:** Unblock anvil's KDS module, which needs `kindling-client` >= the
  version that carries `SpooledClient`.
- **Expected Outcome:** All workspace crates published at 0.2.0 via
  `scripts/publish.sh`; `kindling-client` 0.2.0 resolvable on crates.io with the
  `spool` module present. README/CHANGELOG note that the spool ships inside the
  client (no standalone `kindling-spool` crate).
- **Validation:** `cargo publish --dry-run -p kindling-client` clean; post-publish
  `cargo add kindling-client@0.2.0 --features spool` resolves in a scratch crate.
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Published crates.io 0.3.0 (2026-06-25); implementation also included in published GitHub Release v0.4.0.
- **Historical status:** Done — published 2026-06-24 via `scripts/publish.sh` after
  `cargo login`. All seven workspace crates at 0.2.0 on crates.io; registry
  verification: `cargo add kindling-client@=0.2.0 --features spool` resolves from
  `registry+https://github.com/rust-lang/crates.io-index`; `docs.rs/kindling-client/0.2.0`
  documents `SpooledClient`.
- **Notes:** The durable-emit layer is `kindling-client::spool`, **opt-in behind the
  `spool` feature** (`features = ["spool"]`) — not on by default. 0.2.0 is the
  first crates.io release carrying `SpooledClient` (0.1.0 had `features: {}`).
  Prep landed in PR #118; publish-readiness tests in
  `crates/kindling/tests/publish_readiness.rs`.

### KINTEG-002: Daemon-side observation dedup (exactly-once-ish replay)

- **Intent:** Make spool replay after a crash idempotent so an observation
  committed before the spool was rewritten is not stored twice.
- **Expected Outcome:** The daemon ignores an append whose observation `id`
  already exists (insert-or-ignore / upsert-by-id at the store boundary),
  returning the existing row rather than erroring. Spool replay becomes
  exactly-once-ish; `spool.rs`'s "noted follow-up" is closed.
- **Validation:** Store-level test: appending the same id twice yields one row;
  client-level test: a replay of an already-delivered spool entry is a no-op.
- **Dependencies:** —
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Published crates.io 0.3.0 (2026-06-25); implementation also included in published GitHub Release v0.4.0.
- **Historical status:** Merged — PR #121 (`feat/kinteg-002-daemon-dedup`, merged 2026-06-24).
- **Notes:** Stable ids already exist (assigned in `SpooledClient` before spool).
  Contract decided: a **`deduplicated: bool`** marker (not silent) — `AppendOutcome`
  in `kindling-service`, `AppendResult` in `kindling-client`, top-level
  `deduplicated` on the `POST /v1/observations` response. Store `insert_observation`
  → `INSERT OR IGNORE` returning written?; on a duplicate the service returns the
  **existing stored row** (no re-mask, no mutation); `attach_observation_to_capsule`
  also made idempotent. Redaction interaction covered (forget-then-replay returns
  the redacted row). Pairs with KINTEG-006 observability.

### KINTEG-003: Structured read/query API over the daemon

- **Intent:** Let anvil move usage views off `usage.ndjson` onto a stable daemon
  read API, instead of FTS search or the in-process `list` command.
- **Expected Outcome:** A daemon endpoint (e.g. `GET /v1/observations`) that
  filters by kind, scope (repo/session/agent/user), and time range, returns
  provenance, and paginates deterministically. Exposed via `kindling-client`.
- **Validation:** Endpoint tests covering each filter dimension + pagination
  determinism; client method round-trips the filters.
- **Dependencies:** KINTEG-004 (shares the kind vocabulary)
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Published crates.io 0.3.0 (2026-06-25); implementation also included in published GitHub Release v0.4.0.
- **Historical status:** Merged — PR #128 (`feat/kinteg-003-list-api`, merged 2026-06-26).
  `POST /v1/observations/list` + `Client::list_observations` shipped; gates green
  (fmt/clippy/workspace tests + ts-rs & vendored-types drift checks). Released in
  0.3.0 (crates.io publish user-gated). Design accepted as D-009 (planning
  council, 2026-06-26).
  Spec: `plans/specs/2026-06-26-kindling-read-api-and-spool-cap-design.md`.
- **Notes:** This is FTS-independent retrieval (no BM25 query string). Reuse the
  existing `list` CLI semantics where possible but lift them to a daemon route
  with kind + time-range filters, which `list` lacks today. `taskId` is carried
  for provenance but is documented as not retrieval-filterable — keep that
  invariant unless anvil makes a concrete case.
- **Design (D-009):** `POST /v1/observations/list` (POST+JSON, matches every data
  route) with `{ scopeIds, kinds?, since?, until?, limit?, cursor?, includeRedacted? }`.
  Keyset cursor (opaque base64 `<ts>:<id>`) over the store's stable `(ts ASC, id ASC)`
  order — the only scheme complete under concurrent appends; **no offset**. Half-open
  `[since, until)` bounds (kills boundary double-count); `kinds` is a list (omitted =
  all); `limit` server-clamped to ≤1000; redacted excluded by default with a v1
  `includeRedacted` flag (so a `forget()` on a `command.invoked` row doesn't inflate
  anvil's `never_invoked`). Response `{ observations[], nextCursor? }` — **no
  totalCount**, absent `nextCursor` = complete. **No server-side aggregation**
  (anvil's view semantics stay in anvil — mechanism, not policy). **No schema bump**
  (read-only, no DDL; stays v5; `idx_obs_repo_ts` serves the repo-scoped scan; a
  dedicated ASC index + migration 006 is deferred until profiling proves a filesort;
  old daemon → 404). New `store::list_observations` (not an overload of
  `query_observations`), service method (no masking on reads), client
  `list_observations`, and `kindling-types` request/result types. Consumer contract
  (documented for anvil): `repo_id` must match append-time strings; the list is a
  daemon-store view only (anvil flushes its spool before listing); daemon-down reads
  return `Unavailable` with no fallback.

### KINTEG-009: Spool retention cap (size + age)

- **Intent:** Bound `SpooledClient`'s spool so retiring anvil's `usage.ndjson`
  sidecar onto the spool (anvil KDS-005) is not a retention regression. The sidecar
  trims to a rolling 7-day / 64 MiB window; the spool today has no cap and grows
  unbounded under a prolonged daemon outage.
- **Expected Outcome:** `SpoolConfig` gains `max_bytes: Option<u64>` and
  `max_age_ms: Option<i64>` (struct becomes `#[non_exhaustive]` + builder), both
  **defaulting to `None`/unbounded** (opt-in; anvil wires 64 MiB / 7d). `SpoolEntry`
  gains `spooled_at` (real age basis). Trim drops the **oldest contiguous prefix
  only** (age first, then bytes), **only inside the `flush()` lock** as part of the
  existing atomic `temp_sibling`+rename rewrite — preserving drain order and never
  dropping an un-drained entry ahead of a kept newer one. A lone entry larger than
  `max_bytes` is kept (high-water target, not a hard ceiling). `dropped_count` added
  to `SpoolStatus` so shed data is observable. Trim is documented as intentional
  bounded loss — distinct from flush's "never silently drop" — i.e. "respect
  at-least-once" means don't-reorder / don't-drop-newer-while-keeping-older, not
  infinite retention. Client bumps **0.2 → 0.3**.
- **Validation:** trim-by-bytes/age preserves order (oldest dropped); trim under
  outage then flush still drains the remainder; lone oversize entry retained; legacy
  entry without `spooled_at` is byte-trimmable but not age-trimmed; empty-spool trim
  is a no-op; `dropped_count` increments; property test — survivors are always a
  contiguous oldest-dropped suffix.
- **Dependencies:** — (touches only `kindling-client`; independent of KINTEG-002/008)
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Published crates.io 0.3.0 (2026-06-25); implementation also included in published GitHub Release v0.4.0.
- **Historical status:** Merged — PR #126 (`feat/kinteg-009-spool-retention`, merged 2026-06-26).
  `SpoolConfig` `max_bytes`/`max_age_ms` (default unbounded), `SpoolEntry.spooled_at`,
  oldest-prefix trim inside `flush()` lock, `SpoolStatus::dropped_count`; 13 spool
  tests green. Design: D-009 / `plans/specs/2026-06-26-kindling-read-api-and-spool-cap-design.md`
  (landed PR #125). **Publish:** next `kindling-client` release must be **≥ 0.3.0**
  (`SpoolConfig` field addition; user-gated `scripts/publish.sh`).
- **Notes:** No independent/concurrent trim and no CLI `spool trim` subcommand — an
  out-of-band trim racing a flush (or a second process sharing the path) can drop
  in-flight entries; single-producer-per-path stays the v1 invariant (the in-process
  `Mutex` does not protect two processes). Source: anvil issue #2916.

### KINTEG-004: Capability handshake + machine-readable kind registry

- **Intent:** Give anvil a single call to learn daemon version, schema version,
  supported observation kinds (+ required fields), and storage path, so it can
  fail fast on contract drift instead of guessing shapes.
- **Expected Outcome:** `/v1/health` and `kindling status --json` both surface a
  capability block: `{ version, schemaVersion, supportedKinds, storagePath, ...}`.
  A machine-readable kind registry (kinds + required fields) is emitted — ideally
  reusing the existing `ts-rs` bindings pipeline so the registry can't drift from
  `ObservationKind`.
- **Validation:** Golden-JSON test on the health/status capability block;
  registry test asserting every `ObservationKind` variant is present with its
  required fields.
- **Dependencies:** —
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Published crates.io 0.3.0 (2026-06-25); implementation also included in published GitHub Release v0.4.0.
- **Historical status:** Done — PR #117 (`feat/kinteg-004-capability-handshake`, merged
  2026-06-23). Shared `kindling-types::build_capability` feeds `/v1/health`,
  `kindling status --json`, Rust `Client::health()`, and the TS thin client;
  kind registry derived from `ObservationKind::ALL` with ts-rs bindings.
- **Notes:** Unblocks KINTEG-003 and KINTEG-007 (both depend on the kind vocabulary).

### KINTEG-005: Durable-emit observability + cold-start diagnostics

- **Intent:** Make "are observations stuck?" and "why didn't the daemon spawn?"
  answerable from host tools without source diving.
- **Expected Outcome:** (a) A spool status surface — pending count (already have
  `pending_count()`), last flush time, last error, replay attempts, spool path —
  exposed via a client method and a `kindling spool status` command. (b) Auto-spawn
  / cold-start failures logged to `~/.kindling/` (e.g. `spawn.log`) so a failed
  daemon launch is diagnosable from the host.
- **Validation:** Spool-status test asserting the fields after a forced outage +
  flush; spawn-failure test asserting a log line is written on a simulated
  spawn failure.
- **Dependencies:** —
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Published crates.io 0.3.0 (2026-06-25); implementation also included in published GitHub Release v0.4.0.
- **Historical status:** Complete (2026-06-24)
- **Notes:** Shipped `SpoolStatus` + `spool_status()` on `SpooledClient`,
  passive `spool_status_from_path()` (reads `{spool}.status.json` sidecar) for CLI
  inspection, `kindling spool status --spool-path --json`, and spawn-failure logging
  to `~/.kindling/spawn.log` (configurable via `ClientConfig::spawn_log_path`).
  Flush/error/replay metadata is best-effort in the sidecar (never blocks spool/flush).

### KINTEG-006: Redaction evidence in append responses

- **Intent:** Let callers prove sensitive data was handled, without leaking the
  values, satisfying anvil's redaction-evidence ask.
- **Expected Outcome:** Append responses (and/or diagnostics) carry redaction
  evidence — a count and the matched classes (e.g. `apiKey`, `bearerToken`),
  never the matched substrings. Surfaced through the service → server → client
  chain.
- **Validation:** Service test asserting the evidence (count + classes) for a
  payload with N secrets; assert no raw secret bytes appear in the response.
- **Dependencies:** —
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Implementation included in published GitHub Release v0.4.0 and crates.io 0.4.0; retained in v0.4.1.
- **Historical status:** Merged — PR #136 (`feat/service-redaction-evidence`, merged
  2026-07-12). `RedactionEvidence` now carries the masked-match count and distinct
  secret classes through service, server, Rust client, and generated TypeScript
  bindings without exposing matched values.
- **Notes:** Evidence is produced by the same masking pass that redacts content,
  including on deduplicated appends, and defaults safely for rolling upgrades
  against older daemons.

### KINTEG-008: `kindling-runtime` — anvil-first integration facade

- **Intent:** Give anvil (and other Rust downstreams) a **single Cargo dependency**
  that bundles daemon startup, client wiring, and durable emit — without
  requiring the `kindling` CLI on `PATH` or manual `Spawner::custom` glue.
- **Expected Outcome:** New workspace crate `kindling-runtime` published to
  crates.io. Default features (`client`, `spool`, `embedded-daemon`) expose
  `Runtime::start(config) -> Runtime` with:
  - **Attach-or-start** on the configured UDS socket (reuse an existing daemon
    when present; otherwise start `kindling_server::serve` in-process on a tokio
    task via `Spawner::custom`, matching the pattern in
    `crates/kindling-client/tests/client.rs::cold_spawn_starts_daemon`).
  - **`spooled_client()`** as the primary emit surface (spool enabled by default
    at the runtime layer; bare `kindling-client` keeps spool opt-in for compat).
  - **`client()`** for callers that want the thin client without spool.
  - Re-exported `kindling-types` domain types so consumers need not depend on
    types separately.
  - Optional `external-spawn` feature: fall back to `Command::new("kindling")`
    when the host already ships the CLI (current default behaviour).
- **Expected Outcome (docs):** README with anvil-oriented quickstart:
  `kindling-runtime = { version = "0.3", features = ["embedded-daemon"] }` and a
  minimal `Runtime::start` → `spooled_client().append_observation` example.
  Design spec at `plans/specs/2026-06-24-kindling-runtime-design.md`.
- **Validation:**
  - `cargo test -p kindling-runtime` — cold embedded start, attach to
    pre-running daemon (spawner not called), spooled append round-trip into store.
  - `cargo clippy -p kindling-runtime --all-features -- -D warnings` clean.
  - `cargo package --list -p kindling-runtime` includes `Cargo.toml`, `README.md`.
  - Post-publish: `cargo add kindling-runtime` resolves in a scratch crate; anvil
    KDS can drop direct `kindling-client` + `kindling-server` deps.
- **Dependencies:** KINTEG-001 (Done); KINTEG-002 (Merged — dedup closes the
  at-least-once gap for spool-as-default). PORT-011 (Merged in anvil with raw
  `kindling-client`) documents baseline integration pain; anvil can migrate to
  `kindling-runtime` after publish.
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Published crates.io 0.3.0 (2026-06-25); implementation also included in published GitHub Release v0.4.0.
- **Historical status:** Merged — PR #129 (`feat/kinteg-008-onto-main`, merged 2026-06-26).
  Cherry-picked onto current `main` (PR #122 had merged into `feat/kinteg-002-daemon-dedup`,
  not `main`). New crate `kindling-runtime` (v0.2.0) with `Runtime::start` /
  `spooled_client()` / attach-or-start; `spawn_log_path` compat fix for KINTEG-005;
  `publish.sh` updated; `publish_readiness` asserts 8 crates. **Publish:** next
  release should include `kindling-runtime` (user-gated `scripts/publish.sh`).
- **Notes:**
  - **Not** a merge of the seven crates — composes `kindling-client` +
    `kindling-server`; CLI/npm adapters unchanged.
  - `scripts/publish.sh` order: insert `kindling-runtime` after `kindling-server`,
    before `kindling-client` (runtime depends on both).
  - v1 is daemon-mode only. A follow-up `embedded-service` feature (direct
    `KindlingService`, zero IPC) is explicitly deferred unless anvil proves a
    shared-socket-free hot path.
  - KINTEG-003/004 capability and query methods should eventually hang off
    `Runtime` (thin delegates), not duplicate wire shapes.

### KINTEG-010: Authenticate the TCP daemon transport (no per-user boundary)

- **Intent:** Close the gap where the TCP fallback transport exposes the same
  router as the UDS path but with no per-user authentication — material on
  platforms (e.g. Windows) where loopback TCP is the default transport.
- **Expected Outcome:** Non-health requests over TCP require an unguessable
  per-daemon secret (or an OS transport with per-user ACLs). The
  `X-Kindling-Project` header is never treated as authorization, and any
  discovery/port file is written owner-only.
- **Validation:** Server test: a TCP data request without the secret is
  rejected, with it accepted; assert an arbitrary `X-Kindling-Project` header
  alone cannot read or modify another project's memory.
- **Dependencies:** —
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Implementation included in published GitHub Release v0.4.0 and crates.io 0.4.0; retained in v0.4.1.
- **Historical status:** Merged — PR #140 (`fix/tcp-daemon-auth`, merged 2026-07-12).
  The daemon now writes an owner-only per-daemon bearer token beside the TCP port
  file; every TCP request except health requires it, while UDS behaviour is
  unchanged.
- **Notes:** The client reads and sends the token automatically. Tests cover
  missing, incorrect, and correct tokens; prove `X-Kindling-Project` alone grants
  no access; and verify owner-only token permissions on Unix.

### KINTEG-011: Make capsule close atomic when the summary is missing

- **Intent:** A close that fails summary validation must not leave the capsule
  closed. Today the status update can succeed before `SummaryNotFound` is
  returned, so callers get a failure while the capsule is left closed —
  corrupting lifecycle state relative to the reported error and blocking a clean
  retry.
- **Expected Outcome:** `close_capsule` validates the summary exists for the
  capsule before updating status (or wraps update + validation in a transaction
  that rolls back on failure). A failed close leaves the capsule open with
  `closed_at` unchanged.
- **Validation:** Update
  `crates/kindling-store/tests/store_integration.rs::close_capsule_validates_summary`
  to assert the capsule remains open (status and `closed_at` unchanged) after a
  `SummaryNotFound` failure.
- **Dependencies:** —
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Implementation included in published GitHub Release v0.4.0 and crates.io 0.4.0; retained in v0.4.1.
- **Historical status:** Merged — PR #133 (`fix/atomic-capsule-close`, merged 2026-07-12).
  `close_capsule` now validates the summary before updating capsule status.
- **Notes:** The integration test proves a missing summary returns
  `SummaryNotFound` while leaving the capsule open with `closed_at` unchanged.

### KINTEG-012: Honor `--db` routing hint in daemon-backed commands

- **Intent:** `build_client` is documented to honor `--db` as a socket-routing
  project hint, but the implementation ignores it and always constructs a default
  client. So `--via-daemon` commands with an explicit `--db` are silently routed
  by process cwd / the default client, potentially reading or writing a different
  project DB than the invocation names.
- **Expected Outcome:** The resolved common `--db` value is threaded into
  daemon-backed client construction and translated into the daemon routing /
  project hint the API contract promises — or `--via-daemon` with `--db` is
  rejected for all affected commands with a clear error.
- **Validation:** Daemon test exercising `--via-daemon <cmd> --db <path>` that
  asserts routing to the named project (or a clean rejection), extending the
  current import-only `--via-daemon` + `--db` coverage.
- **Dependencies:** Relates to KINTEG-003 (read/query API also rides daemon
  routing).
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Implementation included in published GitHub Release v0.4.0 and crates.io 0.4.0; retained in v0.4.1.
- **Historical status:** Merged — PR #134 (`fix/reject-via-daemon-db`, merged 2026-07-12).
  Every daemon-backed command now rejects `--via-daemon` combined with `--db`
  instead of silently routing to the default project.
- **Notes:** Centralised client construction enforces the rejection for log,
  capsule, search, pin, unpin, and forget commands; daemon tests cover each verb
  and require an error that names both conflicting flags.

### KINTEG-013: Keep outage spooling independent of backlog depth

- **Intent:** Prevent sustained daemon outages from making each buffered append
  progressively slower as the spool grows. The current append path parses and
  rewrites the whole backlog and retries a known-unavailable daemon for nearly
  every new observation.
- **Expected Outcome:** A single-producer `SpooledClient` caches its live pending
  count, applies a bounded retry backoff after connectivity failures, and appends
  behind an existing backlog without rescanning it. Ordered replay, stable ids,
  passive on-disk status, retention trimming, and exactly-once-ish application
  remain unchanged.
- **Validation:** A public-interface regression test proves a burst during one
  outage does not attempt backlog replay per appended observation; the client
  spool integration suite, workspace tests, clippy, and the outage benchmark
  profile pass. The benchmark records early and late outage-write windows so
  backlog-dependent latency remains visible.
- **Dependencies:** KINTEG-002, KINTEG-005, KINTEG-009 (all closed).
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Implementation included in published GitHub Release v0.4.0 and crates.io 0.4.0; retained in v0.4.1.
- **Historical status:** Merged — PR #143 (`feat/performance-benchmarks`, merged 2026-08-04, tip `f6dcd7d`).
- **Notes:** Standard-risk performance hardening under the existing
  single-producer-per-spool invariant. It does not add aggregation policy,
  cross-process locking, or change retention defaults. Design:
  `plans/specs/2026-08-03-kindling-performance-hardening-design.md`.
  Anvil consumer history: eddacraft/anvil-001 `benchmarks/history/kindling/2026-08-04.json`.

### KINTEG-014: Index deterministic scoped reads

- **Intent:** Remove SQLite's temporary sort from the bounded observation-list
  path. Existing scope indexes end at `ts`, while deterministic keyset ordering
  and cursors use `(ts, id)`.
- **Expected Outcome:** Schema migration 006 rebuilds the repo and session scope
  indexes as `(scope_id, ts, id)`, preserving their partial predicates. Fresh
  and upgraded databases expose the same indexes, older read-only databases
  remain readable, and list results/cursors are unchanged.
- **Validation:** Migration coverage upgrades a v5-shaped database and checks
  index columns plus `user_version`; list filtering/pagination suites pass; an
  `EXPLAIN QUERY PLAN` regression check rejects temporary ordering for the
  representative repo-scoped keyset query; workspace schema drift gates pass.
- **Dependencies:** KINTEG-003 (closed).
- **Status:** Complete
- **Delivery evidence (2026-11-13):** Implementation included in published GitHub Release v0.4.0 and crates.io 0.4.0; retained in v0.4.1.
- **Historical status:** Merged — PR #143 (`feat/performance-benchmarks`, merged 2026-08-04, tip `f6dcd7d`).
- **Notes:** This implements the index migration explicitly deferred by D-009
  until profiling proved a filesort. It adds no aggregation endpoint or
  downstream policy. Design:
  `plans/specs/2026-08-03-kindling-scoped-read-index-design.md`.

## Included in v0.5.0

### KINTEG-007: Publish adapter fixtures (+ export compatibility doc if missing)

- **Status:** Complete
- **Delivery evidence (2026-12-12):** Included in published GitHub Release [v0.5.0](https://github.com/eddacraft/kindling/releases/tag/v0.5.0) (tag `b5e6df7999e1cf7c013973ffff02c539531740ff`) and crates.io 0.5.0 for the eight publishable workspace crates. Original intent, outcomes and validation receipts below are historical.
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
- **Delivered dependencies:** KINTEG-004 (Complete; [archive](#kinteg-004-capability-handshake--machine-readable-kind-registry)); its kind registry anchors fixture validity.
- **Historical status:** Merged — [#502](https://github.com/eddacraft/kindling/pull/502)
  (`3821d41`, 2026-12-10).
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

### KINTEG-015a: Generic-event types, detector profile and schema revision 7

- **Status:** Complete
- **Delivery evidence (2026-12-12):** Included in published GitHub Release [v0.5.0](https://github.com/eddacraft/kindling/releases/tag/v0.5.0) (tag `b5e6df7999e1cf7c013973ffff02c539531740ff`) and crates.io 0.5.0 for the eight publishable workspace crates. Original intent, outcomes and validation receipts below are historical.
- **Intent:** The `generic-event@1` contract exists as shared types, published
  fixtures and an additive schema revision. There is no new reachable behaviour
  yet.
- **Expected Outcome:**
  - The wire shapes and detail enums in
    [Rust API](../../specs/2026-11-18-generic-event-keyed-append-design.md#rust-api)
    exist in `kindling-types`. Their TypeScript bindings follow the spec's type
    mapping.
  - The rules in
    [GenericEventDetector v1](../../specs/2026-11-18-generic-event-keyed-append-design.md#genericeventdetector-v1-rules)
    and their fixture file are published. Observation masking output is
    unchanged.
  - Fresh and migrated stores carry the revision described in
    [Storage](../../specs/2026-11-18-generic-event-keyed-append-design.md#storage-and-schema-compatibility-t1),
    and a 0.4.1 binary still opens them.
  - The Rust and TS clients accept any daemon within the spec's wire range.
    `/v1/health` and `kindling status` report the wire and revision stamps.
  - The server digest reproduces the golden vectors in
    [Digest framing](../../specs/2026-11-18-generic-event-keyed-append-design.md#digest-framing).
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
- **Historical status:** Merged — [#297](https://github.com/eddacraft/kindling/pull/297)
  (`ebf8b55`, 2026-11-20). The release freeze up to the
  015d merge is in effect.

### KINTEG-015b: Keyed durable write path, durability barrier, forget tombstone and export/import

- **Status:** Complete
- **Delivery evidence (2026-12-12):** Included in published GitHub Release [v0.5.0](https://github.com/eddacraft/kindling/releases/tag/v0.5.0) (tag `b5e6df7999e1cf7c013973ffff02c539531740ff`) and crates.io 0.5.0 for the eight publishable workspace crates. Original intent, outcomes and validation receipts below are historical.
- **Intent:** The service durably reserves, replays, rejects and tombstones
  keyed generic events. It never vouches for a row whose durability it has not
  confirmed, and it exports and imports these events losslessly.
- **Expected Outcome:**
  - Every generic-event write is fully synced. Ordinary connection settings are
    left as they were, as described in
    [Durable write](../../specs/2026-11-18-generic-event-keyed-append-design.md#durable-write).
  - After any open, reopen, commit-step error or panic, no existing row is
    receipted, found or forgotten until its durability is confirmed, as
    described in
    [Durability barrier and keyed-suspect state](../../specs/2026-11-18-generic-event-keyed-append-design.md#durability-barrier-and-keyed-suspect-state).
  - Keyed append, forget and their failures follow
    [Sequences and server errors](../../specs/2026-11-18-generic-event-keyed-append-design.md#sequences-and-server-errors).
    An existing key always wins. Only the failures the spec marks as definite
    report "not committed".
  - Lookup returns a row only when its recomputed digest matches.
  - The optional quota and the low-disk floor reject new rows but never a
    replay. The quota and floor are set through `RuntimeConfig` only, and the
    floor's default and probe follow the spec (open questions 3–5, resolved).
  - Bundles and imports follow
    [Export bundles](../../specs/2026-11-18-generic-event-keyed-append-design.md#export-bundles)
    and [Import](../../specs/2026-11-18-generic-event-keyed-append-design.md#import).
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
- **Historical status:** Merged — [#326](https://github.com/eddacraft/kindling/pull/326)
  (`8bc77b5`, 2026-12-01).

### KINTEG-015c: Daemon append and lookup routes, concurrency and client recovery

- **Status:** Complete
- **Delivery evidence (2026-12-12):** Included in published GitHub Release [v0.5.0](https://github.com/eddacraft/kindling/releases/tag/v0.5.0) (tag `b5e6df7999e1cf7c013973ffff02c539531740ff`) and crates.io 0.5.0 for the eight publishable workspace crates. Original intent, outcomes and validation receipts below are historical.
- **Intent:** A daemon-backed client can append and look up keyed generic events
  with typed outcomes, bounded waits and one safe recovery attempt. The keyed
  path does not stall the daemon beyond the stated bound.
- **Expected Outcome:**
  - The append and lookup routes answer with the codes, statuses and details in
    [Error codes and invariants](../../specs/2026-11-18-generic-event-keyed-append-design.md#error-codes-and-invariants).
    Existing endpoints are unchanged.
  - Keyed work never runs on the async workers. An ordinary request waits no
    longer than the bound in
    [Concurrency and shutdown](../../specs/2026-11-18-generic-event-keyed-append-design.md#concurrency-and-shutdown),
    and a poisoned lock never takes the daemon down.
  - The capability entry is built, but advertised only under the test-only
    feature named in
    [Capability](../../specs/2026-11-18-generic-event-keyed-append-design.md#capability-and-versioning).
  - `kindling-client` exposes the append and lookup methods and the per-call
    options in
    [Rust API](../../specs/2026-11-18-generic-event-keyed-append-design.md#rust-api).
    It resolves ambiguous outcomes exactly as in
    [Recovery flow](../../specs/2026-11-18-generic-event-keyed-append-design.md#recovery-flow).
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
- **Historical status:** Merged — [#432](https://github.com/eddacraft/kindling/pull/432) (`5896683`)
- **Note:** Build capability responses from the current schema revision (9 on
  `main`). See [ISS-006](../../issues.md#iss-006-spec-examples-pin-schema-revision-7).

### KINTEG-015d: Forget route, runtime facade, advertising and crash tests

- **Status:** Complete
- **Delivery evidence (2026-12-12):** Included in published GitHub Release [v0.5.0](https://github.com/eddacraft/kindling/releases/tag/v0.5.0) (tag `b5e6df7999e1cf7c013973ffff02c539531740ff`) and crates.io 0.5.0 for the eight publishable workspace crates. Original intent, outcomes and validation receipts below are historical.
- **Intent:** A `kindling-runtime` consumer can append, look up and forget keyed
  generic events against an advertised capability, with crash behaviour proven
  in CI.
- **Expected Outcome:**
  - Forget is reachable through the daemon, the client and the runtime, with the
    spec's closed outcomes (gate G-3).
  - The runtime exposes the methods, the feature check and the project id listed
    in
    [Rust API](../../specs/2026-11-18-generic-event-keyed-append-design.md#rust-api).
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
    ([Test plan](../../specs/2026-11-18-generic-event-keyed-append-design.md#test-and-validation-plan)).
  - The forget tests in `cargo test -p kindling-server` and
    `cargo test -p kindling-client`.
  - `python3 scripts/check-release-docs.py`
- **Dependencies:** KINTEG-015c (merged, #432). The runtime's re-check after a
  reconnect is KINTEG-016, which follows slice 2b (see
  [ISS-007](../../issues.md#iss-007-no-reconnect-signal-for-the-runtime-re-check))
- **Repositories:** `eddacraft/kindling`
- **Confidence:** medium
- **Historical status:** Merged — slice 1 [#450](https://github.com/eddacraft/kindling/pull/450),
  2a [#459](https://github.com/eddacraft/kindling/pull/459),
  2b [#466](https://github.com/eddacraft/kindling/pull/466),
  3 [#465](https://github.com/eddacraft/kindling/pull/465),
  4 [#470](https://github.com/eddacraft/kindling/pull/470) (`d519c18`)

### KINTEG-016: Daemon instance signal for the runtime's re-check after reconnect

- **Status:** Complete
- **Delivery evidence (2026-12-12):** Included in published GitHub Release [v0.5.0](https://github.com/eddacraft/kindling/releases/tag/v0.5.0) (tag `b5e6df7999e1cf7c013973ffff02c539531740ff`) and crates.io 0.5.0 for the eight publishable workspace crates. Original intent, outcomes and validation receipts below are historical.
- **Intent:** `kindling-runtime` can tell that a different daemon process now
  answers, so it re-checks `generic-event@1` support and `settings_applied`
  after a reconnect, as the spec requires.
- **Problem:** The spec says the runtime "checks before the first write and
  after any reconnect"
  ([Rust API](../../specs/2026-11-18-generic-event-keyed-append-design.md#rust-api)).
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
  [Rust API](../../specs/2026-11-18-generic-event-keyed-append-design.md#rust-api)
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
- **Historical status:** Merged — [#472](https://github.com/eddacraft/kindling/pull/472) (`0bd732a`)

### KINTEG-015e: Release prep and 0.5.0 publication

- **Status:** Complete
- **Delivery evidence (2026-12-14):** Published in GitHub Release [v0.5.0](https://github.com/eddacraft/kindling/releases/tag/v0.5.0) (tag `b5e6df7999e1cf7c013973ffff02c539531740ff`) and crates.io 0.5.0 for the eight publishable workspace crates. The post-publish clean install from crates.io repeated the keyed commit, restart and lookup round-trip and passed ([receipt](../reviews/post-merge/kinteg-015e-post-publish-roundtrip.md)). Original intent, outcomes and validation receipts below are historical.
- **Intent:** The published 0.5.0 crates deliver the contract as specified, and
  this is proven both before and after publishing.
- **Expected Outcome:**
  - The ext4 bench gate in
    [Performance](../../specs/2026-11-18-generic-event-keyed-append-design.md#performance-contract-and-bench-t3-g-2)
    passes on the release commit. Its results, with the APFS report, are
    recorded in ENGINEERING-HISTORY. A gate failure blocks the release and
    returns the decision to the maintainer. The gate runs the
    `keyed-durable` group in `kindling-bench`.
  - Every document listed in
    [Documentation and release notes](../../specs/2026-11-18-generic-event-keyed-append-design.md#documentation-and-release-notes)
    is current, including the macOS caveat and the upgrade note.
  - The pre-publish packaged check in
    [Delivery and release](../../specs/2026-11-18-generic-event-keyed-append-design.md#delivery-and-release)
    passes before anything is published.
  - Final 0.5.0 is published, with no release candidate, and tagged. A clean
    install from crates.io repeats the keyed commit, restart and lookup
    round-trip.
- **Reconciliation (2026-12-14):** From a clean `CARGO_HOME` on a host that
  did not build the release, `cargo install eddacraft-kindling --version =0.5.0`
  and a scratch crate on `kindling-client = "=0.5.0"` committed two keys,
  survived a SIGKILL and a SIGTERM daemon restart, and looked both up with
  byte-identical receipts and intact payloads. Replay returned the same receipt
  and changed content conflicted. All eight crates' crates.io checksums matched
  the downloaded crates. See the
  [post-publish receipt](../reviews/post-merge/kinteg-015e-post-publish-roundtrip.md).
- **Earlier reconciliation (2026-12-12):** [v0.5.0](https://github.com/eddacraft/kindling/releases/tag/v0.5.0)
  is published (2026-12-12, tag `b5e6df7999e1cf7c013973ffff02c539531740ff`).
  Seven target archives and the VSIX are attached, each with a checksum.
  crates.io carries all eight publishable workspace crates at 0.5.0. The
  `release.yml` run for the tag concluded success. The `keyed-durable` group
  (#474), docs sweep (#475), APFS report (#503) and version bump with ext4
  evidence (#496) are included. Remaining: a recorded clean install from
  crates.io that repeats the keyed commit, restart and lookup round-trip.
- **Earlier reconciliation (2026-12-11):** The `keyed-durable` group (#474),
  docs sweep (#475) and report-only APFS evidence (#503) were on `main`. PR
  #496 carried the 0.5.0 version bump and ext4 gate evidence.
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
- **Dependencies:** KINTEG-015d (Complete in v0.5.0;
  [archive](#included-in-v050));
  KINTEG-016 (Complete in v0.5.0, same archive)
- **Repositories:** `eddacraft/kindling`
- **Confidence:** medium
