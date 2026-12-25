# CONTEXT

The shared language of kindling. Use these terms, with these meanings, in code,
docs, issues, and PRs. When a term here disagrees with the code, the code wins.
Fix this file in the same PR.

For how the pieces fit together, see [docs/architecture.md](docs/architecture.md).
For field-level types, see [docs/data-model.md](docs/data-model.md).

## What kindling is

kindling is a **local memory engine** for AI-assisted development. It records
what happened during a session as **observations**, groups them into
**capsules**, and returns them through **retrieval** with deterministic,
explainable ranking. Everything lives in one SQLite database per project on the
user's machine.

kindling is **mechanism, not policy**. It captures and returns context. It does
not decide what is true, important, approved, or allowed. Promotion, curation,
governance, and token budgeting belong to **downstream** systems (anvil, Edda).
If a proposed feature makes kindling decide something on the user's behalf, it
probably belongs downstream.

## Core domain

**Observation**
: One captured event. It is the atomic unit of memory: append-only, immutable
except for **forget**. It has a `kind`, `content`, `provenance` (free-form JSON
about where it came from), a timestamp `ts`, and `scopeIds`.
_Code:_ `kindling_types::Observation`, table `observations`.

**Observation kind**
: The closed set of observation types. Capture kinds are `tool_call`, `command`,
`file_diff`, `error`, and `message`. Workflow kinds are `node_start`,
`node_output`, `node_error`, and `node_end`. Adding a kind changes the schema
contract (there is a `CHECK` constraint) and the ts-rs bindings.
_Code:_ `ObservationKind`, `ObservationKind::ALL`.

**Capsule**
: A bounded group of observations that share one intent: a coding session, or a
single PocketFlow node run. A capsule has a `type`, an `intent` (a short
human-readable purpose), a status, and scope. Observations attach to the open
capsule for their session.
_Code:_ `Capsule`, tables `capsules` and `capsule_observations`.

**Capsule type**
: `session` (one agent or editor session) or `pocketflow_node` (one workflow
node execution).

**Capsule status**
: `open` or `closed`. A capsule opens once and closes once. It never reopens.
Closing can attach a **summary**. The daemon closes a Claude Code hook
`session` capsule (intent `Claude Code session`) itself when it has had no
activity for 24 hours (`KINDLING_ABANDONED_CAPSULE_HOURS`), which covers
sessions that ended without a `SessionEnd`. It first attaches a `message`
observation with provenance `sourceEvent: "recovery-close"` that explains the
close. Capsules opened by an editor, an SDK adapter or the CLI are never closed
this way. The intent `Claude Code session` is reserved for the hooks: a capsule
opened with it by any other caller (for example `kindling capsule open
--intent`) is eligible for recovery. If the session carries on after recovery,
its new observations are stored unattached (still scoped by `session_id` and
searchable) until the next SessionStart opens a new capsule.

**Summary**
: A condensed description of a capsule. It has `content`, a `confidence` in
`[0, 1]`, and `evidenceRefs` (the observation ids it was derived from). kindling
stores summaries. It does not judge them. A caller supplies the text, or asks
for a summary without text and the service writes a **closing digest**: a
fixed-format, model-free list of the capsule's files touched, failed commands,
errors, recent prompts and subagent results, with confidence `0.5`. The Claude
Code `SessionEnd` hook asks for one. (Not the same as a generic event's
**digest**, below.)
_Code:_ `Summary`, tables `summaries` and `summaries_fts`.

**Pin**
: A user-controlled marker that makes an observation or a summary always appear
in retrieval, ahead of ranked results. Pins are **non-evictable**. A pin may
carry a `reason` and an optional `expiresAt`.
_Code:_ `Pin`, `PinTargetType` (`observation` | `summary`), table `pins`.

**Scope** (`ScopeIds`)
: Five optional identifiers attached to observations, capsules, and pins:
`sessionId`, `repoId`, `agentId`, `userId`, and `taskId`. The first four are
stored in their own columns and you can filter retrieval by them. `taskId` is
**provenance only**. It is stored, but retrieval cannot filter by it.

**Project**
: The unit of storage isolation. One project has one SQLite database at
`~/.kindling/projects/<hash>/kindling.db`. The hash comes from the **project
root**. A project is not a scope: scopes filter rows inside a project database,
and projects separate databases.

