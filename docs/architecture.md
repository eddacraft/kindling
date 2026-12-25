# Architecture

## Overview

kindling is a local-first memory and continuity engine for AI-assisted development. It captures observations from development sessions, organizes them into capsules (bounded units of meaning), and provides deterministic, explainable retrieval.

kindling is Rust-canonical: the engine is a workspace of eight published Rust crates (plus a private benchmark crate), fronted by a local daemon (`kindling serve`) that speaks HTTP/1 over a Unix domain socket, or TLS over loopback TCP on Windows. The daemon makes concurrent multi-tool access safe — many adapters, hooks, and CLI invocations can talk to one engine without fighting over the database.

> The canonical published docs live at **docs.eddacraft.ai/kindling**.
>
> The TypeScript package `@eddacraft/kindling` (in `packages/kindling`) is a **thin HTTP client** for the Rust `kindling` binary (UDS on Unix; TLS over loopback TCP on Windows). It is not published to npm: it is bundled into the editor extension VSIX and used from source by the in-repo adapters. It does not ship a binary; it resolves `$KINDLING_BIN` or a `kindling` on `PATH` (from the install script, `cargo install eddacraft-kindling` or Homebrew) and auto-spawns it on first use. The `@eddacraft/*` versions on npm are the retired 0.1.x TypeScript engine and are deprecated.

The architecture is deliberately layered to separate concerns:

- **Types** - shared domain model
- **Storage** - persistence and schema
- **Retrieval** - ranking and search
- **Service** - domain logic and orchestration
- **Server** - the daemon runtime (HTTP/1 over UDS)
- **Client** - daemon-backed SDK
- **Runtime** - embeddable facade (attach-or-start daemon + durable spool)
- **Binary** - CLI, hooks, and `serve`

> Domain vocabulary (observation, capsule, pin, scope, project, spool, …) is
> defined in [CONTEXT.md](../CONTEXT.md). This document uses those terms.

## Design Principles

1. **Local-first** - No external services; embedded SQLite
2. **Deterministic** - Same query, same context produces same results
3. **Explainable** - Every result has provenance
4. **Concurrency-safe** - A single daemon owns each database: writes are serialized through one connection, reads run concurrently on WAL snapshots; concurrent tools share one engine
5. **Infrastructure, not truth** - kindling captures what happened; it does not assert organizational authority

## System Diagram

```
                         Producers
   ┌──────────────┐  ┌──────────────┐  ┌──────────────────────┐  ┌──────────┐
   │  OpenCode    │  │  Claude Code │  │  PocketFlow Nodes    │  │  CLI /   │
   │  Adapter     │  │  hooks       │  │  Adapter             │  │  scripts │
   └──────┬───────┘  └──────┬───────┘  └──────────┬───────────┘  └────┬─────┘
          │                 │                     │                   │
          └─────────────────┴──────────┬──────────┴───────────────────┘
                                        │
                            kindling-client (Rust SDK)
                       HTTP/1 over UDS  +  X-Kindling-Project
                                        │
                                        ▼
     ┌──────────────────────────────────────────────────────────┐
     │  kindling serve  →  kindling-server (daemon runtime)       │
     │  - owner lock, socket mode 0600, idle shutdown             │
     │  - Per-project routing (one service cached per project)    │
     │  - v1 HTTP API (camelCase JSON)                            │
     │                                                            │
     │            ┌───────────────────────────────┐              │
     │            │  kindling-service             │◄──── embedded
     │            │  - Observation ingestion      │      (zero IPC)
     │            │  - Capsule lifecycle          │
     │            │  - Retrieval orchestration    │
     │            │  - Secret masking on append   │
     │            └───────┬───────────────┬───────┘              │
     │                    ▼               ▼                      │
     │          kindling-store     kindling-provider             │
     │          - Observations     - FTS5 BM25 ranking           │
     │          - Capsules         - Recency scoring             │
     │          - Summaries        - Deterministic combine       │
     │          - Pins, generic events                           │
     │          - FTS5 + WAL                                     │
     │                    └───────┬───────┘                      │
     │                            ▼                              │
     │                    SQLite (per-project DB)                │
     └──────────────────────────────────────────────────────────┘
```

Two integration paths share the same core:

- **Daemon path** (default) — `kindling-client` auto-spawns the daemon on first use and talks to `kindling-server` over UDS. Use this when more than one tool may touch memory concurrently.
- **Embedded path** — `kindling-service` runs the engine in-process with zero IPC. Use this for single-owner, embedded scenarios.
- **Runtime path** — `kindling-runtime` wraps the daemon path for Rust downstreams: it attaches to a daemon already on the socket, or starts `kindling-server` in-process on a tokio task, and makes spooled (durable) emit the primary API. No separate `kindling` install is required.

## Crates

All published crates share the workspace version (see `Cargo.toml`, currently `0.5.1`).

| Crate                | Layer         | Depends on               | Use when                                            |
| -------------------- | ------------- | ------------------------ | --------------------------------------------------- |
| `kindling-types`     | domain        | —                        | always (shared types)                               |
| `kindling-store`     | storage       | types                    | direct persistence                                  |
| `kindling-provider`  | retrieval     | types, store             | direct retrieval                                    |
| `kindling-service`   | orchestration | types, store, provider   | embedded, in-process                                |
| `kindling-server`    | daemon        | types, store, service    | running the daemon                                  |
| `kindling-client`    | SDK           | types                    | most integrations                                   |
| `kindling-runtime`   | facade        | types, client, server¹   | Rust downstreams wanting one binary + daemon        |
| `eddacraft-kindling` | binary        | all                      | CLI, hooks, `serve` (installed command: `kindling`) |
| `kindling-bench`     | (private)     | client, runtime, service | performance and resource profiling                  |

¹ `client` and `server` are optional, behind the `client`/`spool` and `embedded-daemon` features (all on by default).

