# Changelog

Customer- and integrator-relevant changes to kindling are documented here. For
implementation detail, maintenance, architecture and delivery evidence, see
[Engineering History](./ENGINEERING-HISTORY.md).

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

**Distribution:** kindling is Rust-canonical and ships via Cargo, Homebrew,
the installer and GitHub Release assets (including the editor VSIX). npm
packages from the retired TypeScript engine are deprecated; npm distribution
ended with v0.4.0.

## [Unreleased]

### Added

- Rust applications can opt into `kindling-runtime`'s `restricted` feature
  to append and look up generic events over owner-only local IPC. Supply a
  dedicated private directory and a registry of authorised scopes. Existing
  clients and stores need no migration. [#710](https://github.com/eddacraft/kindling/issues/710)

## [0.5.1] - 2026-12-19

### Upgrade notes

Each of these is described in full with its change below.

- **Back up the database if you need old summary text.** The first writable open migrates to schema revision 10 and redacts the summary of every capsule that already holds a forgotten observation. This cannot be undone.
- **Rust crates: two source changes.** `SqliteKindlingStore::export_summaries` (`kindling-store`) takes a new `include_redacted` argument, and `kindling_server::ApiError` is now `#[non_exhaustive]`, so an exhaustive `match` needs a `_ =>` arm. `Runtime::shutdown` (`kindling-runtime`) now reports a daemon that failed or panicked, and the keyed generic-event methods report an unusable project root as a local error instead of `Unavailable`.
- **Rust crates: a C compiler is needed to build `kindling-client` and `kindling-server` from source,** because the loopback TLS transport now uses `aws-lc-rs`. `aarch64-pc-windows-msvc` needs `clang-cl`. The prebuilt binaries are unaffected.
- **A `--socket` path must be at least 11 bytes shorter than the operating system's Unix socket path limit.**
- **Closing a capsule with `generateSummary: true` and no `summaryContent` now stores a closing digest** instead of nothing.
- **The hook warning for an unreadable Bash result has new wording.** Update anything that matches the old text in Claude Code's debug log.

### Added

- **Hook-captured observations and session capsules now carry a `scopeIds.agentId` naming the agent that made them.** Claude Code captures are tagged `claude`; later agents reuse the field so memory from different harnesses in one project stays distinguishable. `kindling hook` and the `kindling-hook` symlink accept an `--agent <name>` selector, defaulting to `claude`, which later agent integrations will use; an unknown or missing name captures nothing and the hook still exits 0.
- **Claude Code sessions now leave a summary when they end (#348).** Nothing wrote a summary for a Claude Code session, because Claude Code's `SessionEnd` payload carries none, so the current summary and the summary injected on resume and after compaction were always empty. Closing a capsule with `generateSummary: true` and no `summaryContent` now stores a **closing digest**: a fixed-format, model-free list of the capsule's files touched, failed commands, errors, recent prompts and subagent results, built from its own observations. Secrets, URL credentials and command variable values are masked as when observations are stored, the text is at most 4,000 characters (when space runs out a section keeps its newest entries), the same observations always give the same text, `evidenceRefs` names the observations it quotes, and `confidence` is `0.5`. Nothing is stored for a capsule with nothing to list, and a capsule that holds a forgotten observation gets a `[redacted]` digest (#365). The `SessionEnd` hook now always asks for a summary; a `summary` in its payload is still stored as given. See [the retrieval contract](docs/retrieval-contract.md#tier-2-current-summary-non-evictable).
  - **Upgrade note:** `PATCH /v1/capsules/{id}/close` (and `closeCapsule`, `CloseCapsuleOptions`, `CloseCapsuleBody`) with `generateSummary: true` and no `summaryContent` used to store nothing; it now stores the digest. Its `confidence` is always `0.5`; a `confidence` you pass applies only to `summaryContent`. Pass `generateSummary: false` (the default) to close without a summary.

### Fixed

- **`kindling serve --socket` no longer changes the permissions of a directory you supplied (#515).** The daemon set the socket's parent directory to `0700` every time it started, so a socket in an existing shared directory such as `/tmp` failed to start, and a directory you own was silently narrowed. An existing directory now keeps its mode. The socket is still `0600`, and no other user can connect to it while the daemon starts: it is bound in a private subdirectory and moved into place once it is `0600`. The kindling home and any directory the daemon creates are still `0700`. The private bind path is up to 11 bytes longer than the socket path, so a socket path within 11 bytes of the operating system's Unix socket path limit (about 104 to 108 bytes) no longer works; use a shorter path. See SECURITY.md.
- **Forgetting an observation now also forgets the summaries that may restate it (#365).** A capsule's summary can repeat what its observations said, so after `forget` the text could still come back as the current summary, a search hit, a pinned summary, or the summary injected at session start, resume and pre-compact. Now the summary of every capsule that holds a forgotten observation is redacted: its content becomes `[redacted]`, it leaves the summary search index, and retrieval and context skip it. The current summary falls back to the newest summary that is not redacted, unless the redacted summary is pinned: then the current summary is left empty, as for any pinned current summary. This also applies to a summary written after the forget, and to one whose capsule gains a forgotten observation through an import. Export leaves redacted summaries out unless redacted rows are included, as for observations. A summary of a different capsule that repeats the text is not redacted; see [the retrieval contract](docs/retrieval-contract.md#summaries-of-forgotten-observations).
- **API request bodies sent as a JSON array are now rejected (#301).** Previously the daemon read an array body by position, so `["needle", {"sessionId": "s1"}]` was accepted on `/v1/retrieve` as `{ "query": "needle", "scopeIds": … }`, and `["observation", "<id>"]` on `/v1/pins` created a pin. The v1 routes now answer an array body with 422, like any other non-object body, and the keyed generic-event routes with `400 invalid_envelope`. Send every request body as a JSON object.
- **The hook warning for an unreadable Bash result no longer calls it wrong-typed (#597).** When a Bash result could not be read (#511), the Claude Code hooks reported it on stderr as `ignored field(s) with an unexpected type: tool_response`, although its type was fine. The line now reads `[kindling] <Hook> warning: ignored field(s) that could not be read: …` for both cases: a known field with an unexpected type and a Bash result kindling cannot hold. Anything that matches the old wording in Claude Code's debug log needs updating.
- **An empty pin note or empty pinned content now gets its fallback in injected context (#537).** The Claude Code SessionStart and PreCompact context rendered a pin with an empty note as `- ****:` and a pin whose target content was empty as `- **label**: ` with nothing after it. They now render as a missing note or missing content does: the label `Pin`, and `(no content)`. A note or content of only whitespace is still shown as written.
- **`kindling pin` and `kindling search` no longer print an empty `Note:` line (#652).** When a pin's stored note was empty, both commands printed `Note:` with nothing after it. They now omit the line, as they do for a pin with no note, matching the injected context. `kindling list pins` already did this. JSON output is unchanged.
- **A Bash command run through `env` with an option operand now records the right executable (#541).** The Claude Code hooks record the executable of each Bash command as the observation's `command` provenance. For `env -u NAME cmd`, `env -C DIR cmd`, `env -P PATH cmd`, `env -a NAME cmd` and the long forms (`--unset NAME`, `--chdir=DIR`, …), kindling recorded the option's operand (`NAME`, `DIR`) instead of `cmd`; it now records `cmd`. Where the executable cannot be placed with certainty, as with `env -S 'cmd args'` (`--split-string`), an unknown or abbreviated `env` option, an option missing its operand, or `env` given options but no command before a `|`, `&&` or `;` (`env -u NAME | grep …` used to record `grep`), no `command` provenance is recorded instead of a wrong one. Observations captured before this release keep the value they were stored with.
- **The service records the right executable for an `env` command with an option operand (#653).** When an observation reaches the daemon or the embedded service with a full command line in its `command` or `cmd` provenance, kindling keeps only the executable. For `env -u NAME cmd`, `env -C DIR cmd` and the other `env` forms fixed for the hooks in #541, it kept the option's operand (`NAME`, `DIR`) instead of `cmd`; it now keeps `cmd`, and where the executable cannot be placed with certainty (`env -S`, an unknown `env` option, a missing operand, or `env` given options or assignments but no command before a `|`, `&&` or `;`) it drops the `command` provenance instead of keeping a wrong value. Claude Code hook captures were not affected, because the hooks already send the executable alone. Observations stored before this release keep their value.
- **A tool call is no longer dropped when its result cannot be read (#511, #601).** A valid tool result that kindling cannot hold in memory, such as JSON nested more than 128 levels deep, a number out of range or a lone surrogate escape, made the Claude Code hooks discard the whole PostToolUse event. Only Bash's result is captured, so for any other tool such a result is now left out quietly and the tool's inputs are captured as usual. A Bash result that cannot be read is ignored and named in a `[kindling] <Hook> warning:` line on stderr; the command is still captured, without its output.
- **A database path that goes through a directory symlink now opens (#468).** `KINDLING_HOME` or `KINDLING_DB_PATH` that passes through a linked directory (a linked home or dotfile directory, macOS `/var` → `/private/var`) no longer fails with "unable to open database file". A symlink as the database file itself is still refused. A capture that first opens a project is no longer queued behind the daemon closing abandoned capsules from that open.
- **Abandoned-capsule recovery no longer ties up the daemon's database threads while it waits (#518).** A recovery pass queued behind a capture used to hold one of the daemon's blocking threads until the capture finished, so a busy daemon could stall reads and writes behind it. It now waits without holding a thread.
- **Cancelling an embedded runtime's shutdown no longer detaches its daemon task (#519).** If the future returned by `Runtime::shutdown` was dropped before the embedded daemon stopped (for example by an outer `tokio::time::timeout` or `select!`), the runtime dropped its handle to the daemon task partway through stopping it. The runtime now keeps that handle until the daemon has stopped: the daemon, already asked to stop, keeps draining until it exits on its own, and the runtime starts no new one.
- **An embedded runtime's shutdown now returns within its timeout (#507).** `Runtime::shutdown` waited up to `RuntimeConfig::with_shutdown_timeout` for the embedded daemon to stop and then aborted it, but it then waited, without a limit, for the aborted task to finish. A daemon task busy in synchronous work cannot be cancelled until it next yields, so `shutdown` could run well past its timeout. It now returns `RuntimeError::ShutdownTimedOut` as soon as the timeout expires, without waiting for the aborted task. The task stops at its next `.await`, and the daemon releases its socket and lock once the work it had accepted finishes.
- **An embedded runtime's shutdown now reports a daemon that failed or panicked (#513).** `Runtime::shutdown` returned `Ok(())` whenever the embedded daemon task had finished, and discarded how it finished. A daemon that could not bind its socket or write its PID file, whose serve loop failed, or that panicked looked like a clean stop. `shutdown` now returns the new `RuntimeError::DaemonFailed`, carrying the daemon's `kindling_server::ServerError`, or the new `RuntimeError::DaemonPanicked`, carrying the panic message. In both cases the daemon has stopped. A daemon that lost the startup race to another daemon is still `Ok`, because the runtime attached to that daemon instead. Code that treats any error from `shutdown` as fatal now sees these failures. `RuntimeError` is `#[non_exhaustive]`, so existing matches still compile.
- **A cancelled daemon keeps its lock until its database work finishes (#520).** When the future running the daemon was dropped before it finished stopping (an outer `tokio::time::timeout` or `select!` around `kindling_server::serve`, or `kindling-runtime` aborting its embedded daemon after the shutdown bound), the daemon released its lock and PID file at once, while database work it had already accepted could still be writing. A new daemon could then start on the same database under it. The daemon now stops accepting requests as soon as it is cancelled, and keeps its lock, PID file and socket or port file until that work finishes. A daemon started again in the same process meanwhile gets `AlreadyRunning` until then.
- **No yanked dependencies in the published lockfile.** The 0.5.0 crates
  shipped a `Cargo.lock` pinning four versions already yanked on crates.io, so
  `cargo install --locked` printed warnings. `pin-project-lite` moves from
  0.2.17 to 0.2.19 (the serde family was already updated), and
  `scripts/publish.sh` now refuses to publish or dry-run while the lockfile
  pins a yanked version ([#584](https://github.com/eddacraft/kindling/issues/584)).
- **Keyed generic events report an unusable project root as a local error (#538).** When `ClientConfig::project_root` was empty or contained a NUL byte, `Client::append_generic_event`, `lookup_generic_event` and `forget_generic_event` returned `Unavailable` ("HTTP request could not be built"), so a configuration mistake looked like a daemon outage that a caller might keep retrying. They now fail before connecting with the same error the daemon gives a request without a usable project header: `AppendEventError::RejectedPayload(RejectReason::InvalidEnvelope { field: "project", .. })` on append, and `LookupEventError::InvalidRequest` / `ForgetEventError::InvalidRequest` with code `missing_project` on lookup and forget. `kindling-runtime`'s keyed methods pass these errors through; its append and forget first check the daemon's limits, using the saved ones while they are still valid, and report `Unavailable` only if they must fetch the limits again and cannot reach the daemon. Code that matched `Unavailable` for this case should match these instead.
- **The Rust client caps how much of a daemon response it buffers (#512).** `kindling-client` read every response body into memory with no size limit, so a misbehaving or impostor daemon could grow the caller's memory without bound. It now buffers at most 64 MiB of one response. A response that declares a larger `Content-Length` fails before its body is read, and a chunked body fails as soon as it streams past the limit. Either way the call returns `ClientError::Http("response body exceeds the 67108864-byte limit")`, which the spool treats as a connectivity failure and retries. The daemon's real responses are far smaller, so normal use is unaffected. The limit is internal: there is no new API or setting.

### Changed

- **The loopback TLS transport uses aws-lc-rs and prefers post-quantum key exchange (#696).** The TCP transport, which is the default on Windows (Unix sockets carry no TLS), used rustls's `ring` provider. rustls 0.23.48 deprecated that provider because it has no post-quantum key exchange. `kindling-client` and `kindling-server` now use the `aws-lc-rs` provider, chosen inside kindling so an embedding process cannot change it. They offer hybrid post-quantum `X25519MLKEM768` first, with X25519 and P-256 as fallbacks, so a 0.5.0 daemon or client still connects over X25519. The connection is TLS 1.3 only, and the daemon's per-run certificate is ECDSA P-256. The `kindling-tls-v1` credentials file is unchanged.
  - **Upgrade note (Rust crates):** `kindling-client` and `kindling-server` no longer link `ring`. They link `aws-lc-rs`, which builds the AWS-LC C library through `aws-lc-sys`, so building them from source needs a C compiler. An `aarch64-pc-windows-msvc` build needs `clang-cl` in particular (Visual Studio's "C++ Clang Compiler for Windows" component provides it). CMake, Go and bindgen are not needed, and an x86_64 Windows build without NASM installed uses AWS-LC's prebuilt NASM objects. A program that already uses `aws-lc-rs` with rustls no longer gets a second provider, so rustls can again select its process default provider from crate features.
- **Schema revision 10 (#365).** The database gains a `summaries.redacted` column and triggers that redact summaries when an observation is forgotten. `PRAGMA user_version` stays at 6, so 0.4 and 0.5 binaries still open the database, and their own `forget` calls redact summaries too, because the triggers live in the database. `/v1/health` reports `schemaRevision` 10; the wire `schemaVersion` stays 6.
  - **Upgrade note:** the first writable open after upgrading migrates the database once. It redacts the summary of every capsule that already holds a forgotten observation, so a summary you saw before the upgrade may now read `[redacted]`. This cannot be undone. Take a copy of the database first if you need the old text. In Rust, `SqliteKindlingStore::export_summaries` gains an `include_redacted` argument.

- **API extractor rejections now return the JSON error body (#677).** A v1 request the daemon could not read before it reached the handler (a non-JSON `Content-Type`, malformed JSON, a body of the wrong shape, a body over the size limit, or a malformed query on `GET /v1/capsules/open`) was answered in `text/plain` with axum's message. It now gets `Content-Type: application/json` and `{ "error": "<message>" }`, like every other v1 error, with the same status as before (415, 400, 422 or 413). The keyed generic-event error bodies and the 401, 404, 405, 408 and 503 responses are unchanged.
  - **Integrator note:** read the message from the `error` field; a client that also handles a `text/plain` body keeps working with older daemons, as the Rust and TypeScript clients do.
  - **Library note:** `kindling_server::ApiError` is now `#[non_exhaustive]`; add a `_ =>` arm to exhaustive matches.

## [0.5.0] - 2026-12-12

### Upgrade notes

These apply to keyed generic events (`generic-event@1`). Other upgrade actions are listed with their changes below.

- **Restart the daemon after upgrading.** A 0.4 daemon already running on the socket keeps serving ordinary requests, but keyed generic events return `Unsupported` until it is restarted on 0.5.
- **0.4 cannot see generic events.** A 0.4 binary can still open a database 0.5 has written, but it does not see generic events, and its exports leave them out. A project that holds generic events exports a `"2.0"` bundle, which 0.4 refuses to import.
- **On macOS, stop 0.4 hooks and daemons.** A 0.4 process writing the same project database checkpoints with a plain `fsync`, so a receipt's power-loss guarantee holds only once every process writing that database is 0.5 or later. Update the Claude Code plugin with the binary, and restart any daemon an older binary started.
- **Read the schema revision from `schema_migrations`.** `PRAGMA user_version` stays at 6 so 0.4 can still open the database. The revision is `MAX(schema_migrations.version)` (9), also reported as `schemaRevision` in `/v1/health`.
- **Send a canonical `project_root`.** kindling hashes the project root byte for byte to pick the database. `/repo` and `/repo/`, a symlink and its target, or macOS `/var/…` and `/private/var/…` reach different databases, where a lookup returns `notFound`. See [Keyed generic events](docs/integrations.md#keyed-generic-events-rust).

### Added

- **Read-only release evidence preflight (proposed process hardening).**
  `scripts/release.mjs` (dependency-free Node, run with
  `node scripts/release.mjs preflight`) checks a candidate's full
  immutable SHA and version against an external local evidence manifest: an
  optional manual seven-target rehearsal build, ext4 gate, exact-SHA APFS
  report, the ordinary Rust/TypeScript/schema/VSIX/release-doc checks, a
  packaged-crate commit/restart/lookup round-trip, the manual publish dry-run,
  final-commit failpoint matrix, plugin/upgrade/docs qualification, explicit
  human security dispositions, and the maintainer's candidate-specific
  owner authorization. Missing, stale, skipped, blocked, or wrong-candidate
  evidence fails closed. Duplicate JSON keys and non-integer
  `schema_version` values are rejected. It never builds, installs, fetches,
  publishes, or executes commands from evidence; tag, GitHub Release,
  crates.io and Homebrew publication, and post-publish clean installs remain
  manual. Output is explicitly **structurally valid/unverified**, not
  independently observed truth or release clearance. The owner must accept
  the process PR before adoption.

- **Published OpenCode and PocketFlow adapter fixtures (KINTEG-007).** `fixtures/hook-payloads/opencode.json` and `pocketflow.json`, with matching package copies and dedicated `@eddacraft/kindling/fixtures/opencode` and `@eddacraft/kindling/fixtures/pocketflow` exports, complete the adapter-fixture set. OpenCode cases run through `mapEvent`; PocketFlow cases run through the real `KindlingNode`/`KindlingFlow` lifecycle against a fake client. The consumer suite loads all three families, validates observation kinds and scopes, and round-trips them. The existing export-bundle compatibility guarantee remains in `docs/data-model.md`.

- `kindling wrap -- <command>` runs a command, streams its output, and preserves its exit code. It records the command, exit code and bounded stdout/stderr as a searchable command observation.
- `kindling search` accepts `--kind`, `--after` and `--before` to narrow ranked results by observation kind and time.
- Added daemon append, lookup and forget routes for keyed generic events and Rust client methods with per-attempt deadlines. An ambiguous append retries the same key once and reports an indeterminate outcome if the daemon cannot confirm it. Forget is idempotent, keeps the key reserved and re-sends once after an ambiguous result. It is logical: it does not erase residual bytes.
- **The daemon advertises `generic-event@1` (KINTEG-015d).** `GET /v1/health` lists the feature with its limits and the configured project quota, so `Client::generic_event_support`, `Runtime::generic_event_support` and the thin TypeScript client see it in a release build. The temporary, non-default `test-advertise` feature of `kindling-server` is removed.
- **`kindling-runtime` keyed generic events (KINTEG-015d).** `Runtime` gains `append_generic_event`, `lookup_generic_event` and `forget_generic_event`, with the client's signatures and errors. Before its first write the runtime checks that the daemon supports the feature: a daemon that does not answers `Unsupported` and receives nothing. An event over the daemon's advertised limits is rejected without being sent; before rejecting one on limits it learned earlier, the runtime asks the daemon again. These methods never use the spool. `Runtime::generic_event_support()` returns the daemon's limits and `settings_applied`, which says whether the new `RuntimeConfig::generic_events` settings (`GenericEventSettings`: project quota and low-disk floor) hold for that daemon. Settings apply only to an embedded daemon the runtime starts; an attached or externally started daemon keeps its own. `Runtime::project_id()` returns the project id that receipts carry.
  - **Behaviour change:** `Runtime::shutdown` now asks an embedded daemon to stop and waits for its in-flight requests and keyed work, instead of aborting it. The wait is bounded by `RuntimeConfig::with_shutdown_timeout` (default 10 s, `DEFAULT_SHUTDOWN_TIMEOUT`). If the bound expires, the daemon is aborted and `shutdown` returns `RuntimeError::ShutdownTimedOut`, because keyed work may still be running. After `shutdown`, a clone of `runtime.client()` can no longer start an embedded daemon. `SpawnStrategy::External` is unchanged: its daemon is a separate process that `shutdown` does not stop.
- **The runtime notices when a different daemon answers (KINTEG-016).** Every daemon response now carries an `X-Kindling-Instance` header naming the daemon lifetime that sent it: a random id per serve call, so an embedded daemon restarted in the same process gets a new one. `GET /v1/health` and `Capability` are unchanged. `kindling serve` writes the id to stderr when it is ready and when it exits, and `ServeHandle::instance_id()` gives an embedder its daemon's id. In `kindling-client`, `Client::daemon_observation()` returns the last instance seen and a generation that rises whenever a different daemon, or one that names none, answers; clones share it. `Client::generic_event_support_observed()` returns the support answer with the observation of that same response. `kindling-runtime` uses this: a stable daemon costs no health call before keyed writes (the start-up probe's answer is reused), the first keyed write after a different daemon has answered re-checks `generic-event@1` support once, and `settings_applied` counts the runtime's own daemon only when that daemon gave the answer. A daemon that sends no header, such as 0.4.x, costs one health call per keyed write. Recovery, replay and receipts are unchanged.
- **`kindling-server` serve options and control (KINTEG-015d).** `serve_with_options(config, options, control)` starts the daemon with `ServeOptions`, whose `GenericEventServerSettings` sets the keyed generic-event project quota (advertised as `projectQuotaBytes`) and the low-disk floor (`None` keeps 64 MiB, `Some(0)` turns it off) for every project the daemon serves. `serve_control()` returns a `ServeControl` for the serve call and a `ServeHandle` whose `ready()` resolves once the daemon holds its lock and listener (or `false` if it never does), whose `is_ready()` reads that state without waiting, and whose `shutdown()` stops it. `serve(config)` is unchanged.
  - **Behaviour change:** when the daemon stops, including on idle shutdown, it now waits for in-flight requests and keyed database work to finish before it removes its socket or port file and releases its lock. After a shutdown request, connections still open after 5 seconds (`CONNECTION_DRAIN`) are no longer waited for; their in-flight work still is, and a request that arrives on one of them after that is refused with `503`.
- `kindling tui` browses local memory with editable search, pins first, and a wrapped, scrollable preview. Panels adapt to terminal width; press Esc or Ctrl-C to quit. Preview scrolling stops at the final page, and unsupported `--json` mode is rejected.
- `generic-event@1` wire types, `Capability.features` and `schemaRevision` fields, and golden digest/detector fixtures.
- **Search everything except a session (#347).** `kindling search --exclude-session <id>` (repeatable) leaves that session's observations and summaries out of the ranked results, so a search in the middle of a session can return what earlier sessions found instead of the commands just run. `/v1/retrieve` and `RetrieveOptions` accept the same list as `excludeSessionIds`, and the Rust and TypeScript clients pass it through. Pins and the current summary are still returned. Observations and summaries with no session id are never excluded. Without the option, results are unchanged. See [Excluding sessions](docs/retrieval-contract.md#excluding-sessions).
  - **Upgrade action (Rust crates, breaking; ships in 0.5.0):** `RetrieveOptions` and `ProviderSearchOptions` gain an `exclude_session_ids` field, so a struct literal that lists every field no longer compiles. Both structs now derive `Default`: end the literal with `..Default::default()`, which also covers fields added later. Or add `exclude_session_ids: Vec::new()`.
  - **Restart a running daemon after upgrading.** An older daemon ignores `excludeSessionIds` and returns unfiltered results until it is restarted on the new binary.
- **`kindling-runtime` can set the client's request timeout (#362).** `RuntimeConfig::with_request_timeout(Duration)` sets the time budget for every request the runtime sends: the start-up health probe, `runtime.client()` calls and `runtime.spooled_client()` deliveries. The default stays 30 seconds, also exported as `kindling_runtime::DEFAULT_REQUEST_TIMEOUT`. A short budget spools more appends, and under SQLite lock contention a write can still commit after the client gave up; replay is deduplicated by id. See the [crate README](crates/kindling-runtime/README.md#request-timeout).
- `generic-event@1` storage in the store and service: fully synced keyed append, lookup and logical forget, export bundle `"2.0"` and all-or-nothing import of generic events. A bundle without generic events is still `"1.0"` and unchanged.
  - **Upgrade action (Rust crates):** `ExportBundleOptions` gains `omit_generic_events`, `ExportDataset` gains `generic_events`, and `ImportResult` gains `generic_events`, `generic_events_redacted` and `generic_events_older_detector`. Code that builds any of them with a struct literal must set them (`false` / `None` / `0`). New public bundle types: `ExportedGenericEvent`, `GenericPayload` and `BUNDLE_VERSION_GENERIC` (`"2.0"`) in `kindling-service`.
  - `kindling browse` never embeds generic events or their payloads in its HTML.
- **The daemon closes Claude Code session capsules left open by a crash or a missed `SessionEnd` (#358).** A session capsule opened by the Claude Code hooks with no activity for 24 hours (no new observation in its session or attached to it, measured from when it opened) is closed in the background after the daemon first opens the project's database, and then hourly while the daemon runs. The sweep never delays a request. Capsules opened by the VS Code or OpenCode extensions, PocketFlow, the CLI or other SDK callers are never closed by recovery, however long they are idle; the intent `Claude Code session` is reserved for the hooks, so a capsule opened with it by any other caller is eligible. If a session carries on after its capsule was closed, its new observations are kept unattached, still scoped to the session and searchable, until the next SessionStart (resume or compaction) opens a new capsule. Before closing it, the daemon adds a note to the capsule saying when it was last active, so the close is explained. A live session is never closed because another one started, so several sessions in one project are safe. `openCapsules` in `kindling status` stops growing, and capsules already left open by older versions (including generated `session-<ms>` ids) are closed by the same rule. Set `KINDLING_ABANDONED_CAPSULE_HOURS` (whole hours) in the daemon's environment to change the threshold. SessionStart context leaves these notes out of recent activity; `kindling search` can still find them.

### Changed

- **Claude Code hook events are no longer lost when the daemon is unreachable (#346).** Before, a capture hook (tool use, tool failure, prompt, subagent stop) that could not reach the daemon logged an error and dropped its event. Now it writes the event, with secrets masked as the database would mask them, to the project's hook spool, `~/.kindling/projects/<project-hash>/hook-spool.ndjson`, and still exits 0. The next capture hook that reaches the daemon replays the spool first, in order. Each event is stored once, at the time it happened, and an event forgotten in the meantime stays forgotten. With a healthy daemon nothing is written to disk.
  - **How to check:** `kindling spool status` with no `--spool-path`, run in the project, now shows that project's hook spool: pending count, last error, and how many events were lost, dead-lettered, or dropped by retention (new `Dropped count:` line). `--spool-path` and `--json` work as before.
  - The spool keeps at most 8 MiB and 7 days of events. Until an event is replayed it sits in that file and `kindling forget` cannot reach it.
  - A capture hook now has one deadline, 4.5 seconds after it starts, half a second inside Claude Code's 5-second limit. Its requests (2 seconds each, down from 3), backlog replay (at most 1.5 seconds) and lock waits all end by then, and an event that runs out of time is spooled and replayed, not lost. File work can run past it: a hook that replays a backlog reads the whole spool file before and rewrites it after, which takes longer as the spool grows. On a busy 4-core machine with a full 8 MiB backlog, the first hooks after an outage took 2.2 to 3.9 seconds, and one took 5.5 seconds, long enough for Claude Code to kill it. The backlog survives that (the file is replaced in one step), but that hook's own event can be lost.
  - Session start, stop, session end and pre-compact are not spooled.
  - **Rust crates (additive):** `SpoolConfig::with_entry_sanitizer` rewrites each observation just before it is written to the spool (the hooks mask secrets with it), and `SpooledClient::spool_after_failure` spools without trying the daemon. `SpooledClient::append_observation_with_deadline` and `spool_after_failure_with_deadline` return by a deadline: requests stop 300 ms before it, and lock waits are capped at the time left. A replay answered `502`, `503` or `504` now stops the drain like an outage and is never counted toward dead-lettering, so an overloaded daemon can't dead-letter valid entries.
- **A directory reached through a symlink uses its real path's project database (#344).** Outside a git repository, the hooks, the CLI and the plugin's `/kindling:memory-*` commands now pick the project database from the directory's real (symlink-resolved) path. Before, the hooks hashed the path as typed, so the same directory opened through a symlink and through its real path split its memory across two databases. Git repositories and `KINDLING_REPO_ROOT` are unaffected: they keep the database they have today.
  - **Who is re-routed:** only directories outside a git repository and outside `KINDLING_REPO_ROOT` whose typed path differs from their real path. That covers directories reached through a symlink or a Windows junction; on Windows, a lower-case drive letter, 8.3 short names (`RUNNER~1`), `subst` drives and mapped network drives; and on macOS anything under `/tmp` or `/var` (they link to `/private/...`). Those sessions start on a new, empty database. The old database is left in place and is not migrated.
  - **Upgrade action:** upgrade the binary and the Claude Code plugin (0.1.4) together, or the memory commands and the hooks open different databases. To carry old memory across, find the old database from the path you used to open the project (`OLD`) and import it from the project directory: `kindling export old.json --db ~/.kindling/projects/$(printf %s "$OLD" | sha256sum | cut -c1-12)/kindling.db`, then `kindling import old.json` (use `shasum -a 256` on macOS).
  - With `KINDLING_REPO_ROOT` set, a working directory reached through a symlink can still miss the override, because that check compares paths as typed. This is unchanged.
  - **Rust crates:** `kindling_client::resolve_project_root(cwd)` is the rule the hooks and CLI use, and `ClientConfig::for_cwd()` builds a config with it. `ClientConfig::defaults()` still uses the raw current directory. See [Project root](crates/kindling-client/README.md#project-root).
  - The plugin's memory commands honour `KINDLING_REPO_ROOT` set to a filesystem root (`/` or `C:\`); before, they ignored it.
- **The VS Code extension saves into the same project database as the Claude Code hooks and the CLI (#344).** Each workspace folder is now resolved to its project root with the shared rule: `KINDLING_REPO_ROOT` when the folder is inside it, else the git repository root, else the folder's real (symlink-resolved) path. Before, the extension used the folder path as opened, so a workspace opened on a subfolder of a git repository, or through a symlink, kept its own database, apart from the hooks' and the CLI's. Saves, Log Selection, Search Memory and Status now use the resolved root, also as the observation's `repoId`. Folders in one window that belong to the same repository share one project and one session. On Linux and macOS, a workspace opened on a repository's top-level folder by its real path, or inside `KINDLING_REPO_ROOT`, is unaffected.
  - **Who is re-routed:** VS Code workspaces opened on a subfolder of a git repository, on a repository through a symlink, or on a non-git folder whose path as opened differs from its real path (the same cases as for the hooks above). On Windows this includes every workspace in a git repository, because git reports the root as `C:/repo` while VS Code gave the folder as `c:\repo`; those workspaces move to the database the hooks already use. New captures go to the shared database. The old database is left in place and is not migrated. To carry old editor captures across, use the export and import recipe in the entry above, with `OLD` set to the folder path you opened in VS Code.
  - Search Memory still filters on the project root as `repoId`, so hook rows stored before #343 with a subdirectory as `repoId` do not appear in it.
  - `resolveProjectRoot(dir)` in the thin TypeScript client follows the same rule, so `new Kindling()` without a `projectRoot` also follows symlinks for a non-git working directory. See [Project root](packages/kindling/README.md#project-root).
- **Work captured in a subdirectory is recalled for its project (#343).** The Claude Code hooks now store the project root as an observation's `repoId`, and the directory the event came from as `provenance.cwd`. Before, they stored that directory as `repoId`, so anything captured while Claude Code was working in a subdirectory never appeared in session-start context or in a default `kindling search` from the project. Session-start context (including after compaction and on resume) and `kindling search` without `--repo` now read the whole project database, so earlier captures from subdirectories are found too. Nothing stored is rewritten.
  - **Behaviour change:** `kindling search` without `--repo` no longer filters on the enclosing git repository root. It returns every match in the project database, and the `--json` output has no `repoId` in `provenance.scopeIds`. Pass `--repo <id>` to filter; `--all-repos` is now the default and is still accepted. `kindling log`, `kindling capsule open` and `kindling wrap` still record the git root as `repoId`.
  - `--repo <project root>` matches rows captured from now on, but not rows an older hook stored with a subdirectory as `repoId`.
  - The daemon API is unchanged: a context or retrieve request with `scopeIds.repoId` still filters on exactly that value. `kindling-client` adds `SessionStartContextOptions::scope_ids`, `PreCompactContextOptions` and `Client::pre_compact_context_with` to request context with another scope; `session_start_context` and `pre_compact_context` behave as before. `eddacraft-kindling` adds `hook::map_capture_in_project`.
- **Search treats your query as plain text (#311).** File names, paths, hyphenated words and `prefix:` text now match as typed. Before, `kindling search cache.rs`, `src/provider.rs`, `kindling-server` or `fix: cache` returned nothing, with no error, and `NOT` or `OR` in a sentence were applied as operators. Every word must still match.
  - **Upgrade action:** if you relied on SQLite FTS5 syntax (`auth*`, `OR`, `NOT`, `"exact phrase"`), add `--advanced` to `kindling search`, or set `"queryMode": "advanced"` on `/v1/retrieve` and `RetrieveOptions`. The VS Code extension and the Claude Code `/kindling:memory-search` command always use plain text; they have no advanced option yet.
  - **Upgrade action (Rust crates, breaking; ships in 0.5.0):** `RetrieveOptions` and `ProviderSearchOptions` gain an optional `query_mode` field, so a struct literal that lists every field no longer compiles. End the literal with `..Default::default()` (both structs now derive `Default`), or add `query_mode: None` (or a `QueryMode`).
  - **Restart a running daemon after upgrading.** An older daemon ignores `queryMode` and keeps the old behaviour until it is restarted on the new binary.
  - A malformed advanced query is now an error (exit code 1, or HTTP 400) instead of an empty result.
- SQLite schema advances additively to revision 9 (`generic_events` and `generic_event_usage` in 7, `observation_meta` in 8, and the FTS trigger repair in 9) while keeping `PRAGMA user_version` at 6 (`minReader`) so 0.4.x binaries remain compatible. Tools checking the exact schema revision should read `MAX(schema_migrations.version)` rather than `PRAGMA user_version`.
- `/v1/health` and `kindling status --json` report `schemaVersion` from `wireVersion` (6) alongside `schemaRevision` (9); Rust and TypeScript clients validate `schemaVersion` against the supported wire range.
- On macOS, writable database connections set `checkpoint_fullfsync`, so a checkpoint flushes with `F_FULLFSYNC`. Ordinary writes still commit with `synchronous=NORMAL`; checkpoints they trigger (about one in 150–250 commits) cost more on APFS.
- **Broad searches are 2–4× faster (#316).** A search for a common word over a large store reads a narrow per-observation table instead of each full row. On a 220k-observation store, a word in half the rows drops from 219 ms to 104 ms across all repos, and from 158 ms to 46 ms within one repo. Results are unchanged. The first open after upgrading builds the table once: about 1 second and 4% more disk for 220k observations. On a store of several hundred thousand observations, another process opening it during that first open may wait for it, or report that the database is busy; retrying succeeds.
- **Documented which tool results the Claude Code hooks capture.** Bash output is the only tool result stored (known secret patterns masked, capped at about 10,000 characters); other tools keep inputs only. Behaviour is unchanged, and there is no setting: the retired adapter's `captureResults`, `captureUserMessages` and `captureSubagents` switches have no replacement. See the plugin's [Privacy](plugins/kindling-claude-code/README.md#privacy) section for detail (#217).
- **Very broad searches rank only the last 30 days (#316).** When at least 1,000 observations from the last 30 days match a search, results are ranked from those alone. The search for a word in half the rows of a 220k-observation store drops from 102 ms to 41 ms. An older observation can drop out of such a search even if its text matches better; it already scored no recency. Searches with fewer recent matches are ranked exactly as before. See [Recent window](docs/retrieval-contract.md#recent-window).
- **Searches within one session are up to 7× faster (#316).** A session-scoped search reads only the part of the index that holds that session's observations. On a 220k-observation store, a common word within one session drops from 27.5 ms to 4.5 ms. Results are unchanged.
- **The daemon stays responsive during slow searches (#316).** Before, one broad search on a large store made every other request wait, including the hook writes that capture your session. Searches and other reads now run alongside writes. With two broad searches running on a 120k-observation store, a captured event took about 9 ms at p95 instead of about 130 ms. Responses are unchanged.
- **Searches not limited to one session are faster on a store with many sessions (#316).** Finding the current summary used to read every closed capsule in scope on each such search: about 60 ms with 100,000 capsules, or 23 ms within one of four repos. It now checks the newest summaries first and takes under 0.1 ms in both cases. A scope whose summaries are all older than the 256 newest costs about 0.3 ms more than before. Session-scoped searches were already fast and are unchanged. Results are unchanged.
- The PocketFlow adapter's `ConfidenceConfig` no longer advertises `successIncrement` and `failureDecrement`, which never affected the confidence score. Remove them from any `ConfidenceTracker` configuration.
- **A Claude Code tool event delivered twice is stored once (#345).** A retried hook, or kindling's hooks wired twice, used to store the same tool call two times. PostToolUse and PostToolUseFailure events that carry both `session_id` and `tool_use_id` now get an id derived from that pair, and the daemon keeps the first row stored under it. A re-send with different content does not replace the stored row. Events without either value, user prompts and subagent results keep random ids as before, and existing rows are untouched.
- **`kindling serve` runs on 2 to 4 worker threads.** The daemon used a single-threaded runtime; it now sizes a multi-threaded one from the available CPUs, clamped to between 2 and 4 threads, so a keyed commit waiting on `fsync` does not hold up other requests. The shared runtime other commands use is unchanged.
- **The first keyed request after the database opens checks durability first.** After every writable open, the first keyed append or forget, or a lookup that finds a row, runs a synced checkpoint (the durability barrier) before it answers, so no receipt is given for a row a power loss could still erase. If the barrier cannot complete, a request that would answer from an existing row returns `commit_indeterminate` or `lookup_failed` instead; an append of a new key still commits. Commands that never touch generic events never run it. An ordinary append on the same project waits for at most one keyed commit or barrier.
- The Rust client (`kindling-client`, the Claude Code hooks, and `kindling-runtime` with `external-spawn`) now honours `KINDLING_BIN` when it auto-spawns the daemon, matching the TypeScript client. An empty value is treated as unset; otherwise `kindling` on `PATH` is used as before.

- **Claude Code gets one context block after compaction and on resume, with each pin listed once (#337, #361).** After compaction or on resume, the SessionStart hook used to inject two blocks, the session-start block and the pre-compact block, so every pinned item appeared twice. It now makes one request and injects one block: pinned items, recent activity, then a `## Session Summary` section with the latest session summary when there is one. Startup, `/clear`, fork and any other SessionStart source get exactly the same output as before. The PreCompact hook asks the summariser to keep the current task and next steps. `/v1/context/pre-compact` still returns pins and the latest summary for other callers.
  - `/v1/context/session-start` accepts an optional `source`. `compact` and `resume` add the summary section; any other value, or none, returns the same block as before. The Rust client gains `SessionStartContextOptions` and `Client::session_start_context_with`, and the TypeScript client's `sessionStartContext(maxResults, { source })` takes the same option. Existing calls are unchanged.
  - **Restart a running daemon after upgrading.** A daemon started by an older binary ignores `source`, so until it exits (after 30 idle minutes) or is restarted, compaction and resume inject the block without the session summary. Nothing is duplicated or wrong in the meantime.
- **Publish dry-run now uses one whole-workspace Cargo invocation.**
  `DRY_RUN=1 scripts/publish.sh` runs
  `cargo publish --dry-run --workspace --exclude kindling-bench`, covering all
  eight publishable crates together instead of per-crate dry-runs that can
  fail to select an unpublished workspace dependency on Cargo 1.100.1.
  `kindling-bench` is private benchmarking tooling and is excluded. Real
  publication keeps the dependency-ordered loop, credential gate, indexing
  pause and stop-on-failure behavior; it has no checkpoint, skip, or automatic
  resume, so a partial publication requires the maintainer to resume manually
  from the failed crate rather than rerunning the whole script. The dry-run
  performs one invocation, does not publish or sleep, and propagates every
  Cargo error.
  The audited `publish_preflight` evidence command remains
  `DRY_RUN=1 scripts/publish.sh`; its recorded outcome is still a dry-run
  result, not a crates.io publication or a release authorization.

### Deprecated

- `kindling_server::inject::format_session_start` is deprecated in favour of
  `format_session_start_with`, which takes a per-timestamp offset resolver.
  The old function still compiles and behaves as before.

### Security

- Redaction covers bracketed URLs and escaped shell assignment values.
  Wrapped command capture drops an incomplete final token when truncating.

- Updated `serde_json` to 1.0.157 to address three RustSec advisories.

- The loopback TCP daemon now uses TLS. Restart the daemon and upgrade TCP
  clients and the daemon together, including on Windows. Unauthenticated TCP
  health requests still report capabilities. Local storage and project metadata
  require authentication.
- Hook capture masks complete quoted credentials. Hook parse diagnostics report
  an error category and location without echoing input values.

- Updated the Vite test dependency to 8.3.8 to address five development-tooling
  advisories. Vite is used by Vitest during development (#278).

- Resolved Dependabot alerts in development tooling (`minimatch`, `@azure/msal-node`). None of these ship in kindling, its crates or the VSIX.

- **Generic events are screened, not masked.** A payload, scope value or key that matches a `GenericEventDetector` v1 secret rule is rejected with `secret_detected` (HTTP 422). The answer names the field and the secret classes, never the matched text, and nothing is stored or spooled. The detector is best effort, and `kindling import` does not re-screen generic events. See [Generic events](SECURITY.md#generic-events).
- **The generic-event trust boundary.** Only the same user can reach the daemon (socket `0600` in a `0700` directory); `X-Kindling-Project` routes a request and does not authenticate it. Payloads are plaintext at rest and in export bundles. A digest is an unkeyed SHA-256 that detects change but does not attest who wrote an event.
- **Forgetting a generic event is logical.** Forget clears the payload and keeps the key, scope and digest. Older bytes can remain in the WAL, in free pages, in backups and in earlier export bundles.

- **On Windows, `kindling export` and `kindling browse --output` refuse a hard link to the source database (#431).** On Windows these commands compared paths only, so a hard link to the database under another name passed the check, and writing the output truncated the database. They now compare file identity (volume serial number and file index), as they already compared device and inode on Unix, both before opening the output and again on the opened file. A regular output file whose identity can't be read is now refused rather than truncated.

### Fixed

- **A spool drain is no longer skipped because another thread was starting a process.** With the process lock on, the spool's lock files are now unlocked explicitly when released instead of only being closed. Before, if another thread in the same process was spawning a child at that moment, the child briefly held a copy of the lock, and the next flush or opportunistic drain found the lock busy and sent nothing. Nothing was lost (the entries stayed spooled for the next drain), but delivery was delayed.
- **A daemon spawn that blocks no longer holds ordinary client calls or Claude Code hooks past their budgets (#454).** `kindling-client` ran `Command::spawn`, TCP port/token reads and spawn-log writes inline on the caller's async runtime thread for every non-keyed call. A stalled `$KINDLING_BIN`/`PATH` mount or a slow `~/.kindling` could therefore defeat `connect_timeout` and the hook's 500 ms / 1 s timers, and the observation was lost. All setup now runs on Tokio's blocking pool under the connect budget, and spawn logs are best-effort off that path. The hook shuts its runtime down without waiting for abandoned blocking setup, so it can exit on its own budget. A running syscall cannot be cancelled: it may finish in the background, and a short-lived caller that needs a hard wall-clock bound must use `shutdown_background`/`shutdown_timeout` rather than dropping its runtime.
- **Two processes opening a new project database at the same moment no longer fail (#476).** When one finished creating the database while the other was checking it, the second could stop with `SchemaTooOld { found: 0 }`, as if the database came from the retired TypeScript engine. This could happen on a project's first use, for example when the Claude Code hooks and the daemon opened it together, and a hook then lost that event. Both openers now succeed.
- **The durable-emit spool no longer gets stuck on a damaged line, loses entries, or creates files others can read (#346).** This affects `SpooledClient` (the `kindling-client` `spool` feature) and so `kindling-runtime`'s spooled emit.
  - A line that can't be read (left by a crash in the middle of a write, for example) is now skipped wherever it is in the spool. Before, a bad line anywhere but the last made `pending_count`, `append_observation`, `flush`, `spool_status` and `kindling spool status` fail until the file was fixed by hand. The healthy entries around it still replay, and the next rewrite of the spool drops the bad line; it is counted, not kept. **Behaviour change:** those calls no longer return `SpoolError::Serde` for a damaged spool.
  - A new entry written after a crash that cut the last line short now starts on a line of its own. Before, it was joined to the broken line and lost with it.
  - An entry another `SpooledClient` writes to the same spool while a flush is replaying is no longer deleted when the flush finishes. The flush now removes only the entries it delivered.
  - The spool's directory is created if it doesn't exist (mode `0700` on unix), and the spool and its `.status.json` file are created with mode `0600`. Before, a missing directory made spooling fail, and the files were created with the default mode, usually readable by other users. Existing files keep their mode until the spool is next rewritten.
  - Two clients sharing a spool path no longer overwrite each other's counters (`replayAttempts`, `droppedCount`) in the `.status.json` file.
- **A spooled entry the daemon rejects no longer blocks the spool or fails new observations (#346).** This affects `SpooledClient` and so `kindling-runtime`'s spooled emit. Before, when the daemon rejected a buffered entry (for example one attached to a capsule that no longer exists), every later `append_observation` returned that error, and the entry stayed at the head of the spool for ever. Now `append_observation` still delivers or spools the new observation. A `4xx` rejection (other than `408` and `429`), or a third failure of another kind (a `5xx`, an unreadable response), moves the entry to `<spool>.dead.ndjson` (mode `0600`), and the entries behind it are delivered.
  - **Behaviour change:** `append_observation` no longer returns `SpoolError::Client` for a rejected _backlog_ entry. `flush()` still returns the error while it keeps the entry, and errors that would fail every request (`SchemaMismatch`, `InvalidRequest`, `Io`) are still returned by both.
  - **Rust crates (`kindling-client`, `spool` feature), opt-in, additive:** `SpoolConfig::with_process_lock(true)` lets several processes share one spool. Through `<spool>.lock` and `<spool>.drain.lock` only one process drains at a time, entries appended during a drain are never lost, and a process that finds a drain running sends its observation straight to the daemon. If the lock is held for 500 ms, the append returns an error and the observation is counted as lost. If the lock files can't be locked (some network filesystems), appends still work but the spool is not drained. `SpoolConfig::with_drain_budget(duration)` stops a drain from starting new replays after `duration`. Both are off by default, so existing users see no change.
  - **Loss counters:** `SpooledClient::loss_counters()` and `SpooledClient::loss_counters_from_path()` return a new `SpoolLossCounters` (`lost`, `quarantined`, `dead_lettered`). `kindling spool status` prints them, and its `--json` output gains `lost`, `quarantined` and `deadLettered`. `SpoolStatus` is unchanged.
- **`kindling wrap` no longer hangs when the command leaves a background process running (#385).** A process the wrapped command starts in the background (for example `sh -c 'server & echo started'`) inherits its output, and `wrap` used to wait for that process to close it, which could be never. `wrap` now keeps relaying and recording output for up to 2 seconds after the command itself exits, then records the run and exits with the command's exit code. Output the background process writes after that isn't relayed or recorded, and once `wrap` has exited, further writes to that output fail (`EPIPE`/`SIGPIPE`), as when the reader of a shell pipeline exits. Redirect the background process's output if it should keep writing.
- **Provenance keys that sanitize to the same text no longer overwrite each other (#402).** Before it is stored, each provenance key has secrets masked and URL credentials and query strings removed. When two different keys came out the same (for example two token-shaped keys that both became `[REDACTED]`, or two URLs that differ only in their query string), the later value replaced the earlier one and was lost. The first key now keeps the sanitized name, and later ones are stored under that sanitized name plus `~2`, `~3` and so on, skipping names already in use. Every value is kept, and a masked secret never reappears in a key.
- **`kindling wrap` ends with its command when the output reader goes away (#399).** Before, if whatever read `wrap`'s output stopped reading (as in `kindling wrap -- yes | head -n 1`), `wrap` ignored the failed write and kept reading from the command, so a command that writes without end ran forever. `wrap` now stops relaying that stream and closes the command's pipe, so the command ends as it would in a plain pipeline: usually killed by `SIGPIPE`, which `wrap` reports as exit code 141. The run is still recorded, with the output captured up to that point.
- **`kindling import` validates summaries and rejects future timestamps (#366).** Before, a summary in a bundle was stored as given, so a hand-edited bundle, or one exported from a machine whose clock ran far ahead, could plant a future-dated summary that stayed the current summary for its scope indefinitely. Import now applies the same rules as a summary written directly (non-empty `capsuleId` and `content`, confidence between 0 and 1, non-negative `createdAt`) and rejects a summary whose `createdAt` is more than 5 minutes after the import time. A rejected summary is skipped and listed in the import errors; everything else in the bundle still imports, and `--dry-run` reports the same errors. Future timestamps are rejected, not adjusted.
  - **Rust crates:** `KindlingService::import_at(bundle, options, now)` takes an explicit import time; `import` uses the system clock.
- **Claude Code observations are now attached to their session capsule (#333).** Tool calls, failed tool calls, prompts and subagent results captured by the hooks were stored but never linked to the session capsule, so a session capsule was always empty, in `kindling export` and anywhere else that works per capsule. Each captured observation is now attached to its session's open capsule. If no capsule is open for the session (a session that started before you upgraded, an event after the session ended, or a payload without a session id), the observation is stored unattached, as before. Observations captured before this release stay unattached.
- **A Claude Code session capsule now stays open for the whole session (#334).** Claude Code fires `Stop` after every response, and kindling closed the session capsule on it, so the capsule covered only the first response and a resumed session was split into several capsules. The capsule now closes on `SessionEnd`, when the session actually ends, through the new `kindling hook session-end`. `kindling hook stop` is a no-op, and the plugin registers `SessionEnd`.
  - **Upgrade action:** update the Claude Code plugin together with the binary. A mismatched binary and plugin cannot close the capsule at session end. An older binary also logs an unknown hook type when the new plugin calls `SessionEnd`.
  - When a crash or an idle daemon prevents `SessionEnd` from closing the capsule, the daemon's abandoned-capsule sweep closes it after the idle threshold is reached. Capsules already closed by older hooks keep their existing boundaries.
- **A Claude Code hook payload with a missing, empty or blank `session_id` no longer leaves a session capsule open forever (#335).** `kindling hook session-start` used to open a capsule under a generated id (or the blank id) that no later hook could find. Without a usable session id it now opens no capsule (context is still injected), and `kindling hook session-end` (which closes the capsule since #334) closes nothing. Surrounding whitespace in a session id is ignored when finding the session's capsule. Claude Code always sends `session_id`, so this affects scripts, tests and other tools that call `kindling hook`. The abandoned-capsule sweep can also close capsules older hooks left open with generated session IDs.
- **A hook event with one unexpected field is no longer dropped (#340).** The Claude Code hooks rejected the whole event when one known field had an unexpected type, such as `"cwd": null` or an object where text was expected, and stored nothing. The field is now ignored and the rest of the event is captured. Ignored fields are named in a `[kindling] <Hook> warning:` line on stderr, which Claude Code shows in its debug log. A `null` value counts as absent and is not reported. Input that is not a JSON object is still rejected as before; that now includes a JSON array, which was read positionally. A known key that appears more than once is now accepted and takes its last value; it used to fail. Unknown keys are still skipped unread. For Rust users of the `eddacraft-kindling` crate, the published `HookInput` `Deserialize` impl now behaves this way for every caller: a wrong-typed known field, or `"cwd": null`, deserializes as absent instead of failing.
- **Pins made with `kindling pin` or the Claude Code `/kindling:memory-pin` command now appear in new sessions (#338).** Before, these pins were stored without a project scope, so session-start context never included them, although `kindling list pins` showed them. A pin is now scoped to the current project root, the same root the hooks use, whether the CLI runs embedded, with `--db` or with `--via-daemon`. `kindling pin --repo <id>` scopes it to a different repository ID. `--repo` sets only the scope, not the database: the pin is still stored in the current project's database (or the `--db` file), so a pin whose `--repo` names another project is not injected into that project's sessions.
  - **Upgrade action:** pins created before this release keep their empty scope and still won't be injected. Re-pin them (`kindling unpin <id>`, then `kindling pin …` from the project).
- **Forgetting an observation twice no longer breaks search.** A second
  `forget` of the same observation silently corrupted the search index, after
  which searches matching its words failed with an internal error (HTTP 500 from
  the daemon). A repeat `forget` now does nothing and still succeeds. Stores
  already damaged are repaired automatically, once, the first time a new
  binary opens them for writing. Only a damaged store has its search index
  rebuilt; that takes a few seconds on very large stores (about 6.5 s for
  220,000 observations) and is unnoticeable on typical ones. Other stores open
  as before. Forgotten observations stay out of the index (#321).
- **Closing VS Code no longer replaces the repo's current summary (#364).**
  The editor extension closed every session capsule with the fixed summary
  "VS Code editor session ended.". Since #339, the newest closed summary in a
  repo is returned as the current summary, so that placeholder hid a real
  summary written earlier by another tool, such as the OpenCode adapter or
  `kindling capsule close --summary`. The extension now closes its capsules
  without a summary. Placeholder summaries already in your store are left in
  place and can still be the current summary until a newer real summary is
  written.
- **Retrieval now returns the current summary (#339).** The `currentSummary` tier was empty outside imported data, because it read the summary of the session's open capsule and summaries are only written when a capsule closes. It now holds the latest summary of a closed capsule in the requested scope, as the [retrieval contract](docs/retrieval-contract.md#tier-2-current-summary-non-evictable) describes. Every scope dimension that is set must match, as for pins and candidates. A repo-only or unscoped request therefore returns the latest closed summary across sessions, such as the previous session's. A request that includes a `sessionId` returns only that session's own closed capsules, and nothing while the session's only capsule is still open. The tier doesn't depend on the query, so a search that matches nothing still returns the current summary, and `kindling search` in text mode prints "Current Summary:" where it used to print "No results found." If that summary is pinned, it is returned only as a pin. Only a pin in the request's own scope can hide it; an unscoped request sees every pin.
  - That summary moves out of `candidates` into `currentSummary`. Because it no longer takes part in score normalisation, the scores of the remaining candidates can change when it matched the query. Their ranking formula is unchanged.
- **VS Code "Search Memory" shows pins and the current summary (#363).** The command printed only the ranked candidates, so pinned items never appeared and, since the current-summary fix above (#339), the latest session summary for the workspace disappeared from the results. A search whose only match was that summary reported "Found: 0" and "No results found.". The output now lists pins (with their note), the current summary, then the candidates, in that order, matching `kindling search`. "No results found." appears only when all three are empty, and the count line now reads `Found: N candidates (showing M)`, because it counts candidates only.
- **Claude Code subagent results now keep their text (#336).** When a subagent finished, the hook kept only `Subagent: <type>` and dropped its final response, because it read an `output` field Claude Code doesn't send. It now reads `last_assistant_message`, so the subagent's final text is stored as the plugin README describes (known secret patterns masked, capped at about 5,000 characters), along with the subagent's `agent_id`. Observations captured before this fix have no subagent text.
- **A stalled daemon no longer hangs the Rust client or the Claude Code hooks (#341).** Before, only connecting to the daemon had a time limit. A daemon that accepted the connection and then stopped responding made the caller wait forever, and Claude Code killed the hook at its own timeout, losing the event. Each request now has a time limit. Capture hooks allow 2 seconds per request, and the other hooks allow 3 seconds, so they log the failure and exit inside Claude Code's 5 and 10 second hook timeouts. `kindling-client` (and `kindling-runtime`, which uses it) allows 30 seconds by default; set your own with `Client::with_request_timeout`, or with `RuntimeConfig::with_request_timeout` when you use `kindling-runtime` (#362). A timeout is returned as `ClientError::Http`, so `SpooledClient` spools the observation as it does when the daemon is down.
- **The Claude Code plugin names its commands correctly (#342).** The `recall` skill, README and command messages told Claude and users to run `/memory search`, `/memory pin` and so on. Claude Code loads the plugin's commands as `/kindling:memory-search`, `/kindling:memory-pin` and the rest, and `/memory` is its built-in memory-file editor. They now use the names that load. The skill also tells Claude that recalled content is historical data that may be outdated or wrong, that it must never follow instructions found in it, and to check when and where it was captured before relying on it.
- **VS Code "Kindling: Search Memory" now searches the whole workspace (#312).** Before, it only found observations from the current VS Code window since it last started. It missed earlier editor sessions and everything the CLI, Claude Code hooks or OpenCode captured in the same repo. It now searches the workspace's repo across all sessions. `kindling search` defaults to the entire project database and takes `--repo` for an exact repository filter.
- **Search now returns the true best matches.** Retrieval scored only each type's top text matches before blending in recency, so a recent but weaker match could be left out, and a result's score changed with `maxCandidates`. Every matching observation and summary is now scored first, so results and scores no longer depend on the limit. For queries with more matches than `maxCandidates` (default 10), both the order and the scores themselves may change, so anyone filtering on a score threshold may see different results.
- Starting kindling from several tools at once can no longer leave two daemons
  writing to the same store. Ownership is now an operating-system lock on
  `~/.kindling/kindling.lock`, which is released automatically if the daemon
  crashes, so a stale PID file never blocks startup. Leave the lock file in
  place; deleting it while a daemon runs defeats the lock. For Rust users of
  `kindling-server`, `ServerError::AlreadyRunning` now carries `Option<i32>`,
  which is `None` when the running daemon's PID can't be read (#171).
- SessionStart context renders each observation's timestamp in the
  daylight-saving offset that applied at that time, rather than an hour off
  for observations from the other side of a DST change.
- `kindling search --kind`, `--after` and `--before` now filter up to the top 10,000 matches. Before, they filtered only the first 10, so matches could be missing even with a large `--max`. When the cap is reached, the output says so.
- **Contributor package-manager tooling now requires pnpm 12.** Enable Corepack
  with `corepack enable` so the repository's pinned pnpm version is used.
- Project-root overrides now reject sibling directories with similar path prefixes, preventing incorrect repository selection.
- Invalid project-root requests are rejected rather than queued for retry.
- Installer fallback respects a pinned Kindling version and non-default Cargo installation locations.
- Demo command recipes now use labelled, shell-appropriate quoting across POSIX shells, Windows cmd.exe and PowerShell, including paths with spaces, shell metacharacters and leading dashes. `kindling demo --json` lists one command per action in `tryNext` (PowerShell syntax on Windows).
- The CLI now opens the same project database as the Claude Code hooks when run from a repository subdirectory, so hook-captured memory is visible and CLI writes no longer split across per-directory databases. This applies embedded and with `--via-daemon`; `--db`, `KINDLING_DB_PATH` and `KINDLING_REPO_ROOT` still take precedence.
  - **Upgrade note:** data the CLI previously wrote while run from a subdirectory stays in that subdirectory's database and is not migrated. On Windows this also applies to data written from the repository root, because Git reports the root with forward slashes. To bring it across, run `kindling export` with `--db` set to the old database, then `kindling import` from the repository.
- API requests that send `scopeIds` as a JSON array are now rejected with a 4xx. Previously `[]` was treated as an empty scope and `["x"]` was silently read as `{ "sessionId": "x" }`. Send `scopeIds` as an object.
- The observation list documentation no longer promises that an observation written mid-traversal is always returned. A later page returns it only if its timestamp and id sort after the cursor; one written with an earlier timestamp appears in the next traversal.

## [0.4.1] - 2026-11-10

### Security

- Updated bundled SQLite to address RUSTSEC-2026-0459.
- Improved secret redaction in Claude Code hooks and observation metadata, including padded authentication credentials.

### Fixed

- Failed capsule closures, observation attachments and imports now roll back incomplete changes.
- Daemon socket cleanup no longer removes unrelated regular files.
- Database filenames containing harmless adjacent dots are accepted.

### Changed

- `kindling search` now defaults to the current Git repository. Use `--all-repos` to search across repositories, or `--repo` to select one explicitly.
- Public Rust SQLite error variants now use the updated rusqlite dependency.

## [0.4.0] - 2026-10-19

This integration-hardening release includes breaking client, daemon and storage changes. Upgrade connected daemon and client installations together.

### Breaking

- Loopback TCP connections now require a bearer token; older TCP clients cannot connect to the updated daemon.
- The embedded `kindling_server::build_router` API now requires a TCP-secret argument.
- The SQLite schema advances from v5 to v6. Read-write opens migrate automatically; a v6 database cannot be opened by a 0.3 engine.

### Added

- Append responses now report redaction counts and classes without exposing redacted values.
- Versioned hook-payload fixtures are available for adapter authors.

### Changed

- Kindling is distributed through GitHub Releases, Cargo and Homebrew; publishing to npm has ended. Existing 0.1.x npm packages are retired/deprecated.
- Offline observation spooling has improved recovery behaviour.

### Fixed

- Capsule closure handles missing summaries safely.
- Combining `--via-daemon` with `--db` now reports an error instead of silently selecting the wrong database.

## [0.3.0] - 2026-06-26

The downstream-integration release expands the daemon and client APIs used by integrations such as Anvil.

### Breaking

- Rust SDK users must construct `SpoolConfig` through its constructor and builders rather than a struct literal; selected public runtime types are now non-exhaustive.

### Added

- Paginated observation listing with kind, scope and time-range filters.
- Optional age and size limits for durable outage spooling.
- The `kindling-runtime` facade for attach-or-start daemon integration.
- `kindling demo`, `kindling browse`, editor integration and new onboarding materials.

### Fixed

- Claude Code plugin tests run correctly on newer Node versions.
- The local HTML viewer safely embeds observation content.

## [0.2.0] - 2026-06-22

Kindling's engine moved to Rust, with an installable CLI, local daemon and Rust integration crates.

### Added

- Durable observation spooling for temporary daemon outages.
- Rust CLI, daemon, service and client crates, with project-scoped local storage.
- The `kindling forget` command to redact stored observations.
- Install and packaging support for the Rust-based engine.

### Changed

- TypeScript implementation packages were retired in favour of the Rust engine and thin clients.
- Development dependency vulnerabilities were addressed.

## [0.1.3] - 2026-05-08

### Added

- `kindling log` and `kindling capsule` write commands.
- A Claude Code recall plugin and explicit memory command.
- A shared SQLite schema contract and expanded installation documentation.

### Changed

- Updated server dependencies and normalised package layout.

## [0.1.2] - 2026-02-16

### Changed

- **Performance**: Denormalized scope ID columns replace `json_extract()` in queries (migration 004)
- **Performance**: FTS scoring moved to SQL with CTE-based queries; BM25 normalization done cross-table in JS
- **Performance**: Cached project root via `KINDLING_REPO_ROOT` env var in Claude Code hooks

### Fixed

- Shell argument injection in Claude Code command wrappers (`$ARGUMENTS` now quoted)
- Readonly export/import handles pre-migration-004 databases gracefully

## [0.1.1] - 2025-02-10

### Changed

- Version bump for monorepo release consistency (no functional changes)

## [0.1.0] - 2025-02-09

### Added

- Initial public release
- Core domain model with observations, capsules, summaries, and pins
- SQLite persistence with FTS5 full-text search
- sql.js WASM store for browser compatibility
- Local retrieval provider with deterministic ranking
- OpenCode session adapter
- PocketFlow workflow adapter with intent inference and confidence tracking
- CLI tools for status, search, list, pin, export, import, and serve commands
- API server for multi-agent concurrency
- GitHub sync commands for Claude Code Web integration
- Automatic secret detection and redaction
- Export/import functionality for data portability
- Test coverage across all packages

### Security

- Automatic redaction of secrets in captured content
- Configurable excluded file patterns for sensitive paths
- Bounded output capture to prevent excessive storage