**Project root**
: The directory that identifies a project. Resolution order: `KINDLING_REPO_ROOT`
(only when the working directory is inside it, compared lexically), then `git
rev-parse --show-toplevel`, then the canonical (symlink-resolved) working
directory, or the lexical path when it cannot be resolved. The rule is
`kindling_client::resolve_project_root`; the hooks, the CLI and
`ClientConfig::for_cwd` use it, and the plugin's memory commands mirror it. The
daemon hashes the root string byte for byte, so two spellings of one directory
are two projects. Daemon requests carry it
in the `X-Kindling-Project` header. The Claude Code hooks store it as each
captured observation's `repoId`, and the working directory the event came from
as `provenance.cwd`. Hook context injection and `kindling search` without
`--repo` read the whole project database, whatever `repoId` its rows carry:
the database is the project.

## Retrieval

**Retrieval** (`retrieve`)
: A ranked, top-K query. It returns three **tiers** in a fixed order:

1. **Pins**: every active pin in scope, always included.
2. **Current summary**: the latest summary of a closed capsule in scope, if one
   exists. Always included, except that a summary already returned as a pin is
   not repeated here.
3. **Candidates** (also called **provider hits**): FTS matches, ranked and capped
   at `maxCandidates`.

Every result carries **provenance** that explains why it was returned.

**Provider**
: The component that finds and scores candidates. The only provider is
`local-fts`: FTS5 BM25 relevance normalised to `[0, 1]`, blended with recency
(`0.7 * relevance + 0.3 * recency`, where recency covers a 30-day window).
_Code:_ `kindling-provider`.

**Orchestrator**
: Combines pins, the current summary, and provider candidates into one
`RetrieveResult`. It lives in `kindling-provider` and the service calls it.

**Deterministic**
: The same database, query, scope, and `retrieve_at` time always produce the same
result in the same order. Ties break on stable keys. This is a contract. See
[docs/retrieval-contract.md](docs/retrieval-contract.md).

**List** (`listObservations`)
: An exhaustive, paginated read, as opposed to ranked retrieval. It returns every
observation that matches a kinds, scope, and `[since, until)` filter, in
`(ts ASC, id ASC)` order, using a keyset **cursor**. It does no aggregation:
counting and grouping are downstream policy. The cursor has snapshot semantics:
an observation written during a traversal appears on a later page only if its
`(ts, id)` sorts after the cursor. One written with an earlier `ts` appears in
the next traversal instead.
_Route:_ `POST /v1/observations/list`.

**Token budget**
: Deprecated. kindling bounds results by `maxCandidates` only. Fitting results
into a model's context window is the consumer's job.

## Privacy

**Masking**
: Automatic secret redaction that runs on every observation append, at the
**service boundary**, before anything reaches storage. Masking happens in the
service, not in the client, so no client (Rust, TypeScript, or hand-written
HTTP) can skip it. Generic events are never masked: the **detector** rejects
them instead.
_Code:_ `kindling-service/src/filter/`.

**Redaction evidence**
: Returned with each append. It gives the number of masked matches and the secret
classes that matched (for example `bearerToken`), never the matched text.

**Forget**
: Removes an observation's content after it was captured. The content becomes
`[redacted]`, the row leaves the FTS index, and `redacted = true`. The id and the
capsule membership stay, so provenance still resolves. Forget is not delete.

**Redacted**
: An observation that has been forgotten. Retrieval and list exclude redacted
observations unless you pass `includeRedacted`.

## Generic events

**Generic event**
: An opaque payload that a downstream app stores under a schema name and a key
of its own choosing, through the `generic-event@1` routes
(`POST /v1/generic-events`, `/lookup` and `/forget`). kindling does not parse
the payload, index it, or return it from retrieval, list, context or `browse`.
It is a separate record from an observation, so don't use one word for both.
_Code:_ `kindling_types::GenericEvent`, table `generic_events`.

**Keyed append**
: Appending a generic event under its key. A schema name and key are reserved
in their project for good, even after forget. Replaying the same key with
byte-identical content returns the original **receipt**. Different content is a
conflict. A new key commits with a full fsync before it answers.

**Receipt**
: What a keyed append, lookup or forget returns: the event id, schema name and
version, key, scope (with the daemon-derived `projectId`), **digest** and
`committedAt`. It is byte-identical on every replay. A receipt means the row
survives a process crash, and also a power loss on a local disk that honours
cache flush. On macOS that power-loss guarantee holds only while every process
writing the project database is 0.5 or later.
_Code:_ `GenericEventReceipt`.