The optional [restricted embedded profile](../crates/kindling-runtime/README.md#restricted-embedded-events)
uses the same client, server and storage layers. Each connection verifies
the Unix peer UID or the local Windows pipe ownership and ACL before a
versioned registration exchange. The daemon checks the host registry and
binds one request to that scope. A dedicated router exposes health, append
and lookup. Storage lives under `restricted/<binding digest>/` inside a
dedicated home, keeping the full scope distinct from the short project ID.
The standalone routes, transport choices and store layout are unchanged.

### `kindling-types`

**Purpose:** Shared domain types.

**Responsibilities:**

- Define `Observation`, `ObservationKind`, `Capsule`, `CapsuleType`, `CapsuleStatus`, `ScopeIds`, summaries, pins, and generic-event envelopes.
- Define the retrieval and list request/response shapes, the capability handshake (`Capability`, kind registry), and redaction evidence.
- Optional `ts-rs` feature generates checked-in TypeScript bindings under `crates/kindling-types/bindings/`. CI fails on drift.

**Dependencies:** None.

### `kindling-store`

**Purpose:** SQLite persistence.

**Responsibilities:**

- FTS5 indexing with WAL mode for concurrent reads.
- Schema revision 10 (`MAX(schema_migrations.version)`), governed by the cross-language contract (`schema/schema.sql` + `schema/version.json`). `PRAGMA user_version` stays at `minReader` (6) so 0.4 binaries can still open the database.
- Per-project database at `~/.kindling/projects/<hash>/kindling.db` (`KINDLING_DB_PATH` overrides).
- Embeds a vendored copy of the schema contract (`crates/kindling-store/schema/`), kept in sync by `scripts/sync-vendored-schema.sh` and a CI drift gate.
- Opens pre-existing databases at or above `minCompatible` and applies forward migrations in Rust.
- Stores keyed generic events (`generic_events`, `generic_event_usage`) with no FTS coupling to observations.

**Dependencies:** `kindling-types`.

### `kindling-provider`

**Purpose:** Deterministic local retrieval.

**Responsibilities:**

- FTS5 BM25 relevance, normalized to `[0,1]` across entity types.
- Recency scoring with a 30-day window.
- Final score: `fts_relevance * 0.7 + recency * 0.3`, where `recency = MAX(0, 1 - age_ms/max_age_ms)`.
- Hosts the retrieval **orchestrator** (`orchestrator.rs`), which assembles pins → current summary → ranked candidates. The service calls it.

**Dependencies:** `kindling-types`, `kindling-store`.

### `kindling-service`

**Purpose:** In-process / embedded orchestration (zero IPC).

**Responsibilities:**

- Manage capsule lifecycle (open/close).
- Append observations; **mask secrets at the service boundary on append** (`filter/`: secret masking, truncation, excluded paths) and return redaction evidence.
- Deduplicate appends on observation id.
- Drive retrieval (via the provider's orchestrator) and the exhaustive keyset-paginated list.
- Assemble structured injection context for the `session-start` / `pre-compact` hooks (`context.rs`).
- Export / import bundles (`export.rs`).

**Dependencies:** `kindling-types`, `kindling-store`, `kindling-provider`.

**Use when:** Building a single-owner embedded integration that does not need cross-process concurrency.

### `kindling-server`

**Purpose:** The daemon runtime.

**Responsibilities:**

- HTTP/1 over UDS. The loopback TCP transport, used by default on Windows,
  carries HTTP/1 over TLS. The port file advertises the ephemeral port, and an
  atomically replaced sibling credential file holds the bearer and certificate.
  Keep both files in a directory writable only by the daemon's user.
- Per-project routing via the `X-Kindling-Project` header; one service instance cached per project. The header is routing only, never authorization.
- Per-project concurrency (PERF-002): one read-write connection per project serializes every write (WAL single writer); endpoints that only read (`retrieve`, `observations/list`, `capsules/open`, `context/*`) run on a small pool of read-only connections (at most 4 per project, opened lazily after the writer has created and migrated the database), each inside one read transaction so a request sees a single consistent snapshot. A slow search therefore never blocks capture, and a read sees every write committed before it started. Database work runs on Tokio's blocking pool. The standalone `kindling serve` runtime uses two to four async workers, and a request stays counted as in flight until its database work finishes.
- Single-owner OS file lock (`kindling.lock`, released by the OS if the daemon dies) with the PID in `kindling.pid` for display, socket mode `0600`, idle shutdown (default 30 minutes), cancellation-safe activity tracking.
- Entry points: `serve(config)`, and `serve_with_options(config, ServeOptions, ServeControl)`. `ServeOptions.generic_events` sets the daemon-wide keyed generic-event quota and low-disk floor. `serve_control()` pairs the control with a `ServeHandle` (`ready()`, `is_ready()`, `instance_id()`, `shutdown()`) for embedders such as `kindling-runtime`.
- Daemon identity (KINTEG-016): each serve call mints a random instance id once it holds the lock (32 hex characters from the OS RNG) and the outermost router layer sends it as `X-Kindling-Instance` on every response, errors included. `kindling serve` logs it to stderr at ready and exit. Health and `Capability` do not carry it.
- Drained shutdown: on idle shutdown or a shutdown request, the daemon stops accepting, gives open connections up to `CONNECTION_DRAIN` (5 s) after a shutdown request, refuses later requests on surviving connections with `503`, then waits for in-flight requests and keyed blocking-pool work before it removes the socket or port file and releases the lock. If the caller drops the serve future first (an outer timeout, `select!`, or an aborted task, as the runtime does when its shutdown bound expires), admission closes at once and the last in-flight request or keyed task to finish removes the socket or port file and releases the lock.
- Closes abandoned Claude Code hook `session` capsules (idle for more than 24 hours) in the background after it first opens a project, then hourly, without counting that work as activity. Editor, SDK and CLI capsules are never closed this way (see [Capsule Lifecycle](#capsule-lifecycle)).
- Formats injection-context markdown (`inject.rs`) byte-for-byte compatible with the original Node hooks.

**Dependencies:** `kindling-types`, `kindling-store`, `kindling-service`.

**v1 endpoints** (camelCase JSON; `X-Kindling-Project` required on all data endpoints, not on health):

Every request body is a JSON object: an array body is rejected (422 on the v1 routes, `400 invalid_envelope` on the generic-event routes), because field order is not part of the wire format (GH-301).

`/v1/retrieve` takes `RetrieveOptions`. Its optional `queryMode` is `"literal"` (the default) or `"advanced"` (FTS5 syntax); see [Query interpretation](retrieval-contract.md#query-interpretation). Its optional `excludeSessionIds` (a string array, empty by default) drops those sessions' observations and summaries from the search hits (tier 3); pins and the current summary are unaffected. See [Excluding Sessions](retrieval-contract.md#excluding-sessions).

| Method | Path                          | Purpose                                             |
| ------ | ----------------------------- | --------------------------------------------------- |
| GET    | `/v1/health`                  | liveness + capability handshake (no project header) |
| POST   | `/v1/capsules`                | open a capsule                                      |
| GET    | `/v1/capsules/open?sessionId` | fetch the open capsule for a session                |
| PATCH  | `/v1/capsules/:id/close`      | close a capsule                                     |
| POST   | `/v1/observations`            | append an observation                               |
| POST   | `/v1/observations/list`       | exhaustive keyset-paginated list                    |
| POST   | `/v1/observations/:id/forget` | forget an observation                               |
| POST   | `/v1/retrieve`                | orchestrated retrieval (400: bad advanced query)    |
| POST   | `/v1/pins`                    | create a pin                                        |
| DELETE | `/v1/pins/:id`                | remove a pin                                        |
| POST   | `/v1/context/session-start`   | session-start context                               |
| POST   | `/v1/context/pre-compact`     | pre-compact context                                 |
| POST   | `/v1/generic-events`          | keyed generic-event append (201 new, 200 replay)    |
| POST   | `/v1/generic-events/lookup`   | look up a keyed generic event                       |
| POST   | `/v1/generic-events/forget`   | forget a keyed generic event (idempotent)           |

**Error bodies.** A v1 route error is `Content-Type: application/json` with exactly `{ "error": "<message>" }`. That covers handler errors (400, 404, 409, 500) and requests the daemon rejects before the handler runs, which keep their own status: 415 for a non-JSON `Content-Type`, 400 for malformed JSON or a malformed query string, 422 for a body of the wrong shape (an array, or a field of the wrong type) and 413 for a body over the size limit (GH-677). Such a rejection comes before the project header is read, so a bad body without `X-Kindling-Project` still gets the rejection's status. The 408 for a stalled request body and the 503 while the daemon drains also use `{ "error" }`, and close the connection. Outside this contract: a malformed path segment, the keyed generic-event routes (`{ "error": { "code", … } }`, see below), and the 401 for a bad bearer token, the 404 for an unknown route and the 405 for a wrong method, which have empty bodies. `kindling-client` relies on that empty 404 or 405 to recognize an older daemon without the generic-event routes. Clients should read the `error` field and fall back to the raw body, which older daemons sent as `text/plain` for these rejections.

`PATCH /v1/capsules/:id/close`, `POST /v1/context/session-start` and `POST /v1/context/pre-compact` take an optional body. A request with no `Content-Type` has no body and uses the defaults. A JSON `Content-Type` needs a JSON object body, so a JSON `Content-Type` with an empty body is a `400`. Any other `Content-Type` is a `415`.

`POST /v1/context/session-start` takes an optional body `{ maxResults?, scopeIds?, source? }` and returns `{ "additionalContext": string | null }`. `source` is the Claude Code SessionStart `source`. Exactly `"compact"` or `"resume"` appends `## Session Summary` and the latest summary in scope (clamped to 500 UTF-16 units) to the session-start block, which lists each pin once. Any other value, including unknown ones, `null`, a different case or no `source`, returns the session-start block unchanged. `POST /v1/context/pre-compact` (`{ scopeIds? }`) returns the pins and the latest summary for other callers.

#### Keyed generic events

`POST /v1/generic-events` appends a keyed event and returns 201 on insert or
200 with the original receipt on replay. `POST /v1/generic-events/lookup`
returns `found`, `redacted` or `notFound` with HTTP 200.
`POST /v1/generic-events/forget` tombstones a live row and returns `redacted`
(a repeat keeps the original `redactedAt`) or `notFound`, with HTTP 200. All
three routes require `X-Kindling-Project`. The daemon decodes and validates keyed bodies on the
blocking pool. Hashing and free-space checks run before writer admission.
Keyed project opening, durability barriers and database operations draw from
one SQLite busy-wait budget, and forget shares the append path's permit and
writer admission. The daemon keeps the keyed permit and
writer admission until the database operation finishes, even after a client
deadline. `GET /v1/health` advertises `generic-event@1` with its limits and
the configured project quota. See the
[wire contract](../plans/specs/2026-11-18-generic-event-keyed-append-design.md#envelope-and-endpoints).

### `kindling-client`

**Purpose:** Daemon-backed Rust SDK (the default for integrations).

**Responsibilities:**

- Thin async HTTP/1-over-UDS client; auto-spawns the daemon on first use.
- TCP loopback fallback on Windows.
- Sends the `X-Kindling-Project` header for per-project routing.
- Records each response's `X-Kindling-Instance` in a tracker shared by clones: `daemon_observation()` gives the last instance and a generation that rises when a different daemon, or one with no header, answers. `generic_event_support_observed()` ties a support answer to the response that carried it.
- Checks the daemon schema version on connect.
- Re-exports domain types from `kindling-types`.
- Optional `spool` feature: `SpooledClient` buffers appends to an NDJSON spool when the daemon is unreachable and drains on the next successful append or `flush()`; optional `max_bytes` / `max_age_ms` retention caps.

**Dependencies:** `kindling-types`.

**Use when:** Most integrations — anywhere concurrent multi-tool access is possible.

### `kindling-runtime`

**Purpose:** One-dependency integration facade for Rust downstreams (anvil first; D-008).

**Responsibilities:**

- Attach-or-start: build a client for the configured socket; spawn only if nothing answers.
- `SpawnStrategy`: `Embedded` (in-process `kindling-server`, default), `External` (exec `kindling` on `PATH`), `AttachOnly`.
- Expose `SpooledClient` as the primary write API and re-export `kindling_types` as `kindling_runtime::types`.
- Keyed generic events: `append_generic_event`, `lookup_generic_event` and `forget_generic_event` with a feature check, local limit checks, and no spool. The support answer is cached for the client generation it came from, so a stable daemon costs no extra call and the first keyed write after a different daemon answers re-checks once. `generic_event_support()` with `settings_applied`, whose own-daemon ground needs the answer to come from the embedded daemon's instance; `project_id()`. `GenericEventSettings` reach only the embedded daemon the runtime starts, through `serve_with_options`.
- Bounded shutdown: stop the embedded spawner (an External-started daemon is a separate process and is not stopped), request the embedded daemon's drained shutdown, wait up to `shutdown_timeout` (10 s), else abort and return `ShutdownTimedOut` at once. The bound covers the whole call: shutdown does not wait for the aborted task to unwind, which a task in synchronous work does only at its next `.await`. A daemon task that ended with an error or a panic is reported as `DaemonFailed` (carrying the `ServerError`) or `DaemonPanicked`; a daemon that lost the PID-lock race (`AlreadyRunning`) is not, since the runtime attached to the winner.

**Dependencies:** `kindling-types`; optionally `kindling-client`, `kindling-server`.

See [`crates/kindling-runtime/README.md`](../crates/kindling-runtime/README.md).

### `kindling-bench` (private)

Criterion workloads and resource profiles (startup, writes, concurrent writers, list pagination, retrieval, spool replay). `publish = false`; adds nothing to shipped crates. See [`crates/kindling-bench/README.md`](../crates/kindling-bench/README.md).

### `eddacraft-kindling` (binary)

**Purpose:** CLI binary plus a thin lib surface. Published as the
`eddacraft-kindling` crate (the name `kindling` is taken on crates.io by an
unrelated project); the installed command and library are still `kindling`.

**Responsibilities:**

- Inspection, debugging, export/import, and running the daemon.
- Hook entrypoints for Claude Code lifecycle events.

**Dependencies:** All other crates.

**Key subcommands:**

```
kindling init
kindling log
kindling wrap -- <command>
kindling search <query> [--advanced] [--kind] [--after] [--before]
                [--exclude-session] [--repo]
kindling capsule open | close
kindling status
kindling stats [--json]
kindling list
kindling pin    | unpin
kindling forget <observation-id>
kindling export | import
kindling demo   [--reset]
kindling browse [--output <path>] [--no-open]
kindling tui    [--db <path>]
kindling spool status [--spool-path <path>] [--json]   # default: this project's hook spool
kindling serve  [--socket ~/.kindling/kindling.sock]
                [--idle-timeout 1800] [--daemonize] [--kindling-home <dir>]
kindling hook   <type>
```

The terminal browser uses `eddacraft-tui`, the canonical TUI library for eddacraft
products, for themed containers, editable search, keyboard hints and terminal
lifecycle management. Its ratatui and crossterm dependencies match the library.

**Hook types:** `session-start`, `post-tool-use`, `post-tool-use-failure`, `user-prompt-submit`, `subagent-stop`, `stop`, `session-end`, `pre-compact`. The session capsule opens on `session-start` and closes on `session-end`. `stop` is the end of a turn and doesn't touch the capsule.

**Hook observation ids:** `post-tool-use` and `post-tool-use-failure` set the
observation id to `UUIDv5(KINDLING_HOOK_NAMESPACE, "claude-code:<session_id>:<tool_use_id>")`
(namespace `763d83a8-fae6-4fde-b246-2454b1e374d2`, fixed) when the payload
carries both values. The service's id dedup keeps the first stored row, so a
re-delivered event is stored once and a re-send cannot replace it. Every other
hook observation gets a random v4 id, assigned by the hook before its first
attempt so a spooled copy replays under the same id (see the hook spool,
below). Rows stored before this rule keep their ids.

**Hook scope:** capture hooks store the project root as the observation's
`repoId` and the raw working directory as `provenance.cwd`, so work captured
in a subdirectory belongs to its project. `session-start` requests context
with `scopeIds: {}`, reading the whole project database, so rows stored before
this rule (whose `repoId` is the raw working directory) are recalled too.

**Hook spool (#346):** the capture hooks (`post-tool-use`,
`post-tool-use-failure`, `user-prompt-submit`, `subagent-stop`) append through
a `SpooledClient` on `<kindling home>/projects/<project id>/hook-spool.ndjson`
with the cross-process lock, a 1.5 s drain budget, a 2 s request timeout and
an 8 MiB / 7-day retention cap. The hook has one deadline, 4.5 s after it
starts, half a second inside Claude Code's 5 s limit: the capsule lookup, the
spooled append (`SpooledClient::append_observation_with_deadline`, which stops
network work 300 ms before it and caps every lock wait at the time left) and
any direct fallback all end by it. Only file I/O can run past it: a drain
parses the whole spool before replaying and rewrites it after, which grows
with the spool and the host's load. With a backlog of several MB on a heavily
loaded host, that can take a hook past Claude Code's limit: Claude Code then
kills it, the backlog survives, but that hook's own event can be lost (see the
CHANGELOG). When the daemon is unreachable, stalls, or is overloaded while a
backlog drains, the event is masked with the service's own
`sanitize_observation_with_evidence` and spooled, and the hook still exits 0.
The next capture hook that reaches the daemon replays the backlog in order
before its own event. Each event carries its id (the #345 id, or a v4 id set
before the first attempt) and its capture `ts`, so a replay is stored once,
at the time it happened, and a replay of a row forgotten in between stays
redacted. If the capsule lookup already found the daemon unreachable, the
event is spooled without a second spawn attempt. If the spool itself fails
(an I/O error), the hook sends the event directly. With a healthy daemon and
an empty spool, no file is written. `kindling spool status` with no
`--spool-path` reports this spool for the current project. Session start,
stop, session end and pre-compact are not spooled.

The namespace and the key format are a permanent contract: changing either
re-keys every hook id, so events from older and newer kindling versions would
no longer dedup. A re-delivery never re-masks or replaces the stored row, and
a row that was forgotten stays redacted when its event is delivered again.
Redaction only ever comes from an explicit `forget`, never as a side effect of
a replay.

## Data Flow

### Ingestion (Write Path)

```
1. Producer emits an event (e.g., tool call from a Claude Code hook)
2. Producer maps the event to an Observation
3. Producer appends it:
     - daemon path:    kindling-client → POST /v1/observations
     - embedded path:  kindling-service append
4. Service validates the observation and masks secrets on append
5. Service writes to the store
6. Store persists to SQLite + FTS5 index
```

### Retrieval (Read Path)

```
1. Producer requests memory (e.g., session-start context)
2. Producer retrieves:
     - daemon path:    kindling-client → POST /v1/retrieve
     - embedded path:  kindling-service retrieve
3. Service orchestrates:
   a. Fetch pins from the store (non-evictable)
   b. Fetch the latest closed-capsule summary in scope (non-evictable; omitted when it is already returned as a pin)
   c. Query the provider for FTS5 + recency candidates
   d. Combine + tier results (pins/summary at top)
   e. Bound the candidate set with `max_candidates` (token-budget assembly is a downstream responsibility)
4. Service returns the retrieval response with provenance
5. Producer formats it for the end user
```

### Capsule Lifecycle

```
1. Session/workflow starts -> open a capsule (POST /v1/capsules or service open)
2. Service creates the Capsule record in the store (status=open)
3. Events occur -> append observations (POST /v1/observations or service append)
4. Service attaches each observation to the capsule named by its `capsuleId`
5. Session/workflow ends -> close the capsule (PATCH /v1/capsules/:id/close)
6. With `generateSummary`, the service stores a summary: `summaryContent` when given, otherwise the closing digest (below)
7. Service marks the Capsule as closed (status=closed)
```

**Closing digest.** `generateSummary: true` without `summaryContent` makes the service build a deterministic, model-free summary from the capsule's own unredacted observations (`kindling-service`, `digest.rs`; [#348](https://github.com/eddacraft/kindling/issues/348)). It reads the capsule's most recent 1,000 linked observations and lists, in a fixed order, the files touched, failed commands, errors, recent user prompts and subagent results, each section capped and each line cleaned as at the service boundary (URL credentials stripped, command variable assignments scrubbed, secrets masked), whitespace-collapsed and cut to 200 or 300 characters; the whole digest stays within 4,000 characters, and a section that does not fit keeps its newest lines. `evidenceRefs` names exactly the observations whose lines appear and `confidence` is always `0.5` (a caller's `confidence` applies only to supplied content). The same observations give byte-identical text. Nothing is stored when no section has an entry. The summary is written in the close transaction, so it is the scope's current summary, searchable, exportable and pinnable like any other; if the capsule holds a forgotten observation, the revision 10 trigger redacts it on insert. The embedded service and the daemon (`PATCH /v1/capsules/{id}/close`) share this path. The Claude Code `SessionEnd` hook always sends `generateSummary: true`, passing a payload `summary` as content when present.

A session can end without step 5: a crash, a killed process, or a `SessionEnd` hook that ran out of time.
The daemon closes such capsules itself.
After it first opens a project's database, and then hourly, it closes every open `session` capsule opened by the Claude Code hooks (intent `Claude Code session`, `kindling_types::CLAUDE_CODE_SESSION_INTENT`) whose last activity is more than 24 hours old (`KINDLING_ABANDONED_CAPSULE_HOURS` overrides it).
Capsules opened by the VS Code or OpenCode adapters, by PocketFlow, by `kindling capsule open` or by any other SDK caller have other intents and are never closed by recovery, however long they are idle: their client may come back to them.
The intent `Claude Code session` is reserved for the Claude Code hooks: a capsule opened with it by any other caller (for example `kindling capsule open --intent "Claude Code session"`) is treated as a hook capsule and is eligible for recovery.
Last activity is the newest of the capsule's `opened_at`, the newest observation in its session, and the newest observation attached to it.
Before closing, it attaches a `message` observation with provenance `sourceEvent: "recovery-close"`, `evidence: "inferred"`, so the close is explained.
Idle time is the only rule, so a session is never closed because another one started.
Both passes run in the background: the request that opens the project does not wait for the first one, and neither counts as activity for idle shutdown.
A pass lists candidates on a reader, takes the writer lock once per capsule (so captures interleave with it), closes at most 500 capsules, oldest first, and stops at the next capsule when the daemon shuts down.
It waits for writer admission on the async runtime, in the same FIFO queue as captures, and only then puts the capsule close on the blocking pool, so a pass queued behind a write holds no blocking thread.
SessionStart recent activity skips the recovery notes.
After recovery, a session that carries on is not lost: capture hooks never open a capsule, so its new observations are stored unattached, still scoped by `session_id` and searchable, until the next SessionStart (a resume or a compaction) opens a new capsule.
An append that races the close can be attached to the just-closed capsule after the recovery note; it is kept, not dropped.

## Domain Model

**ObservationKind** (9): `tool_call`, `command`, `file_diff`, `error`, `message`, `node_start`, `node_end`, `node_output`, `node_error`.

**CapsuleType:** `session`, `pocketflow_node`.

**CapsuleStatus:** `open`, `closed`.

## Scoping and Multi-tenancy

kindling supports scoped queries via `ScopeIds` (all five optional):

- `sessionId` - isolate by session (e.g., an OpenCode or Claude Code session)
- `repoId` - isolate by repository
- `agentId` - isolate by agent
- `userId` - isolate by user
- `taskId` - tag observations with a task

Scope IDs are denormalized into store columns for filtering — **except `taskId`**, which has no denormalized column and is intentionally **not retrieval-filterable**. It is carried for provenance only.

Retrieval applies the scope filters each caller sends. An empty scope reads
across the routed project database. `kindling search` without `--repo` and
Claude Code session-start context read across that project database by default.
Export can cover the entire database or a specified scope. See
[Default scoping](retrieval-contract.md#default-scoping).

The daemon adds a project axis on top of scoping: every data request carries `X-Kindling-Project`, and the server caches one service per project, each backed by its own per-project DB.

## Redaction and Privacy

There are two layers of protection:

1. **Automatic masking** — `kindling-service` masks secrets at the service boundary on every append, so secrets never reach storage.
2. **Explicit forget** — users can forget a specific observation after the fact:

   ```bash
   kindling forget <observation-id>
   ```

   over the daemon, this maps to:

   ```
   POST /v1/observations/:id/forget
   ```

Forgetting an observation:

- Clears content to `[redacted]`
- Removes it from the FTS index
- Preserves provenance (observation ID, capsule relationship)

## Export and Import

Export produces JSON bundles with deterministic ordering:

```json
{
  "bundleVersion": "1.0",
  "exportedAt": 1234567890,
  "dataset": {
    "version": "1.0",
    "exportedAt": 1234567890,
    "scope": { "repoId": "abc" },
    "observations": [],
    "capsules": [],
    "summaries": [],
    "pins": []
  }
}
```

A bundle that holds any generic event or tombstone has `bundleVersion` and
`dataset.version` `"2.0"` and a `dataset.genericEvents` array. 0.4 refuses to
import a `"2.0"` bundle. See
[Export bundle compatibility](data-model.md#export-bundle-compatibility).

Import supports conflict strategies:

- `skip` - preserve existing
- `overwrite` - replace existing
- `error` - fail on conflict

Round-trip guarantees: `export -> import -> export` produces identical data.

## Schema and Migrations

The [schema contract](../schema/README.md) defines the database layout in
`schema/schema.sql` and tracks three numbers in `schema/version.json`.

| Field         | Value | Where to read it                                                         |
| ------------- | ----- | ------------------------------------------------------------------------ |
| `version`     | 9     | `MAX(schema_migrations.version)` in SQLite or `schemaRevision` in health |
| `minReader`   | 6     | `PRAGMA user_version` in SQLite                                          |
| `wireVersion` | 6     | `schemaVersion` in the daemon health response                            |

The FTS5 tokenizer is `porter unicode61`. See the [data model](data-model.md#database-schema) for the tables and indexes.

Scope IDs are denormalized into columns on the relevant tables (see Scoping). Migrations are applied on database open, additive, and idempotent; the `schema_migrations` table tracks applied versions.

The database runs in WAL mode. Ordinary writes commit with
`synchronous=NORMAL`. A keyed generic-event commit, and the durability barrier,
run with `synchronous=FULL` (and `fullfsync` on macOS) and restore the
connection afterwards. On macOS every writable connection also sets
`checkpoint_fullfsync`, so checkpoints flush with `F_FULLFSYNC`; a 0.4 process
writing the same database checkpoints with a plain `fsync`, which voids the
power-loss guarantee for receipts until every writer is 0.5 or later.

## Configuration

kindling reads its home directory and daemon settings from the environment and the `serve` flags:

| Setting                  | Default                                   | Source                                                      |
| ------------------------ | ----------------------------------------- | ----------------------------------------------------------- |
| Home directory           | `~/.kindling`                             | `--kindling-home`                                           |
| Per-project DB           | `~/.kindling/projects/<hash>/kindling.db` | `KINDLING_DB_PATH` / `--db`; else derived from project root |
| Project root             | git toplevel of cwd, else canonical cwd   | `KINDLING_REPO_ROOT` (only if cwd is inside it)             |
| Socket                   | `~/.kindling/kindling.sock`               | `kindling serve --socket`; hooks honour `KINDLING_SOCK`     |
| Daemon binary (clients)  | `kindling` on `PATH`                      | `KINDLING_BIN` (Rust and TS clients; empty = unset)         |
| Session-start recent cap | `10` observations                         | `KINDLING_MAX_CONTEXT` (hooks)                              |
| Idle timeout             | `1800` seconds (30 min)                   | `kindling serve --idle-timeout`                             |
| Abandoned capsule idle   | `24` hours                                | `KINDLING_ABANDONED_CAPSULE_HOURS` (daemon, whole hours)    |
| Daemonize                | off                                       | `kindling serve --daemonize`                                |

On Windows the daemon uses TLS over loopback TCP. The Rust client verifies the
daemon against the certificate in the local credential file before sending HTTP.
A valid bearer is required for data routes. Anonymous TCP callers can probe
`/v1/health` for capabilities. `storagePath` and `projects` are available to
authenticated TCP callers and Unix socket callers.

## Non-Goals (Explicit Out of Scope)

- **Organizational truth** - kindling does not promote or curate memory
- **Governance workflows** - No approval, conflict resolution, lifecycle management
- **Multi-user access control** - Local-first; single-user by default
- **Cloud/remote modes** - The daemon is local-only (UDS, or loopback on Windows)
- **Semantic retrieval** - FTS5 + recency only (no embeddings)

These concerns belong to downstream systems (e.g., Edda).

## Future Considerations (Not M1)

- Embedding-based retrieval (provider plugins)
- Capsule hierarchy (parent/child relationships)
- Streaming export/import for large datasets
- Compression for long-term storage
- Multi-user sync (if ever required)
