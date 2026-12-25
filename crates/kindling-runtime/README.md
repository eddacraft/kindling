# kindling-runtime

The **anvil-first integration facade** for [kindling](https://github.com/eddacraft/kindling):
one Cargo dependency that bundles daemon startup, client wiring, and durable
emit, so a Rust downstream needs **one binary** and gets **daemon semantics**
without a separate `kindling` CLI install.

It composes the existing crates — it does not fork their wire shapes:

- [`kindling-client`](https://docs.rs/kindling-client) for the HTTP-over-UDS surface
- the opt-in `spool` layer for durable emit (`SpooledClient`)
- [`kindling-server`](https://docs.rs/kindling-server) started in-process on a tokio task
- [`kindling-types`](https://docs.rs/kindling-types) re-exported as `kindling_runtime::types`

kindling is **mechanism, not policy**: the runtime owns process lifecycle and
client wiring; it does not encode downstream governance.

## Choosing a local profile

The default runtime uses the standalone daemon protocol. Its project header
selects a store. Applications that require OS peer checks and registered
scopes must use a separate, restricted embedded profile. They must supply
their own private state directory and authorisation policy. An unavailable
restricted endpoint must never trigger a fallback to the standalone daemon.

### Restricted embedded events

Enable the optional `restricted` feature on a version that includes it.
It works with default features disabled. Give `RestrictedRuntime::start`
an **existing absolute path to a dedicated private directory** and a snapshot
or live view of your owner-local registry. On Unix the directory must belong
to the effective user and grant no group or other access. On Windows provision
a private directory on a local volume with an owner-only ACL. The host protects
the directory, its ancestors and the registry. Processes running as the same
OS account are trusted.

```rust,ignore
use kindling_runtime::{RestrictedRuntime, RestrictedScope};

let pair = RestrictedScope::Pair { repository, worktree };
let runtime = RestrictedRuntime::start(&home, pair, move |requested| {
    // Return None for every scope the host has not authorised.
    registry.get(&requested).cloned()
}).await?;
let limits = runtime.generic_event_support().await?;
let receipt = runtime.append_generic_event(&event, &options).await?;
runtime.shutdown().await?;
```

Each pair contains two non-zero 16-byte identifiers. Supply a stable, unique
project string per scope (1–1024 UTF-8 bytes, no NUL). The owner's callback
runs synchronously on every connection and must be fast and non-blocking.
The attaching process must resolve the same mapping. An attach cannot grant
itself another scope. Revocation takes effect on the next connection, including
a retry. Already admitted work may finish. A separate handle and an explicit
registry entry are required for `RestrictedScope::Profile`. The host decides
what that scope may contain.

Unix verifies the peer UID on both ends. Windows uses a local byte pipe with
an owner-only ACL and checks the connected pipe's owner and permissions.
Only health, direct keyed append and lookup are available. There is no spool,
external spawn or TCP fallback. Event metadata never selects the store.
Only the starting handle owns shutdown. Call `shutdown().await` before
restarting. Dropping the owner requests shutdown asynchronously.

## Quickstart

```toml
[dependencies]
kindling-runtime = "0.5" # default features: client + spool + embedded-daemon
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

```rust,no_run
use kindling_runtime::{Runtime, RuntimeConfig};
use kindling_runtime::types::{ObservationInput, ObservationKind, ScopeIds};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Embedded daemon (default), durable spooled emit, default ~/.kindling home.
    // Attaches to a daemon already listening on the socket; otherwise starts one
    // in-process — no `kindling` on PATH required.
    let runtime = Runtime::start(RuntimeConfig::embedded("/path/to/my/project")).await?;

    let input = ObservationInput {
        id: None,
        kind: ObservationKind::Message,
        content: "gate evaluated: pass".to_string(),
        provenance: None,
        ts: None,
        scope_ids: ScopeIds::default(),
        redacted: None,
    };

    // Durable append: reaches the daemon, or buffers to the spool on outage and
    // drains on the next successful append / flush.
    runtime
        .spooled_client()
        .append_observation(input, None, None)
        .await?;

    runtime.shutdown().await?;
    Ok(())
}
```

## Attach-or-start

`Runtime::start` never pre-emptively starts a daemon. It builds a client for the
configured socket; the client only spawns when the socket does not answer. So if
a daemon (the CLI, a Claude Code hook, or another runtime) is already listening
on the same socket, the runtime **attaches** to it. Use
`runtime.spawned_embedded_daemon()` to tell whether this process started the
daemon (`true`) or attached to an existing one (`false`).

`SpawnStrategy` selects what happens when a spawn is actually required:

| Strategy             | Behaviour                                          | Feature           |
| -------------------- | -------------------------------------------------- | ----------------- |
| `Embedded` (default) | start `kindling-server` in-process on a tokio task | `embedded-daemon` |
| `External`           | exec `$KINDLING_BIN`, else `kindling` on `PATH`    | `external-spawn`  |
| `AttachOnly`         | never spawn — attach to a running daemon or error  | (always)          |

## Request timeout

Each request the runtime's client sends has a time budget. The default is 30
seconds (`kindling_runtime::DEFAULT_REQUEST_TIMEOUT`). A caller on a
latency-sensitive path, such as a tool-call hook, can set a shorter one:

```rust,no_run
use std::time::Duration;
use kindling_runtime::{Runtime, RuntimeConfig};

async fn start() -> Result<Runtime, kindling_runtime::RuntimeError> {
    let config = RuntimeConfig::embedded("/path/to/my/project")
        .with_request_timeout(Duration::from_secs(3));
    Runtime::start(config).await
}
```

One budget covers every operation: the start-up health probe, every
`runtime.client()` call, and every `runtime.spooled_client()` delivery and
flush. It applies once the daemon has accepted the connection; reaching or
starting the daemon has its own 5 second budget. A timed-out request returns
`ClientError::Http`.

A short budget has two trade-offs:

- **More spooled appends.** A timed-out append through `spooled_client()` is
  treated as a connectivity failure and written to the spool for later replay.
- **A write can commit after the client gave up.** Under SQLite lock contention
  the daemon waits up to 5 seconds for the lock, so a write can still commit
  after a shorter budget expired. Replay is deduplicated by observation id, so
  the spooled copy is not stored twice. Through the plain `client()`, the call
  returns an error although the write may have been stored.

## Keyed generic events

`Runtime` appends, looks up and forgets keyed generic events with the same
methods and errors as `kindling-client`:

```rust,no_run
use kindling_runtime::{GenericEvent, GenericEventOptions, Runtime, ScopeIds};

async fn record(runtime: &Runtime) -> Result<(), Box<dyn std::error::Error>> {
    let event = GenericEvent {
        envelope_version: 1,
        schema_name: "example.audit".into(),
        schema_version: 1,
        key: "run-42".into(),
        scope_ids: ScopeIds::default(),
        payload: br#"{"result":"pass"}"#.to_vec(),
    };
    let receipt = runtime
        .append_generic_event(&event, &GenericEventOptions::default())
        .await?;
    assert_eq!(receipt.scope.project_id, runtime.project_id());
    Ok(())
}
```

- **Feature check.** Before its first write the runtime asks the daemon
  whether it supports `generic-event@1`. A daemon that does not (0.4.x)
  answers `Unsupported` and receives nothing. An event over the advertised
  limits is rejected without being sent. The runtime keeps the limits from a
  supported answer, including the start-up probe's, for the daemon instance
  that gave it, and checks writes against them with no extra call. Every
  daemon response names its instance (`X-Kindling-Instance`); once a
  different daemon has answered, the next keyed write asks again, once. A
  replacement is noticed from its first response, usually that of a write,
  whose result is returned unchanged. Before the runtime rejects a write
  because of a kept limit, it also asks again, so a daemon that now allows
  the write receives it. A daemon that sends no instance header (0.4.x)
  costs one health call per keyed write, and a switch between two such
  daemons cannot be seen.
- **No spool.** These methods never use the spool: a failure is returned, never
  buffered.
- **Settings.** `RuntimeConfig::generic_events` (`GenericEventSettings`) sets
  the project quota and low-disk floor for the embedded daemon the runtime
  starts (`SpawnStrategy::Embedded`), for every project that daemon serves. A
  daemon started by `SpawnStrategy::External` does not receive them. A runtime that attaches to a daemon
  started elsewhere cannot change them. `runtime.generic_event_support()`
  returns the daemon's limits and `settings_applied`: true when the answer came
  from the runtime's own embedded daemon (its instance id matches), or when
  the daemon advertises the requested quota and no floor was requested (a
  floor cannot be compared). Which daemon answered says nothing else about
  its settings.
- **Dedicated home.** Build the runtime with `RuntimeConfig::with_home`, so a
  0.4 daemon that a Claude Code hook started on the default socket cannot
  answer first and leave generic events `Unsupported`.
- **Project root.** kindling only hashes `project_root` to pick the project
  database; it never parses it or uses it as a path. Any stable, non-empty,
  visible-ASCII identifier works, but one logical project must send
  byte-identical bytes every time. `/repo` and `/repo/`, a symlink and its
  target, or macOS `/var/…` and `/private/var/…` reach different databases, and
  a lookup there returns `notFound`. Canonicalise filesystem paths before you
  send them, and assert `receipt.scope.project_id == runtime.project_id()` in
  tests, as the example does.

A receipt means the row survives a crash of any process, and a power loss on a
local disk that honours cache flushes. On macOS the power-loss part holds only
while every process writing the project database is kindling 0.5 or later,
because 0.4 checkpoints with a plain `fsync`, so stop 0.4 hooks and daemons when
you upgrade. Network filesystems, and other tools that checkpoint the database
without `checkpoint_fullfsync`, are not covered. See
[Keyed generic events](../../docs/integrations.md#keyed-generic-events-rust)
for secrets and forget.

## Shutdown

`runtime.shutdown()` stops an embedded daemon the runtime started and leaves an
attached one running. With `SpawnStrategy::Embedded` it first stops the
embedded spawner, so a clone of `runtime.client()` cannot start a daemon nobody
owns. A daemon started by `SpawnStrategy::External` is a separate process the
runtime never owned: `shutdown` does not stop it, and a clone of the client can
still start one. Then it asks the daemon to
stop and waits for in-flight requests and keyed work to finish, up to
`RuntimeConfig::with_shutdown_timeout` (default 10 seconds,
`DEFAULT_SHUTDOWN_TIMEOUT`). If the wait runs out, the daemon is aborted and
`shutdown` returns `RuntimeError::ShutdownTimedOut`: keyed work it had accepted
may still be running. The timeout bounds the whole call: `shutdown` does not
wait for the aborted daemon task to unwind. A task busy in synchronous work
stops at its next `.await`, and the daemon releases its socket and lock once
the work it had accepted finishes.

If the embedded daemon task ended with an error, `shutdown` returns
`RuntimeError::DaemonFailed` with the daemon's `kindling_server::ServerError`;
if it panicked, `RuntimeError::DaemonPanicked` with the panic message. The task
may have ended before `shutdown` was called, for example when the daemon could
not bind its socket. A daemon that lost the startup race to another daemon is
not an error: the runtime attached to that daemon instead.

## Feature flags

| Feature           | Default | Pulls                           | Purpose                               |
| ----------------- | ------- | ------------------------------- | ------------------------------------- |
| `client`          | yes     | `kindling-client`               | HTTP client surface                   |
| `spool`           | yes     | `kindling-client/spool`         | `SpooledClient` as primary API        |
| `embedded-daemon` | yes     | `kindling-server`               | in-process `serve()`                  |
| `external-spawn`  | no      | —                               | fall back to `kindling` on PATH       |
| `restricted`      | no      | `embedded-daemon` and local IPC | registered, owner-only event channels |

To trim binary size (drop the embedded server + store), disable default features
and opt back into only what you need:

```toml
kindling-runtime = { version = "0.5", default-features = false, features = [
  "client",
  "spool",
  "external-spawn",
] }
```

## License

Apache-2.0