**Digest**
: `sha256:<hex>` over a framed encoding of the schema name and version, the
scope and the payload. Only the daemon computes it, and lookup recomputes it.
It tells a replay from a conflict. It is unkeyed, so it detects change but does
not attest who wrote the event.

**Detector**
: The `GenericEventDetector` screen for generic events. Where observations are
**masked**, a generic event that matches a secret rule is **rejected**
(`secret_detected`), and the answer names the field and the secret classes,
never the matched text. Its rules carry a `secretDetectorVersion`. It is best
effort, and imports are not re-screened.

**Tombstone**
: A forgotten generic event. Forget clears the payload and records
`redactedAt`. The key, scope, digest, event id and `committedAt` stay, so the key
stays reserved. Forget is logical: older bytes can remain in the WAL, in free
pages, in backups and in older export bundles.

**Keyed-suspect**
: A project whose recent writes may not have reached stable storage: from each
writable open until the **barrier** succeeds, and again after a failed commit.
While a project is keyed-suspect, each keyed append or forget, and each lookup
that finds a row, runs the barrier first. If it fails, a request that would
answer from an existing row returns `commit_indeterminate` or `lookup_failed`
rather than a receipt. Ordinary routes are unaffected.

**Barrier**
: A synced `wal_checkpoint(FULL)` (falling back to a synced write) that proves
earlier WAL frames are on disk. It is lazy: it runs on the first keyed request
that needs it, never at open, so commands that don't touch generic events pay
nothing.

## Runtime and processes

**Daemon**
: The long-running `kindling serve` process (`kindling-server`). It speaks
HTTP/1 over a Unix domain socket (`~/.kindling/kindling.sock`, mode `0600`). On
Windows it uses loopback TCP with a bearer token. It keeps one service per
project and shuts down after 30 idle minutes by default. When it opens a
project, and then hourly, it closes abandoned hook session capsules in the
background (see **Capsule status**). All data goes through the daemon so that
several tools can write at once safely.

**Embedded**
: Running `kindling-service` in-process, with no daemon and no IPC. Use it only
when a single process owns the database.

**Client**
: Anything that talks to the daemon. `kindling-client` is the Rust client and
`@eddacraft/kindling` is the TypeScript client. When the socket does not answer,
a client **auto-spawns** the daemon. It checks the daemon's schema version when
it connects.

**Runtime**
: `kindling-runtime`, a facade crate for Rust downstreams (anvil first). It
bundles the client, the spool, and an optional in-process daemon. Its
**attach-or-start** behaviour connects to an existing daemon on the socket, or
starts one on a tokio task if none is running.

**Restricted runtime**
: An opt-in `kindling-runtime` handle for generic events. The embedding
application maps an authorised repository/worktree pair or a separate
profile-wide scope to a project. Each owner-local connection serves one
request for that registration. There is no standalone fallback.

**Spool**
: An opt-in, append-only NDJSON buffer used by `SpooledClient`. When the daemon
is unreachable, appends go to the spool, and they are sent to the daemon on the
next successful append or on `flush()`. The spool is never a second source of
truth: SQLite is always authoritative. Delivery is "exactly-once-ish on id",
because the id is assigned before the first attempt and the daemon **dedups** on
id.

**Dedup**
: An append whose id already exists does not fail. It returns the existing row
with `deduplicated: true`.

**Capability handshake**
: `GET /v1/health` and `kindling status --json` report the daemon version, the
schema version, and a **kind registry** (each observation kind with its required
fields). Clients use it to detect version skew.

**Capability feature**
: A named, versioned entry in the handshake's `features` list, such as
`generic-event` version 1 with its `limits`. A client checks for the feature
before it uses the routes behind it. A feature version is frozen once it ships:
a breaking change needs a new version (`@2`), while new optional fields and new
`limits` keys are additive within `@1`. An unknown entry never fails a health
parse.

**Daemon instance**
: A random id for one daemon lifetime, sent on every response as
`X-Kindling-Instance`. A client that sees it change knows a different daemon
answered, and checks capabilities and settings again.

## Integration surface

**Producer**
: Anything that appends observations: hooks, adapters, the CLI, or downstream
apps.

