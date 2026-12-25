# kindling-client

**Daemon-backed Rust SDK for kindling** — local-first memory for AI-assisted development.

Use `kindling-client` when your Rust application, agent, editor extension or workflow tool needs to read and write kindling memory safely while other tools may be running at the same time.

This is the recommended Rust SDK for most integrations. It is a thin async client that speaks HTTP/1 over a Unix domain socket (TLS over loopback TCP on Windows), auto-spawns the daemon on first use, and re-exports the domain types so you depend on this crate alone.

## Install

```toml
[dependencies]
kindling-client = "0.5"
```

### Local streams (`local-connector` feature)

`Client::with_local_connector` replaces discovery and spawning for every request
and retry. The stream provider must verify the peer before returning a stream.
For registered, owner-restricted generic events, use the `restricted` feature
of `kindling-runtime`, which supplies that connector.

### Durable emit (`spool` feature)

The opt-in `spool` feature adds [`SpooledClient`](https://docs.rs/kindling-client/latest/kindling_client/spool/struct.SpooledClient.html) — a durable-emit layer that buffers observations to a local NDJSON spool when the daemon is unreachable and replays them on the next successful append or an explicit `flush()`.

```toml
[dependencies]
kindling-client = { version = "0.5", features = ["spool"] }
```

There is **no standalone `kindling-spool` crate**. The spool module ships inside `kindling-client` behind `features = ["spool"]` (off by default). Enable it only when your producer must survive daemon outages.

`SpoolConfig` has two opt-in settings for producers that run as many short-lived processes on one spool path, such as hooks:

- `with_process_lock(true)` coordinates the processes through `<spool>.lock` and `<spool>.drain.lock`. One process drains at a time, an append never waits more than 500 ms for the lock, and a process that finds a drain running sends its observation straight to the daemon. Network filesystems are not supported.
- `with_drain_budget(duration)` stops each drain from starting new replays after `duration`. The rest stays spooled for the next drain. A request already in flight is not interrupted, so set a request timeout on the client (`Client::with_request_timeout`) to bound a drain against a stalled daemon.

Three more opt-in tools for such producers:

- `with_entry_sanitizer(Arc::new(|input| ...))` rewrites each observation just before it is written to the spool file, and nowhere else: an observation the daemon accepts directly never passes through it. Use it to mask a spooled entry as the daemon would mask it on receipt, so the spool at rest holds no more than the database. The Claude Code hooks pass the daemon's own secret masking.
- `SpooledClient::spool_after_failure(input, capsule_id, validate, &err)` spools an observation without trying the daemon, for a caller that has just seen it unreachable. It saves a second connect (and daemon spawn) attempt during an outage.
- `SpooledClient::append_observation_with_deadline(input, capsule_id, validate, deadline)` (and `spool_after_failure_with_deadline`) is the same call for a caller with a hard time limit, such as a hook the harness kills after a few seconds. Network work (the health probe, each replay, the observation's own request) stops 300 ms before `deadline`, with each request cut off at the smaller of the client's request timeout and the time left; every lock wait is capped at the time left; and retention maintenance is left to a later call when less than 1 s is left. So the observation is delivered, spooled, or reported lost by `deadline`. The exception is file I/O, which no check interrupts: a drain reads the whole spool before replaying and re-reads and rewrites it after, and retention maintenance reads it too, all of which take longer as the spool grows.

A backlog entry the daemon rejects never fails `append_observation`. A `4xx` rejection, or a third failure of another kind, moves the entry to `<spool>.dead.ndjson`. A `502`, `503` or `504` (a daemon that is up but overloaded) is treated like an outage: the drain stops and nothing is counted against the entry. `SpooledClient::loss_counters()` (or `loss_counters_from_path`) reports observations that were lost, malformed lines that were dropped, and entries that were dead-lettered; `kindling spool status` shows the same counts. See the [`spool` module docs](https://docs.rs/kindling-client/latest/kindling_client/spool/index.html) for the details.

## Example

```rust
use kindling_client::{Client, CapsuleType, ScopeIds};

#[tokio::main]
async fn main() -> Result<(), kindling_client::ClientError> {
    let client = Client::new()?;

    let health = client.health().await?;
    println!("kindling daemon schema v{}", health.schema_version);

    let capsule = client
        .open_capsule(
            CapsuleType::Session,
            "investigate flaky test",
            ScopeIds::default(),
            None,
        )
        .await?;

    println!("opened capsule {}", capsule.id);

    Ok(())
}
```

## Keyed generic events

`Client::append_generic_event`, `Client::lookup_generic_event` and
`Client::forget_generic_event` use `GenericEventOptions` to set a deadline per
attempt (three seconds by default). An ambiguous append triggers one resend of
the same envelope and key. If the resend cannot confirm a receipt or conflict,
the caller receives `AppendEventError::Indeterminate` and can retry with the
same key. Lookup makes one attempt. Keyed appends never use the observation
spool. A `project_root` that can never be sent (empty, or containing NUL) fails
locally without connecting, with the error the daemon's `missing_project`
answer maps to: `RejectReason::InvalidEnvelope` with field `project` on append,
and `InvalidRequest` with code `missing_project` on lookup and forget.

Forget clears the payload and keeps the key reserved, so a later append under
that key returns `ConflictKind::Redacted`. A repeat forget returns the original
`redactedAt`. An ambiguous forget is sent once more; only `redacted` or
`notFound` settles it, and anything else returns
`ForgetEventError::Indeterminate`, after which forgetting the same key again is
safe. Forget is logical: residual bytes can remain in the database's free
pages and WAL, in backups and in earlier export bundles.

`Client::generic_event_support` reads the daemon's advertised limits. A 0.5
daemon advertises `generic-event@1`; a 0.4 daemon advertises nothing, and the
call returns `None`.

A receipt means the row survives a crash of any process, and a power loss on a
local disk that honours cache flushes. On macOS the power-loss part holds only
while every process writing the project database is kindling 0.5 or later,
because 0.4 checkpoints with a plain `fsync`, so stop 0.4 hooks and daemons when
you upgrade. Network filesystems, and other tools that checkpoint the database
without `checkpoint_fullfsync`, are not covered.

For keyed events, treat `ClientConfig::project_root` as an opaque routing
string (see [Project root](#project-root)): one logical project must send
byte-identical bytes every time, because a lookup under a different root
reaches a different database and returns `notFound`. See
[Keyed generic events](../../docs/integrations.md#keyed-generic-events-rust)
for the full guidance.

## Which daemon answered

Every 0.5 daemon response carries an `X-Kindling-Instance` header naming the
daemon lifetime that sent it. The client records it when the response head
arrives, in one record shared by every clone. `Client::daemon_observation()`
returns a `DaemonObservation`: the last `DaemonInstance` seen and a generation
that rises whenever a different daemon answers, or one that sends no valid
header (an unknown identity never equals another). A request that got no
response records nothing. `Client::generic_event_support_observed()` returns
the support answer with the observation of that same response, so an answer
can be tied to the daemon that gave it even while other requests record newer
ones. Instance ids are opaque: compare them for equality only. Knowing which
daemon answered says nothing about its settings or capabilities.

## Timeouts

Each call is bounded. `ClientConfig::connect_timeout` (default 1 s) covers reaching or auto-spawning the daemon, including spawn and setup-file reads. Those blocking steps run on Tokio's blocking pool under the same budget, so a caller's timer can fire while one is stuck; a step already running may finish in the background. Spawn diagnostics are written best-effort and may finish after the call. The request timeout (default 30 s) covers the exchange after connecting. A daemon that accepts the connection but never answers makes the call fail with `ClientError::Http` instead of hanging, and `SpooledClient` spools the observation. On a latency-sensitive path, set a tighter budget:

A short-lived caller that must exit by a hard wall-clock deadline must tear down its runtime with `shutdown_background` or `shutdown_timeout`: dropping a Tokio runtime waits for started blocking tasks.

```rust
use std::time::Duration;

let client = kindling_client::Client::new()?.with_request_timeout(Duration::from_secs(3));
```

## Session-start context

`Client::session_start_context(max_results)` returns the daemon-built Markdown a Claude Code SessionStart hook injects: pinned items, then recent activity. `Client::session_start_context_with` takes `SessionStartContextOptions` for the same request with options. Set `source` to the SessionStart `source`: with `"compact"` or `"resume"` the block also ends with a `## Session Summary` section holding the latest session summary. Any other value gives the same output as no source.

```rust
use kindling_client::SessionStartContextOptions;

let opts = SessionStartContextOptions::default().max_results(10).source("compact");
let markdown = client.session_start_context_with(&opts).await?;
```

A daemon started by an older `kindling` ignores `source` and returns the block without the summary until it is restarted.

## Project root

The daemon keeps one database per project and picks it by hashing `ClientConfig::project_root` byte for byte. `ClientConfig::defaults()` (used by `Client::new()`) sets it to the raw current directory, so a client started in a repository subdirectory gets that subdirectory's own database.

To share the database the Claude Code hooks and the `kindling` CLI use, build the config with `ClientConfig::for_cwd()`, or resolve a directory yourself with `resolve_project_root`:

```rust
use kindling_client::{resolve_project_root, Client, ClientConfig};

let client = Client::with_config(ClientConfig::for_cwd()?);
let root = resolve_project_root("/work/repo/src"); // the repository's root
```

The rule, highest precedence first:

1. `KINDLING_REPO_ROOT`, when the directory is that path or inside it (compared lexically, by whole component). The variable's value is used as given.
2. `git rev-parse --show-toplevel`, as git prints it.
3. The canonical directory: `..` is resolved lexically, then symlinks and junctions are followed. When the path cannot be resolved (it does not exist, or a mapped drive is offline), the lexical path is used. On Windows the `\\?\` prefix of a drive or UNC path is removed; other verbatim forms use the lexical path.

`resolve_project_root` runs `git` once per call. `defaults()` keeps the raw directory so existing callers keep their databases.

## Context scope

`session_start_context` and `pre_compact_context` return the daemon's formatted injection context, filtered on `{ repoId: <project root> }`. To read the whole project database instead, whatever `repoId` its rows carry (as the Claude Code hooks do), pass an empty scope:

```rust
use kindling_client::{ScopeIds, SessionStartContextOptions};

let options = SessionStartContextOptions::default()
    .max_results(10)
    .scope_ids(ScopeIds::default());
let markdown = client.session_start_context_with(&options).await?;
```

`PreCompactContextOptions` and `pre_compact_context_with` do the same for pre-compact context.

## When to use this crate

Use `kindling-client` when you want:

- Daemon-backed access to kindling.
- Safe concurrent integration from multiple tools.
- A lightweight SDK without pulling in SQLite directly.
- Domain types re-exported from one crate.

For embedded, single-process usage, use [`kindling-service`](https://crates.io/crates/kindling-service) instead.

## How it fits into kindling

`kindling-client` talks to the daemon you start with `kindling serve` (from the [`kindling`](https://crates.io/crates/kindling) binary). The daemon owns the local SQLite store and keeps access safe when several tools touch the same project memory at once.

## Documentation

Full docs: **[docs.eddacraft.ai/kindling](https://docs.eddacraft.ai/kindling/overview)**

Relevant guides:

- [Core concepts](https://docs.eddacraft.ai/kindling/concepts/capsules)
- [Writing adapters](https://docs.eddacraft.ai/kindling/adapters/custom)
- [Configuration](https://docs.eddacraft.ai/kindling/reference/config)

## Licence

Apache-2.0