**Hook**
: A Claude Code lifecycle entry point that the binary implements as `kindling hook
<type>`. The types are `session-start`, `post-tool-use`, `post-tool-use-failure`,
`user-prompt-submit`, `subagent-stop`, `stop`, `session-end`, and `pre-compact`.
`session-start` opens the session capsule and `session-end` closes it; `stop`
marks the end of a turn and leaves the capsule open. Some hooks capture
observations. Others request **injection context**.

**Injection context**
: Markdown the daemon builds so that Claude Code can re-read recent memory: a
session-start block (pins and recent activity) and a pre-compact block (pins and
the latest summary). The `session-start` hook injects the session-start block. It
passes its `source` to the daemon, and after compaction or on resume the daemon
ends that one block with the latest summary, so each pin appears once. The
`pre-compact` hook injects nothing: Claude Code treats its output as instructions
for the compaction summary, so it prints a fixed instruction instead. The service
puts the data together and the server formats it into Markdown. The session-start
and pre-compact blocks must match the original Node hooks byte for byte; the
summary section after compaction or on resume is kindling's own.

**Adapter**
: An integration that maps a host tool's events onto observations and capsules.
The OpenCode, PocketFlow, and VS Code adapters live under `packages/` and use the
thin TypeScript client. Claude Code has no adapter package: its integration is
built into the binary.

**Plugin**
: The Claude Code plugin in `plugins/kindling-claude-code/`. It wires the hooks
and provides slash commands such as `/kindling:memory-search`.

## Contracts

**Schema contract**
: `schema/schema.sql` and `schema/version.json`. The store implements this
canonical database layout, and other tools can rely on it. `version.json` holds
three numbers. The **revision** (`version`, currently 9) is
`MAX(schema_migrations.version)` and grows with every additive migration.
**`minReader`** (6) is what `PRAGMA user_version` holds: the oldest binary that
can still open the database. The **wire version** (`wireVersion`, 6) is what
`/v1/health` reports as `schemaVersion`. Tools that need the exact revision read
`schema_migrations`, not `user_version`. The store crate keeps a vendored copy,
and CI fails if the copy drifts. See [schema/README.md](schema/README.md).

**Bindings**
: TypeScript types generated from `kindling-types` by `ts-rs` into
`crates/kindling-types/bindings/`. The thin client uses them. CI fails if they
drift.

**Export bundle**
: A JSON snapshot of a project, or of one scope in it, with deterministic
ordering and a `bundleVersion`. `export → import → export` round-trips. Import
handles conflicts with one of `skip`, `overwrite`, or `error`. A bundle with no
generic events is `"1.0"`, byte-identical to 0.4. A bundle with any generic
event or tombstone is `"2.0"`, which 0.4 refuses to import.

**v1 API**
: The daemon's HTTP routes under `/v1/`. They use camelCase JSON, and every data
route requires `X-Kindling-Project`. Changing it is a public API change. Discuss
it first (see CONTRIBUTING).

## Words to avoid

| Avoid                          | Say instead          | Why                                                                   |
| ------------------------------ | -------------------- | --------------------------------------------------------------------- |
| event, log entry, memory item  | observation          | One noun for the atomic unit. "Generic event" is the one exception.   |
| session (for the record)       | capsule              | A session is the activity. The capsule is the stored record of it.    |
| delete, purge (observations)   | forget               | Forget keeps the row and its provenance.                              |
| search (for the ranked API)    | retrieve             | `kindling search` is the CLI verb. The engine operation is retrieval. |
| query / enumerate              | list                 | When you mean the exhaustive, paginated read.                         |
| server (for the process)       | daemon               | `kindling-server` is the crate. The daemon is the running process.    |
| repo (for storage isolation)   | project              | `repoId` is a scope value. A project is a database.                   |
| truth, knowledge, facts        | observations, memory | kindling records what happened. It does not assert truth.             |
| npm package (for distribution) | binary, crate        | kindling no longer publishes to npm (D-010).                          |

## Downstream names you will see

- **anvil**: EddaCraft's governed planning tool. It is the main Rust consumer,
  through `kindling-runtime`, and the source of the `KINTEG-*` work items.
- **Edda**: the downstream system for organisational memory and governance. The
  architecture doc's non-goals point here.
- **APS**: Anvil Plan Spec, the planning format under `plans/`. `D-0xx` are
  decisions recorded in `plans/index.aps.md`.
