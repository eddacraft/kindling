# Engineering History

Technical release history for Kindling maintainers, contributors and integrators.

This record preserves architecture, implementation detail, API and schema
contracts, security and reliability hardening, release engineering and provenance.
For user-facing features, upgrades and behaviour changes, see the
[Changelog](./CHANGELOG.md).

The sections below retain the complete entries of the former combined changelog,
including the release dates and historical wording. They describe what was recorded
at each release; older distribution approaches may now be superseded.

## [Unreleased]

### Restricted embedded event profile

- [#711](https://github.com/eddacraft/kindling/pull/711) adds an opt-in local
  stream connector, a scope-bound event router and `RestrictedRuntime`.
  Both Unix endpoints check peer credentials. Windows uses a local named
  pipe with an owner-only DACL. Each connection checks its binding against
  the daemon owner's registry before HTTP. The full binding namespaces
  storage and the registration repeats on retry. This leaves the standalone
  protocol, SQLite schema and generic-event envelope unchanged.

## [0.5.1] - 2026-12-19

### Added

- **`--agent` hook selector and `scopeIds.agentId` tagging (CODEX-002, CODEX-003, #701).** The hook entry point (`crates/kindling/src/main.rs`) hand-parses `--agent <name>` in both entry modes — `kindling hook` and the `kindling-hook` symlink drop-in — before clap, into the new `run_hook_with_agent(agent: Option<String>, type_arg: Option<String>)`. `run_hook` becomes a thin wrapper delegating with `None` (resolved to the default `claude`), so its signature is unchanged. The accepted names are `claude` and `codex`: the spec reserves `grok` and `antigravity` as well, but each name is accepted only from its agent's first capture item (council amendment 16), so modules 16 and 17 add them. An unknown agent name, or a bare trailing `--agent` with no value, logs one `[kindling] hook error: unknown --agent …` line and returns `ExitCode::SUCCESS` without reading stdin or contacting the daemon, so a hook never fails closed. `dispatch_with_agent(hook_type, agent, input, client)` carries the resolved agent; `dispatch` delegates with `DEFAULT_AGENT` (`claude`), signature unchanged. `capture()` sets `observation.scope_ids.agent_id` after `map_capture_in_project` returns, so `map_capture`/`map_capture_in_project` output and the `capture_mapping` fixtures are unchanged; `session_start()` sets `agent_id` on the session-capsule `ScopeIds` it opens. SessionStart injection is never filtered by `agentId`. Tests: `cli::hook_agent_flag` (both entry modes, default, unknown, reserved and bare-flag agents exit 0), `e2e::hook_agent_flag_sets_agent_id_on_stored_rows` (`--agent codex` reaches the stored observation and session capsule through the binary and daemon, beside a default `claude` capture), and `hook_golden` `agent_id` assertions on the stored observation and the session capsule.
- **Closing digest: a deterministic summary written when a capsule closes (SUMM-002, #348).** Operator decision on #348: option A, built in the service at close. `KindlingService::close_capsule_at` (`crates/kindling-service/src/service.rs`) keeps caller content when `summary_content` is set; when it is absent and `generate_summary` is set, it reads the capsule's newest 1,000 linked, unredacted observations through the new `SqliteKindlingStore::capsule_observations_recent` (capsule order, `seq` ascending) and passes them to the new private `digest` module (`crates/kindling-service/src/digest.rs`). `build_digest` is a pure function: a fixed header, then up to five sections in a fixed order (files touched from `file_diff` `filePath` or the `File:` line, latest touch per path, max 20; failed commands, a `command` with a non-zero `exitCode` or `hasError`, max 5; errors, `error`/`node_error` and other tools with `hasError`, max 5; recent prompts, `message` with `role: "user"`, max 5; subagent results, `node_end`, max 3), each keeping its newest entries in capsule order. Every source text goes through `filter::sanitize_observation_content`, the content pass now factored out of `sanitize_observation_with_evidence` (URL credentials, queries and fragments stripped; shell variable assignments scrubbed for commands; secrets masked), so content that reached the store without the boundary cleanup (an import, a direct store write) is cleaned too. Each line is then whitespace-collapsed, cleaned again and only then cut to 200 or 300 characters, so a cut cannot expose half a secret. Sections fill the 4,000-character budget in order; a section that does not fit keeps its newest lines and drops its oldest. `evidence_refs` lists exactly the observations whose lines were written, deduplicated, in line order; `confidence` is the fixed `DIGEST_CONFIDENCE` 0.5. No entries means no summary row. The observations are read before the write transaction and the summary is inserted inside it with the close, as before; an observation appended in between is not in the digest. The revision 10 insert trigger (#365) redacts the digest when the capsule already holds a forgotten observation, and `observations_redact_summaries` redacts it on a later forget, so no evidence-based rule was needed. The daemon close route maps straight onto `CloseCapsuleOptions`, so the daemon and the embedded service share the path. The Claude Code `SessionEnd` hook (`crates/kindling/src/hook/mod.rs`) now always sends `generate_summary: true` with the payload `summary` (if any) as content; `HookInput` is unchanged. The digest reaches a new session through the existing current-summary tier and the `resume`/`compact` SessionStart summary section; a plain `startup` SessionStart still injects no summary. Tests: digest unit tests (format, determinism, empty, redacted, mask-before-cut, URL and command cleanup, bounds with newest-kept and exact evidence/line correspondence), service tests (digest with evidence and current summary, determinism across capsules, explicit content wins, no flag no digest, secret, `user:pass@` URL and `TOKEN=… cmd` cleanup of observations stored unsanitised, forgotten observation before close and after close), a daemon API test (`PATCH …/close` with only `generateSummary`), and a hook e2e test (prompt, edit, failing Bash, subagent, documented SessionEnd payload, then a `resume` SessionStart injects the digest).

- **CI checks relative Markdown links and anchors (#585).** Nothing checked doc links, so a moved plan or renamed heading could leave a dead link (as #582 nearly did for `plans/modules/11-…`). The new `scripts/check-md-links.py` is stdlib-only Python, in the same pattern as `scripts/check-release-docs.py`. It reads the tracked files from `git ls-files` and, for each non-symlink `.md`, checks that every relative inline link, image and reference definition resolves to a tracked file or directory inside the repository, and that a `#fragment` into a Markdown file names a heading (GitHub-style slug, including the `-1` suffix for repeated headings) or an `<a id>`/`<a name>`. The slug keeps code-span text literal and treats `_` as emphasis only outside a word, so a heading such as `` `try_emit_command_invoked` `` keeps its underscores, and headings inside blockquotes count. External URLs (any scheme, and `//host`), fenced code blocks, inline code, HTML comments and YAML front matter are skipped; indented code blocks and HTML `href`/`src` attributes are not parsed. Two areas are excluded as sources: anything under a `vendor/` directory (the vendored PocketFlow docs keep their upstream `.html` and `flow.md` targets unchanged) and the APS templates `plans/**/.*.template.md`, whose targets are placeholders. Before the change, a check with no exclusions found 21 broken links across 675, all in those two areas; with them, 598 relative links (133 with anchors) pass. `scripts/test_check_md_links.py` (unittest) covers missing files and anchors, untracked targets, links that leave the repository, skipped code, comments and front matter, exclusions and heading slugs (including underscores and HTML entities). A new `.github/workflows/docs-links.yml` runs the tests and the check on pull requests and pushes to `main` that touch `**/*.md` or the checker; it uses no third-party action. Renaming a linked non-Markdown file does not trigger it, so such a break surfaces on the next Markdown change.

### Fixed

- **Caller-supplied socket directories keep their mode; the socket is bound privately and linked into place (#515, HARDEN-002).** `serve_on_uds` (`crates/kindling-server/src/lib.rs`) ran `create_dir_all(parent)` and then always `chmod 0700` on the socket's parent, as defence against the umask window between `bind` and the socket's `chmod 0600`. Operator decision (option A): the private helper `prepare_socket_dir` now creates a missing parent with `DirBuilder::mode(0o700)` (every missing level) and sets the leaf to `0700`, re-applies `0700` only when the parent is the kindling home (same `dev`/`ino`), and leaves any other existing directory alone. `bind_private_socket` closes the window instead: it creates a random `0700` staging directory `.kXXXXXX` in the target directory (`tempfile::Builder`, an exclusive `mkdir`, so nothing planted is followed; then `chmod 0700` in case the umask stripped owner bits), binds `<parent>/.kXXXXXX/s` through the parent as given (a relative socket path stays relative; the staging path is at most 11 bytes longer than the final path, so a path within 11 bytes of the `sun_path` limit no longer binds), sets it to `0600`, records its `dev`/`ino`, and `hard_link`s it to the final path, then removes the staging directory (on success, and through `TempDir`'s drop on every error). `link` is used rather than `rename` because it never replaces an existing entry: a regular file, symlink or directory at the socket path still makes startup fail and is left untouched, as before; the error is now `AlreadyExists` with the path named, where it was `EADDRINUSE`. Stale-socket removal, ownership-tracked unlink on shutdown and the client (which does not check socket or directory modes) are unchanged; the TCP transport is not touched. Narrowing the umask around `bind` was rejected because it is process-wide and `kindling-runtime` can host the server. A daemon killed between `mkdir` and cleanup can leave an empty `.k*` directory behind. SECURITY.md "Same-user access" states the rule, including that a group- or world-writable directory without the sticky bit is not safe. Tests in `tests/socket_cleanup.rs`: a `0755` and a sticky `1777` caller directory keep their mode with a connectable `0600` socket and no staging directory left; created directories are `0700`; a `0755` kindling home is kept `0700`; a failed placement in a caller directory (regular file or symlink at the path) leaves nothing behind; a relative socket path binds. Four of the first five failed before the change.
- **Forget redacts the summaries of the forgotten observation's capsules (SUMM-001, #365, schema revision 10).** `forget` only redacted the observation, so a summary restating it stayed retrievable, and after #351 it was returned as the current summary on every query in scope. A read-time check (a correlated `NOT EXISTS` over each summary's capsule links) was built first and held: it raised p50 retrieval from 1.4 ms to 330 ms on a rare unscoped query. The operator chose council option D instead. Revision 10 adds `summaries.redacted INTEGER NOT NULL DEFAULT 0` and moves the work to write time with triggers that only `UPDATE summaries`, so the revision is additive (`minReader` and `user_version` stay 6) and older writers' statements cannot fail: `observations_redact_summaries` (`AFTER UPDATE OF redacted` 0→1, through `idx_capsule_observations_observation`), `capsule_observations_redact_summaries` (a redacted observation linked into a capsule, as an import does), and insert-time redaction folded into `summaries_fts_insert`. It sits in that trigger, after the row is indexed, because SQLite does not order two triggers on one event: a separate trigger could `UPDATE` first and send FTS5 a `'delete'` for a row not yet indexed (the GH-321 failure, on `summaries_fts`). The three `summaries_fts` triggers are guarded on `redacted = 0` like the observation ones, so a redacted summary leaves the index. Each trigger sets `redacted = 1` and overwrites `content` with `[redacted]`. `migrate_010` follows `migrate_009`: one immediate transaction, re-checks row 10, guards `ALTER TABLE` with `pragma_table_info`, drops and recreates the FTS triggers, and backfills (idempotent through `redacted = 0`). Reads filter through `kindling_store::summary_unredacted_sql`: `alias.redacted = 0`, or, on a database below revision 10 opened read-only, the same rule as a `NOT EXISTS` at read time. The current-summary probe applies it inside its subquery, so it still walks `idx_summaries_created_at` over the newest 256 unredacted summaries. Filtered: the current summary (probe and fallback), summary candidates (even with `include_redacted`), `latest_summary_for_scope`, and summary pins (`get_unredacted_summary_by_id`) in retrieval and in hook injection; when the newest summary in scope is redacted and pinned, the current-summary tier stays empty, as for any pinned current summary (#351). Raw accessors still return the row. `SqliteKindlingStore::export_summaries` gains `include_redacted`, matching `export_observations`. The public `Summary` type and the wire format are unchanged. Tests: `crates/kindling-store/tests/schema_revision_10.rs` (fresh schema, forget, forget→close, link after summary, rev-9 backfill, read-only fallback, backfill idempotence, racing opens, a connection open across the migration, 0.5-style writes on a migrated file, `summaries_fts` compared with a fresh index) and service tests for retrieval, pins, pre-compact/session-start, export and import. Benchmark: `retrieve_corpus` main vs branch on a seeded corpus like the issue's (220k observations, 1,100 closed session capsules of 200 observations, one summary each, 10 repos), p50 medians over interleaved rounds on a loaded host: 10 spread forgotten observations: broad unscoped 131.7 → 129.9 ms, rare unscoped 0.892 → 0.923 ms, repo-scoped 20.5 → 17.9 ms, one session 2.66 → 2.71 ms; with the newest 300 summaries all redacted (the whole 256-summary probe window): broad 113.3 → 76.6 ms, rare unscoped 0.871 → 0.927 ms, repo-scoped 21.5 → 19.0 ms, one session 2.63 → 2.61 ms. Every query is within the budget (10% p50 or +0.2 ms, whichever is looser); the broad and scoped medians are dominated by host noise. Candidate ids are identical. The one-off migration took 0.13–0.52 s on that corpus.
- **v1 request bodies deserialize only from a JSON object (GH-301, HARDEN-006).**
  The follow-up GH-216 left open: serde's derived `Deserialize` bound a
  whole-body JSON array to request fields by position on every body route
  except `POST /v1/observations` (its `#[serde(flatten)]` already needs a map).
  `kindling-server` now has a private `json_object` module. `ObjectOnly<T>`
  calls `deserialize_any` with a visitor that implements only `visit_map` and
  hands the map to `T` through `MapAccessDeserializer`, so a sequence is an
  ordinary serde data error. `JsonObject<T>` delegates `FromRequest` and
  `OptionalFromRequest` to `Json<ObjectOnly<T>>`, which keeps axum's rejection
  order and statuses: 415 for a non-JSON content type, 400 for a syntax error,
  422 for a data error (now including an array), and `None` for an optional
  body with no `Content-Type`. The generic-event decoder uses
  `Json::<ObjectOnly<T>>::from_bytes`, so an array maps through
  `WireError::from_json` to `400 invalid_envelope {field: "envelope"}`, and
  `serde_path_to_error` still reports nested field paths through the wrapper.
  `kindling-types` is unchanged: the wrapper sits at the wire boundary only.
  `tests/api.rs` holds a per-route table (`[]`, a positional array, both behind
  leading whitespace, and an object control), and a guard test that parses the
  `.route(` calls in `build_router` and `generic_events.rs` and requires each
  to be in a body-route table or an explicit no-body list.
- **`check-yanked` retries rate limits with backoff, and its network path is tested (#588).** `scripts/check-yanked.mjs`, which `scripts/publish.sh` runs before any dry-run or publish, made one immediate retry on a 5xx or network error and stopped on HTTP 429. It now retries a network error, a timeout, a 5xx or a 429 up to twice, waiting 1 s and then 2 s (`RETRY_BACKOFF_MS`). A `Retry-After` header (delta-seconds or an HTTP date) lengthens a wait but is capped at 10 s (`MAX_RETRY_DELAY_MS`), and the whole run shares one budget of 32 retries (`MAX_TOTAL_RETRIES`), so persistent rate limiting across the ~350 index files fails closed after at most 32 waits of up to 10 s each (spread over 8 concurrent workers) instead of stalling a release; a failure after the budget is spent reports `(no retries left for this run)`. Other statuses, such as 404, are still not retried. The check stays fail-closed, dependency-free and without an override: a version it still cannot confirm exits 2. `main()` is now exported and takes an optional `deps` argument (`fetch`, `sleep`, `timeoutMs`, `retryBudget`, `stdout`, `stderr`) so `scripts/test_check_yanked.mjs` can drive the network path in-process with a stub fetch and a recording sleep, without the network or real waits. New cases cover 503 then 200, 503 on every attempt, 404 with no retry, 429 then 200, `Retry-After` honoured and capped, 429 on every attempt, the shared retry budget, a timeout, a network error, and a yanked version over the network path (exit 1). The CLI, its arguments and its exit statuses are unchanged; per-PR CI is unaffected.
- **The hook's ignored-field warning covers undecodable results (#597).** Since #591/#601, `HookInput::deserialize_lenient` (crate-private) returns one `ignored` list holding both wrong-typed known fields and a `tool_result`/`tool_response` that `Value` cannot hold for a tool whose result capture reads (Bash). The private `run_hook_inner` in `crates/kindling/src/hook/mod.rs` still printed that list as `ignored field(s) with an unexpected type: …`. It now prints `ignored field(s) that could not be read: …`, which is true of both. Only the stderr text changes: the list, `HookInput`, the public `Deserialize` impl, `map_capture` and `run_hook`'s exit code are unchanged. `umbrella.rs` now pins the full line for a wrong-typed `tool_error` and for a Bash `tool_response` nested 200 deep, holding `1e999` and holding `\ud800`, and checks the last three never say `unexpected type`; the two exact-match assertions in `e2e.rs` take the new text.
- **Pin lines in injected context honour empty-string fallbacks (GH-537).** `kindling-server`'s private `inject::format_pin_line` matched only on `Option`, so `Some("")` for `ResolvedPin.note` or `.content` skipped the documented Node fallbacks (`note || 'Pin'`, `content ? … : '(no content)'`), in which `""` is falsy. An empty pin note can reach it because `POST /v1/pins` stores `note: ""` as given, and empty target content passes through `KindlingService::pins_to_resolved` unchanged. The formatter now filters empty strings before the fallbacks; whitespace-only strings, which are truthy in JS, render unchanged, and the UTF-16 preview truncation is untouched. Output of the public `format_session_start*` and `format_pre_compact` (and so the `/v1/context/session-start` and `/v1/context/pre-compact` text) changes only for empty notes or content; signatures, `ResolvedPin` and stored pins are unchanged. Test: `inject::tests::empty_pin_note_and_content_use_the_node_fallbacks` (empty note, empty content, both, and whitespace-only, through both formatters); it failed before the change.
- **The hook's executable extractor parses `env` options and their operands (#541).** `extract_command_name` (`crates/kindling/src/hook/filter.rs`), used by `mapping.rs` for the Bash `provenance.command`, skipped every dash word after `env` and took the first other word as the executable, so the operand of `-u`, `-C`, `-P` or `--unset` was recorded instead. A new `skip_env_arguments` walks `env`'s options as `env` does (option parsing stops at `--`, a lone `-`, or the first `NAME=VALUE`, matching GNU's `+` optstring): short clusters (`-iuFOO`, `-0iv`), attached or separate operands for `-a`/`-u`/`-C`/`-P` and `--argv0`/`--unset`/`--chdir`, optional-argument signal options (`--default-signal[=SIG]` and friends, operand only after `=`), and the no-argument flags. It declines (no executable) rather than guess on `-S`/`--split-string`, unknown or abbreviated options (getopt prefix matching is not reproduced), `-L`/`-U` (FreeBSD only), `--help`/`--version`, a missing operand or a shell operator in its place, and a dash word after option parsing stops, and `env` with options or assignments but no command before a shell operator (the old `saw_env_arg` branch skipped to the next command, so `env -u FOO | grep` recorded `grep`). The union of GNU coreutils 9.7 and BSD `env` options is accepted, so `-C` (GNU only) and `-P` (BSD only) both parse. The duplicate extractor in `kindling-service`'s `sanitize_provenance_map` (`crates/kindling-service/src/filter/secrets.rs`) has the same gap and is not changed here. Table-driven cases: `hook::filter::tests::env_wrapper_skips_option_operands_or_declines`.
- **The service's executable extractor matches the hook's (#653).** `kindling-service`'s private `extract_command_name` (`crates/kindling-service/src/filter/secrets.rs`, used by `sanitize_provenance_map` for `command`/`cmd` provenance) gets the same `skip_env_arguments`, `env_long_option_takes_next_word` and `env_short_options_take_next_word` as the hook (#541), and the same decline when `env` has arguments but no command before a shell operator. The copies stay separate rather than shared, to avoid adding a public `kindling-service` function; instead the hook's #541 table is now an `ENV_WRAPPER_CASES` const, and `hook::filter::tests::service_extractor_agrees_with_hook` runs every case through the public `kindling_service::filter::sanitize_observation_with_evidence` and asserts the persisted `provenance.command` equals the hook's result. Service-side cases: `filter::secrets::tests::env_wrapper_skips_option_operands_or_declines`.
- **The hook's stdin parse survives a tool result `Value` cannot hold (#511, #601).** `KnownFieldsVisitor` decoded `tool_result` and `tool_response` into `serde_json::Value`. `Value` decoding has a 128-level recursion limit and rejects out-of-range numbers and lone surrogates, and an error at that point failed the whole stdin parse, although only Bash's result is read (`format_tool_content`). There are now two entry points over one visitor, `KnownFieldsVisitor<R: HeldResult>`, which differ only in how a result key is held while the object is read. The public `impl Deserialize for HookInput` uses `R = Value`: it is generic over any `Deserializer` and decodes the result for every tool, exactly as in 0.5.0, so an undecodable result still fails that parse. The binary's stdin path (`hook/mod.rs`) calls the crate-private `HookInput::deserialize_lenient`, now typed to `&mut serde_json::Deserializer<R>`, which uses `R = Box<RawValue>` (serde_json's `raw_value` feature is enabled for `eddacraft-kindling`). serde_json finds the end of a raw value with the same non-recursive scan it uses to skip an unknown key, so no input limit is added or removed. Once the object is read, the raw text is decoded for every tool; when that fails the field reads as absent, and it is reported in `ignored` (like a wrong-typed field) only when `mapping::tool_reads_result` says capture reads it, which is true for Bash alone. Any payload 0.5.0 accepted therefore gives an identical `HookInput` through both paths, and the public API is unchanged from 0.5.0: #591 had first decoded results only for Bash and made the public impl depend on serde_json's raw-value support, which #601 reverted before release. Invalid UTF-8 inside a result still fails the stdin parse, because a raw value must be a valid `str`; Claude Code's JSON output is always valid UTF-8. The tests cover a result that cannot be decoded (200- and 100000-deep arrays, a deep object, `1e999`, `\ud800`) under either result key and on either side of `tool_name`, for Read (absent, not reported) and Bash (absent, reported), plus a run of the `post-tool-use` binary (`umbrella.rs`); the public impl with serde's `MapDeserializer` and with `serde_json::from_value`; and field-for-field agreement of the two paths across tools and result shapes.
- **Store open canonicalises the parent directory before `SQLITE_OPEN_NOFOLLOW` (#468).** SQLite's unix VFS with that flag rejects a symlink in any path component, not only the last, so a linked `KINDLING_HOME` or macOS `$TMPDIR` under `/var` failed with "unable to open database file". `open_database` still creates the parent, then `std::fs::canonicalize`s it and opens the canonical parent plus the original filename. `NOFOLLOW` is kept so a symlink as the database file is still refused (the 1da9204 path-injection hardening). Path-injection tests (`..`, URI names, NUL) are unchanged. The `failpoints` workflow no longer sets `TMPDIR` to `${{ runner.temp }}`; that was a workaround for this bug. Removing it showed that the first recovery pass could take writer admission before the capture that opened the project, so a 500-capsule backlog on macOS FULLFSYNC could hold that request past 500 ms. The pass now starts after that request holds admission (`service_for` still starts it on open).
- **Recovery awaits writer admission off the blocking pool (GH-518).** `AppState::recover_abandoned` ran inside `spawn_blocking` and called `admission.blocking_lock()` per capsule (and in the reader-fallback listing), so a pass queued behind a foreground write parked a blocking-pool thread while the write held the async FIFO `admission` mutex; with the pool saturated this could starve foreground blocking jobs. The pass is now an async task (`tokio::spawn` for the first pass and the hourly pass): it lists candidates on a reader in one blocking job, then per capsule awaits `admission.lock_owned()` on the runtime and moves the guard into a short blocking job that takes the writer lock and closes that one capsule. FIFO order with captures and capsule closes, per-capsule writer locking, `recovery_cancelled()` checks before and after admission, and the #468 ordering (first pass kicked only after the opening write holds admission) are unchanged. Without a tokio runtime, `service_for` runs the pass on a plain thread driving a current-thread runtime. Panics in a step are re-raised on the pass task; the hourly pass still logs them. Tests: `recovery_waiting_for_admission_does_not_hold_a_blocking_worker` (runtime with `max_blocking_threads(1)`, admission held, a read must still run; failed before the change) and `first_pass_runs_without_a_tokio_runtime`.
- **Embedded-daemon shutdown is cancellation-safe (GH-519).** `kindling-runtime`'s `ServerHandleSlot::shutdown` used to `take()` the `EmbeddedDaemon` out of the shared slot and then await its `JoinHandle`. A caller dropping that future mid-await dropped the `JoinHandle`, detaching the serve task and leaving the slot empty for any later `abort_and_join`, contrary to the slot's "never drops a live `JoinHandle`" invariant. Shutdown now signals `ServeHandle::shutdown` under the lock and waits through `join_in_place`, a `poll_fn` that polls the `JoinHandle` where it sits in the slot and clears the slot in the same critical section once the task completes (a completed `JoinHandle` must not be polled again). The bound-expired path aborts in place and joins the same way. Dropping the future therefore drops nothing the slot owns: the slot stays `closed` (no new spawn) and keeps the draining task. One shutdown at a time is assumed, since a `JoinHandle` wakes only its last poller; `Runtime::shutdown(self)` guarantees that. No public API change. Tests: `spawn::tests::cancelled_shutdown_keeps_the_daemon_owned` (slot-level, a task that ignores the stop request; a later shutdown aborts and joins it) and `tests::a_cancelled_shutdown_leaves_the_embedded_daemon_owned` (real embedded daemon held mid-drain by a stalled request; the outer timeout cancels `Runtime::shutdown`, then the slot still owns the live task and a later slot shutdown drains it and removes the socket). Both failed before the change.
- **Runtime shutdown propagates the embedded daemon task's outcome (GH-513).** `ServerHandleSlot::join_in_place` matched `Poll::Ready(_)` and dropped the task's `Result<Result<(), ServerError>, JoinError>`, and `ServerHandleSlot::shutdown` returned `Result<(), Aborted>`, so `Runtime::shutdown` could only report `ShutdownTimedOut`. `join_in_place` now resolves to `Option<DaemonExit>` (the joined result, `None` for an empty or poisoned slot), and `shutdown` returns `Result<(), ShutdownError>` with crate-private variants `Aborted`, `Failed(ServerError)` and `Panicked(String)`. `classify_exit` decides: `Ok(Ok(()))` is clean (a requested stop or an earlier idle-out); `Ok(Err(ServerError::AlreadyRunning(_)))` is clean, because it is the signature of a daemon that lost the PID-lock race at startup (`acquire_pid_lock` is serve's first fallible step on UDS) while the client attached to the winner, and the `overlapping_embedded_starts_shutdown_cleanly` test depends on it; any other `ServerError` is `Failed`, since `run_until_drained` returns `Ok` on a requested stop, so an error never comes from the stop itself; a panicking `JoinError` is `Panicked`, with the `&str` or `String` payload (or a placeholder), and is not resumed in the caller; a cancelled `JoinError` is clean, because the only aborts of a task that is still in the slot come from an earlier bounded shutdown that already returned `Aborted` (`abort_and_join` and `AbortOnDrop` take the task out first). `Runtime::shutdown(self)` consumes the runtime, so at the public level a cancelled join is only reachable through tokio runtime teardown. Public API (`kindling-runtime`, `embedded-daemon` feature): `RuntimeError::DaemonFailed(#[source] kindling_server::ServerError)` and `RuntimeError::DaemonPanicked { message: String }`, additive on the `#[non_exhaustive]` enum. `DaemonFailed` displays as "the embedded daemon failed" and returns the `ServerError` from `source()`, rather than repeating it in the message, so an error-chain reporter prints it once. `ServerError` is not re-exported. The GH-507 bound (abort and return at once) and the GH-519 cancellation safety (the task leaves the slot only once finished, in the same critical section) are unchanged: only the value `join_in_place` resolves to changed. A finished task that `start_serve` replaces on a later spawn still has its result dropped; only the latest daemon's outcome is reported. Tests: `spawn::tests::shutdown_reports_the_daemon_error`, `shutdown_reports_a_daemon_panic` (both failed before the change), `shutdown_after_a_lost_lock_race_is_ok`, `shutdown_after_a_clean_exit_is_ok`, `shutdown_of_a_task_already_aborted_is_ok`, and `tests::shutdown_reports_how_the_embedded_daemon_task_ended`, which swaps a task with a known outcome into a started runtime's slot and checks the public mapping.
- **Serve ownership outlives a cancelled serve future (GH-520).** `serve_with_state` held the `PidGuard` as a local of the serve future, and `serve_on_uds`/`serve_on_tcp` removed the socket or port and token files after `run_until_drained` returned. Dropping the future (an outer timeout, `select!`, or `ServerHandleSlot::shutdown`'s `task.abort()` after its bound) skipped the drain, dropped the guard and released the lock while `spawn_blocking` database work holding `RequestGuard`s could still be committing. A new `ServeOwnership` now owns the `PidGuard` plus the rendezvous files (`Rendezvous::Socket` with the bound inode, or `Rendezvous::File` for the port and token files, registered right after bind/publish). Its `Drop` calls the new `Activity::release_when_drained`, which closes admission, parks the release in a one-shot slot, and runs it at once if nothing is in flight; otherwise `publish_leave` runs it when the in-flight count reaches zero with `CLOSED` set, on whichever thread drops the last guard. The slot is taken under a mutex, so the parking side and the last leave cannot both run it. The release is synchronous and owned by the `Activity`, not by a spawned task, so it does not depend on the runtime outliving the serve future. On the normal path `run_until_drained` has already drained, so the release runs immediately, in the same order as before (rendezvous files, then PID file, then unlock). Side effects: a `set_permissions` failure after bind now unlinks the bound socket, and a failed port-file write now removes the port file as well as the token. No public signature changes. Recovery passes still hold no request guard, so a pass step already running on the blocking pool is not waited for (unchanged). Tests: `cancelled_serve_keeps_ownership_until_admitted_db_work_drains` (real UDS daemon, a retrieve stalled in the database, serve task aborted: the lock, PID file and socket stay until the read is released; failed before the change), `dropped_ownership_keeps_rendezvous_files_and_lock_until_work_drains`, `dropped_ownership_with_nothing_in_flight_releases_at_once`, and three `Activity` tests, including a two-thread race between parking and the last leave.
- **Embedded-daemon shutdown bound covers the whole call (GH-507).** `ServerHandleSlot::shutdown` wrapped only the graceful `join_in_place` in `tokio::time::timeout`; on expiry it called `task.abort()` and then awaited an unbounded `join_in_place`. `JoinHandle::abort` takes effect only when the task next returns `Pending`, so a serve task inside synchronous work (a blocking call on a runtime worker) held `Runtime::shutdown` past `shutdown_timeout`, contrary to the documented bound. Past the bound the slot now aborts the task in place (`abort_in_place`) and returns `Aborted` without awaiting it, clearing the handle only if the task has already finished. The GH-519 property holds: no live, un-aborted `JoinHandle` leaves the slot, and the aborted handle stays there until it finishes or the slot is dropped; an aborted task is cancelled at its next `.await` whether or not its handle is held. Since GH-520 the PID lock and rendezvous files are released by the last in-flight guard after the serve future is dropped, so returning before the aborted task unwinds does not let a second daemon open the database under it. `RuntimeError` and the public signatures are unchanged. Test: `shutdown_past_its_bound_returns_while_the_task_is_in_sync_work` blocks the task on a `std::sync::mpsc` gate and asserts `shutdown(50 ms)` returns `Aborted` while the gate is still held (a 30 s outer timeout only detects the old unbounded wait; no tight wall-clock bound).
- **Isolated keyed-gate repetitions each get their own process (GH-506).** `kindling-bench --only-group keyed-durable --runs N` called `workloads::run_group_with` in the harness process for every repetition, so with `--isolated-process` (or `--measurement-scope isolated-child`) all N samples came from one process while each was labelled `isolated-child`. The single-child spawn in `run_groups_isolated` is now `workloads::run_group_isolated` (one fresh `current_exe` child per call, passing the full profile as `--profile-json` and forwarding `--data-dir`), and the `--runs` loop calls it once per repetition in isolated mode; in-process mode is unchanged. `ResourceSummary` gains `processId` (`Option<u32>`, the sampling process's pid) so a report shows which process measured each group or run. Test: `tests/isolated_runs.rs` runs `--runs 2` under both isolated flags and asserts each run's `processId` differs from the harness pid and from the other run (failed before the change), and that in-process runs report the harness pid. The release gate scripts use in-process mode and are unaffected.
- **A hand-run isolated `--only-group` is measured in a child process (#608).** `kindling-bench --only-group <group> --isolated-process` (or `--measurement-scope isolated-child`) without `--runs` called `workloads::run_group_with` in the process started by hand, so its sample was labelled `isolated-child` while `resources.processId` was the harness pid. `--only-group` is also the child entry that `workloads::run_group_isolated` spawns, so the two cases are now told apart by a hidden `--harness-child` flag (`workloads::HARNESS_CHILD_FLAG`) that only `run_group_isolated` passes. In isolated mode without the marker, `main` spawns the group through `run_group_isolated`, as the GH-506 `--runs` path does; with the marker it measures in-process, as before. Spawning was chosen over refusing the combination because it reuses the existing spawner and keeps a single isolated group runnable by hand; it cannot recurse, since every spawned child carries the marker. The marker is refused ("`--harness-child` is internal") unless it comes with `--only-group`, isolated measurement and no `--runs`. In-process `--only-group` and the `--runs` paths are unchanged. Test: `tests/only_group_isolated.rs` runs `--only-group direct-service` under both isolated flags and asserts `processId` differs from the harness pid (failed before the change), and checks that the marked child entry and in-process runs report their own pid and that a misplaced marker is refused. `kindling-bench` is `publish = false`.
- **The keyed-durable gate times only delivered ordinary writes (GH-514).** `keyed_durable_group` timed every `SpooledClient::append_observation` that returned `Ok` as an `ordinary-append-mixed` sample, but the spooled client returns `Ok(AppendOutcome::Spooled)` when it buffers a write to the spool, so a local file append could stand in for a daemon append in a gated metric, and the next delivered call's latency also included replaying it. The loop now records through `DeliveredAppends`, which keeps a sample only for `AppendOutcome::Delivered` and counts `Spooled` outcomes, including warmup writes, since the first measured call replays them. `WorkloadMetric` gains `spooled` (`usize`; `#[serde(default)]`, omitted from the JSON when zero, so older reports and child-process output still parse). `gate::evaluate` returns an error naming the run, the metric and the count when a gated metric has any spooled writes, before the empty-samples check, so `--runs` exits non-zero with no verdict instead of a `pass`. The crate stays unpublished and `kindling-client` is unchanged. Tests: `a_gated_metric_with_spooled_writes_is_refused` (the gate passed such a run before the change), `spooled_count_round_trips_and_defaults_to_zero`, and `workloads::tests::only_delivered_appends_are_samples`.
- **The daemon group's `spooled-append-warm` times only delivered writes (GH-612).** `daemon_group` timed every `SpooledClient::append_observation` that returned `Ok` as a `spooled-append-warm` sample, including `AppendOutcome::Spooled` (a local spool append that never reached the daemon), so the metric could mix local buffering with daemon round trips, and the next delivered call's latency also included replaying it. This is the GH-514 fix applied to the ungated daemon metric: the warmup and timed loops now record through `DeliveredAppends` (new `warm_up` and `measure` methods over a `SpooledClient` and an index range), so only `Delivered` outcomes become samples and `Spooled` ones, warmup included, go to the metric's `spooled` count (omitted from the JSON when zero). The gate and `GATED_METRICS` are unchanged; `spool_group`'s unavailable-daemon client moved into `unavailable_client` so the test can reuse it. Test: `workloads::tests::spooled_append_warm_counts_spooled_writes_instead_of_timing_them` drives two warmup and three timed writes through a spooled client with no daemon and expects no samples and five spooled; with the loops' pre-change behaviour (every `Ok` timed, warmup ignored) it reports three samples and no spooled writes.
- **The ext4 gate reads the mount visible at the data directory (GH-516).** `filesystem::fs_from_mountinfo` parsed only each `/proc/self/mountinfo` line's mount point and fstype and returned the deepest mount point containing the directory, ignoring the mount id and parent id fields. A mount hidden by a later mount on an ancestor directory (ext4 on `/a/b`, then tmpfs over `/a`) was still chosen, so `DurabilityInfo::for_dir` could report ext4 and qualify the release gate for a tmpfs directory. The parser now keeps the id and parent fields and walks the mount tree from the process root: the bottom `/` mount, the one whose parent is not in the table (the kernel omits mounts outside the process root). Like the kernel's own lookup, the walk does not climb a mount stacked on `/`, which is reachable only after a `chroot` (the old code preferred the later line there, so an ext4 bind over a tmpfs root could read as ext4). Each further path prefix moves to the mount attached there to the currently visible mount, then to the top of any stack on that point (`parent` = the mount below, same mount point, which also handles propagation-tucked mounts listed after the mount on top of them). Mounts whose parent is covered are skipped; the walk is bounded by the table length. A relative path, a table with no root mount, or a table with any non-blank line that does not parse gives `None` (skipping a malformed covering line would expose the mount under it) (`unknown`, which cannot pass the gate). The macOS `fs_from_bsd_mount` path kept the deepest-mount rule, since BSD `mount` output carries no parent links (GH-613, below, changes it). No public signature changes. Tests in `tests/keyed_gate.rs` cover a covered mount, a mount made on top of the covering mount, a stack on one mount point (including a tucked mount), a stack on `/` that the lookup does not climb, escaped mount points through the tree, a malformed line, and the no-root and relative-path cases; five failed before the change. An independent verifier confirmed the covered, stacked and tucked cases against `stat -f` in a user and mount namespace. On the build host the result matched `findmnt -T` for `/`, `/tmp`, `/home`, `/srv/media01`, `/proc`, `/dev/shm` and `/run`.
- **An unresolvable benchmark directory reports `unknown` (GH-614).** `filesystem::filesystem_of` fell back to the path as written when `std::fs::canonicalize` failed (a missing or unreadable directory). Both mount lookups compare path components textually, so `..` was not resolved: `/mnt/ext4/../tmpfs/run` read as under `/mnt/ext4`, and `DurabilityInfo::for_dir` could report a disk filesystem and qualify the ext4 release gate for a directory that is really on tmpfs. A directory that cannot be canonicalized now gives `unknown`, which cannot pass the gate, matching the GH-516 rule for a relative path or an unreadable mount table. No public signature changes. Test: `a_directory_that_cannot_be_resolved_is_unknown` in `tests/keyed_gate.rs` (a missing directory and `missing/../src` under the crate directory; it read ext4 on the build host before the change).
- **The macOS filesystem lookup skips a covered mount (GH-613).** `filesystem::fs_from_bsd_mount` returned the deepest mount point in BSD `mount` output that contained the data directory, so a mount hidden by a later mount over it or over an ancestor (hfs on `/a/b`, then msdos over `/a`) was still chosen, and `DurabilityInfo::for_dir` could qualify a result for a filesystem the directory is not on. BSD `mount` output has no parent ids (the GH-516 Linux fix walks mountinfo's parent links), but it lists mounts in mount order: `mount` reads `getfsstat`, which walks the kernel's mount list, and each new mount is appended to it. A mount is now dropped when a later line's mount point is the same as, or an ancestor of, its own; the deepest remaining mount containing the path wins. A mount made later beneath the covering mount comes after it and stays visible, and a later mount on `/` covers everything before it (XNU moves the root to the new mount, unlike the Linux lookup, which does not climb a stack on the process root). Union mounts are not modelled, nor is a root switched onto a disk image (Recovery, installers), which XNU lists after the mounts it kept. Output with any non-blank line that does not parse now gives `None` (`unknown`), as for mountinfo, since skipping a malformed covering line would expose the mount under it. No public signature changes. Tests in `tests/keyed_gate.rs` cover a mount covered from an ancestor, a stack on one mount point, a mount made on top of the cover, uncovered nested mounts, a stack on `/`, and a malformed line; the covered, `/`-stack and malformed cases failed before the change. They use synthetic `mount` output: no macOS run was possible, and the release-candidate APFS workflow was not dispatched.
- **The keyed-durable gate checks every run's durability classification (GH-539).** `gate::evaluate` compared each run's `filesystem` with run 1's but took `durabilityMeasured` from run 1 alone, and never checked the flag against the filesystem. A set of ext4 runs where a later run recorded `durabilityMeasured: false` was gated on run 1's `true` and could `pass`, and a record of `tmpfs` with `durabilityMeasured: true` was treated as another disk filesystem and reported `not-applicable` with a zero exit. The per-run loop now also requires each run's flag to equal `filesystem::durability_measured(filesystem)`, which, with the existing same-filesystem check, makes every run's flag agree with run 1's. A mismatch returns an error naming the run, so `--runs` exits non-zero with no verdict, as for a spooled or empty gated metric. The report shape and the outcomes for consistent runs are unchanged; the crate stays unpublished. Tests in `tests/keyed_gate.rs`: `a_later_run_recorded_as_unmeasured_is_refused` (was `pass`), `a_first_run_recorded_as_unmeasured_is_refused` (was `not-measured`) and `a_memory_filesystem_recorded_as_measured_is_refused` (was `not-applicable`) all failed before the change.
- **The keyed-durable group stops its mixed keyed writer on early exit (GH-549).** `keyed_durable_group` spawned the 5/s `paced` keyed writer with `tokio::spawn` and then ran the ordinary window loop, whose `append_observation(...).await?` could return early; the only join was after the loop. A failed ordinary append, or a caller dropping the group future, dropped the `JoinHandle`, and dropping a tokio `JoinHandle` detaches the task, so the writer kept sending to a daemon whose runtime and temp home were being torn down. The window now runs through a new crate-private `beside(background, foreground)` helper: it spawns the background inside an `AbortOnDrop` guard, and when the foreground fails it aborts the task and awaits it before returning the foreground error (the background's own result is discarded); when the returned future is dropped, the guard aborts the task, which stops at its next await point, since a drop cannot wait. On success both results are returned as before, and the writer is spawned immediately before the ordinary window starts, as before, so the measured workload is unchanged. The crate stays unpublished. Tests: `workloads::tests::beside_cancels_and_joins_the_background_when_the_foreground_fails` (the writer is gone, with no further polling, when `beside` returns) and `beside_cancels_the_background_when_it_is_dropped` both failed against the pre-change spawn-then-`?` shape, plus `beside_returns_both_results_when_the_foreground_succeeds`. `open_loop` and `concurrent_appends` still drop their remaining `JoinHandle`s when one task fails; they are outside this issue.
- **The open-loop and concurrent-append workloads stop every task on early exit (GH-635).** Follow-up to GH-549. `open_loop` (the keyed-durable group's open-loop step) and `concurrent_appends` (the daemon group's concurrent writers) spawned one tokio task per send or writer, then awaited the `JoinHandle`s in order with `??`. The first failure returned and dropped the remaining handles, and dropping a tokio `JoinHandle` detaches its task, so the other sends and writers kept writing to a daemon whose runtime and temp home were being torn down; a caller dropping the group future did the same. Both now run their tasks through a new crate-private `join_all`, which spawns them into a `tokio::task::JoinSet`. At the first task to fail, in the order they finish, it calls `JoinSet::shutdown`, which aborts and joins every other task before the error returns; a panic is returned as the `JoinError`, as before. When the returned future is dropped, the `JoinSet`'s own drop aborts every task still running, which stops at its next await point, since a drop cannot wait. Outputs are kept in spawn order by index, so on success the samples come back in the same order as before. The writes go through a new crate-private `Appender` trait, implemented for `Client` with the same calls as before (`append_observation(input(index), ..)` and `keyed_append`), so tests can drive the failure path with a fake. The timed sections are unchanged: no await was added inside them, and on success both workloads still wait for every task. The crate stays unpublished. Tests: `workloads::tests::open_loop_stops_every_send_when_one_fails`, `concurrent_appends_stops_every_writer_when_one_fails`, `open_loop_stops_every_send_when_it_is_dropped` and `concurrent_appends_stops_every_writer_when_it_is_dropped` all failed against the old in-order join (19 sends, 3 writers, 5 sends and 4 writers left running); they check that no task holds the fake's shared counter when the workload returns (or soon after it is dropped) and that the write count stops moving. Plus `join_all_keeps_the_given_order_when_tasks_finish_out_of_order` and `workloads_return_every_sample_when_no_write_fails`.
- **Yanked-crate publish gate (GH-584).** `cargo build` does not warn about a
  yanked version already in `Cargo.lock`, so v0.5.0 published a lockfile
  pinning `serde`, `serde_core` and `serde_derive` 1.0.229 and
  `pin-project-lite` 0.2.17, all yanked before publication (the KINTEG-015e
  post-publish install surfaced the warnings). New
  `scripts/check-yanked.mjs` (dependency-free Node) reads every crates.io
  package in the lockfile from the sparse index (`index.crates.io`) and exits 1
  on a yanked version or 2 when it can't confirm one, failing closed.
  `scripts/publish.sh` runs it before both the workspace dry-run and the real
  publish, with no override. It stays out of the `release.mjs` preflight,
  which is offline and read-only by contract, and out of per-PR CI, where an
  upstream yank would turn unrelated PRs red. Tests: `test_check_yanked.mjs`
  against a local fixture index (no network), and `release_scripts` stubs
  `node` to prove the check runs first and stops both modes on failure. The
  lockfile moves `pin-project-lite` to 0.2.19.
- **A push no longer cancels a dispatched failpoints release check (#548).**
  The `failpoints` workflow's concurrency group was `failpoints-${{ github.ref }}`
  with `cancel-in-progress: true` for every trigger, so a qualifying push to
  `main` cancelled a `workflow_dispatch` run on `main` (the KINTEG-015e release
  check) for an older commit. A dispatched run now gets its own group,
  `failpoints-dispatch-<run_id>`, with `cancel-in-progress` off; push and
  `pull_request` runs keep the per-ref group and still cancel the run they
  supersede.
- **A provider-only change runs the failpoints workflow (#552).** The
  `failpoints` suite (`cargo test -p kindling-store -p kindling-server
  --features test-failpoints`) compiles `kindling-service`, which depends on
  `kindling-provider`, but the workflow's `push` and `pull_request` `paths`
  filters listed store, service, server and types without provider, so a change
  only under `crates/kindling-provider/` skipped the crash suite. Both filters
  now include `crates/kindling-provider/**`. `cargo tree -p kindling-store -p
  kindling-server --features test-failpoints -e normal,build,dev` (also for the
  Windows target) lists exactly those five workspace crates, so the filters
  now match the suite's dependency graph.
- **Keyed operations keep a local project-header rejection (GH-538).** `transport::request_inner` rejects an empty or NUL project root in `validate_outgoing` before connecting, but `request_attempt` folded that `ClientError::InvalidRequest` into `AttemptFailure { sent: false, message: "HTTP request could not be built" }`, and the keyed methods map every unsent failure to `Unavailable`. The rule now lives in `transport::invalid_project` (still used by `validate_outgoing`), and `Client::append_generic_event`, `lookup_generic_event` and `forget_generic_event` check it before their first attempt: no connect, spawn, recovery re-send or retry. The errors mirror the client's existing mapping of the daemon's 400 `missing_project` answer, so a local and a remote rejection match by variant, field and code (the messages differ): append gives `RejectedPayload(InvalidEnvelope { field: "project" })`, lookup and forget give `InvalidRequest { code: "missing_project" }`. No variant is added to the public error enums; which existing variant these methods return for this input changes. `request_attempt` still reports other `InvalidRequest` failures (a request the builder refuses, such as an unusable TCP token) as `Unavailable`. Test: `invalid_project_root_is_a_local_validation_error` (`crates/kindling-client/tests/generic_events.rs`) drives all three methods with `""` and a NUL root against a live listener and asserts the typed errors, no spawn and no connection; it failed before the change with `Unavailable { message: "HTTP request could not be built" }`.
- **`kindling-client` bounds response-body buffering (HARDEN-001, #512).** `transport::exchange` collected the body with `BodyExt::collect()` and no byte cap; `send_http` bounded time only. A private `MAX_RESPONSE_BYTES` constant (64 MiB) now feeds a new `collect_body`, which rejects a `size_hint().lower()` (the declared `Content-Length`) over the cap before reading, then collects through `http_body_util::Limited`, mapping `LengthLimitError` to `ClientError::Http("response body exceeds the N-byte limit")`. Option A of the work item's maintainer decision (2026-12-15): no new `ClientError` variant (the enum is not `#[non_exhaustive]`) and no builder knob. `exchange` takes the cap as a parameter so the unit tests in `transport.rs` exercise the declared and streamed (endless chunked) over-cap paths with a 64-byte cap over a UDS pair and plain TCP loopback; `tests/response_cap.rs` checks the real 64 MiB cap through `Client::health` on UDS and TLS TCP with a peer that declares `CAP + 1` and sends no body.

### Changed

- **Loopback TLS moves from the deprecated `ring` provider to `aws-lc-rs` (GH-696).** Operator decision on #696 (2026-12-17): `aws-lc-rs` now, ahead of the shared foundation's CRYPTO-001 provider decision, since every KCRYP item is still Draft and anvil's kindling 0.5 adoption (KFIT-005) waits on this. `crates/kindling-server/src/tcp.rs` (`provider()`) and `crates/kindling-client/src/transport.rs` (`tls_provider()`) each build one `CryptoProvider` from `rustls::crypto::aws_lc_rs::default_provider()` with an explicit `kx_groups` order: `X25519MLKEM768`, `X25519`, `SECP256R1`. The list is explicit rather than taken from rustls's defaults, so the order cannot change with the resolved rustls version or its `prefer-post-quantum` feature. The classical fallbacks keep mixed versions working: a 0.5.0 peer used `ring`'s classical groups (X25519, P-256, P-384), so the two settle on X25519. Both configs pin `rustls::version::TLS13` instead of `with_safe_default_protocol_versions()`, so a `tls12` feature turned on elsewhere in an embedder's graph cannot enable TLS 1.2 on this transport. The server certificate key is chosen explicitly (`rcgen::KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)`), which was already `generate_simple_self_signed`'s default. The two providers stay duplicated because `kindling-client` depends only on `kindling-types`; each names the other. The `#[allow(deprecated)]` on provider selection is gone. Manifests: `tokio-rustls` `0.26.6` with `default-features = false, features = ["aws_lc_rs"]` (0.26.6 requires rustls 0.23.27, which has `X25519MLKEM768`), and `rcgen` with `aws_lc_rs` in place of `ring`. `cargo tree -e normal -i ring --target all` prints nothing for `kindling-client` and `kindling-server`; `ring` remains in `Cargo.lock` only as `rustls-webpki`'s inactive optional dependency. The lockfile adds `aws-lc-rs` 1.20.0 and `aws-lc-sys` 0.48.0. Build prerequisites (non-FIPS `aws-lc-sys`, cc builder): a C compiler; `clang-cl` for `aarch64-pc-windows-msvc` (`aws-lc-sys` `builder/cc_builder.rs`); no CMake, Go or bindgen. rustls's `aws_lc_rs` feature turns on `aws-lc-rs/prebuilt-nasm`, so x86_64 Windows without NASM falls back to the crate's prebuilt NASM objects (`AWS_LC_SYS_PREBUILT_NASM=0` disables that). Tests: `kindling-server` `tcp::tls_tests` (the real `identity()` negotiates `X25519MLKEM768` over TLS 1.3 with a current client, negotiates X25519 with a classical-only client, and its certificate carries the id-ecPublicKey and prime256v1 OIDs) and `kindling-client` `transport::tls_tests` (the real `configured_tcp_credentials()` connector negotiates `X25519MLKEM768` with a current daemon and X25519 with a classical-only one). CI: `rust.yml` runs both `tls_tests` modules in `windows-tcp`, adds `tls-macos` (the TCP round-trip and both `tls_tests` on macOS) and `windows-arm64-build` (`kindling-client` and `kindling-server` for `aarch64-pc-windows-msvc`). Release cross-build: zig 0.15.2's (and 0.14.1's) Mach-O linker segfaults linking the aws-lc-sys static archive (reproduced with a C program calling one AWS-LC function; cargo-zigbuild reports it as a bare exit 1), so both Apple targets failed. `_cross-build.yml` moves to zig 0.16.0, which links it; cargo-zigbuild stays 0.23.0.
- **v1 extractor rejections render as the JSON error body (GH-677).** Operator decision on #677 (Part 1). `ApiError` (`crates/kindling-server/src/error.rs`, re-exported from `kindling-server`) becomes `#[non_exhaustive]` and gains `Rejection(Rejection)`, where `Rejection` is a struct with private `status` and `message` fields (an extractor rejection's own status and its `body_text()`), so only the server can build one. It renders through the same `{ "error": … }` path as the other variants, with no `code` field. Crate-private constructors (`from_json_rejection`, `from_query_rejection`) are the only way to build it, so axum's rejection types stay out of the public API and no outside crate can make a rejection with an arbitrary status. Operator decision on #687: marking `ApiError` `#[non_exhaustive]` breaks an external exhaustive `match` once, in exchange for adding variants later without another break; nothing in the workspace matches it outside `kindling-server`. `JsonObject<T>` (GH-301) now has `Rejection = ApiError` for both `FromRequest` and `OptionalFromRequest`, so its statuses are unchanged (415, 413/400 body read, 400 syntax, 422 data); a new private `query::ApiQuery<T>` does the same for `Query<OpenCapsuleQuery>` on `GET /v1/capsules/open` (400). `Path<String>` is not wrapped (deferred). No router or tower layer is involved, so the generic-event routes (which decode their own bodies into `invalid_envelope` / `payload_too_large`) and the 401, 404, 405, 408 and 503 responses are byte-identical; `kindling-client`'s `absent_route` still sees an empty `code` on an empty-bodied 404/405. Extractors run before the handler reads the project header, so a bad body without one keeps the extractor's status. Tests: `tests/api.rs` `body_rejections_are_json_on_every_route` (every `BODY_ROUTES` entry, with and without the project header, for 415/400/422/413: status kept, `Content-Type: application/json`, body exactly `{"error": string}`; 404/405 bodies stay empty) and `query_rejection_is_json`; `kindling-client` `ensure_status_reads_json_and_text_error_bodies`; and stub-daemon tests for the TypeScript client's `#ensureStatus` with JSON, `text/plain` and empty bodies. The error-body contract is in `docs/architecture.md`.

## [0.5.0] - 2026-12-12

### Added

- **Read-only release evidence preflight (release-process hardening
  proposal).** `scripts/release.mjs` is a dependency-free Node, evidence-only
  `preflight` command. This is not a ratified change to production release
  authorization: the owner must explicitly accept the process PR before
  adoption, then authorize the exact candidate SHA/version. The command requires an external
  candidate JSON (`schema_version` as the integer exactly 1, full 40-hex
  `candidate_sha`, `version`) and an external evidence JSON whose records
  repeat that binding. Duplicate JSON keys are rejected in both documents and
  in package/plugin manifests. Evidence stays outside the candidate so a
  manifest naming the final commit cannot create a final-commit
  self-reference.
  - **Records:** an optional `workflow_dispatch` `release.yml`
    seven-target artifacts-only build; the ext4 five-run gate (durability
    measured, median p95 below 1 ms for ordinary and replay); a compact
    `local_checks` record for the existing fmt/clippy/build/test/schema,
    pnpm build/type-check/lint/test, VSIX package and release-doc commands;
    the exact-candidate APFS `workflow_dispatch` report as
    `not-applicable` and explicitly not power-loss proof; the
    packaged-crates commit/restart/lookup round-trip with a distinct
    `roundtrip_ref` (a package list alone is not a round-trip); a
    `publish_preflight` record of the manual `DRY_RUN=1 scripts/publish.sh`
    outcome for all eight crates; the final-commit manual failpoint matrix on
    ubuntu/macOS/Windows with no skipped jobs; candidate-binary plugin and
    SessionEnd/compaction-or-resume checks; docs/upgrade/hosted-docs
    qualification; explicit human security dispositions; and the
    maintainer's candidate-specific owner authorization (a hold fails).
  - **Security evidence:** `security_acceptance` requires
    `decision: "accepted"` plus an explicit human `disposition`,
    `decided_by`, `rationale`, and protected-ledger `reference` for each
    of the four advisory identifiers `GHSA-jx2j-p2x6-3fwr`,
    `GHSA-r2h2-m43q-j62x`, `GHSA-cm97-gg6r-7v24`,
    `GHSA-5qfw-p5w5-5j9c`, and for URL redaction, shell-assignment
    redaction, capture truncation, Windows path/ACL, credential cleanup
    ownership, and default-backlog upgrade transitions. Only
    `accepted`/`remediated`/`not-applicable` with explicit human
    rationale/reference qualifies; hold, reject, or missing blocks. Entries
    inherit candidate/version/freshness from the enclosing acceptance and
    are data-only pointers to the protected human ledger; no advisory
    content, actual verdict, exploit/probe execution, or identity
    authentication is represented.
  - **Other fail-closed rules:** the APFS controller `workflow_ref` must be
    `refs/heads/main` unless explicit human-approved immutable controller
    evidence is supplied; the local ref string cannot independently prove
    trusted provenance, and candidate binding remains the exact
    `candidate_sha`. A blocked or failed publish dry-run (including
    missing-package prerequisites) is not passed; prerequisite resolution is
    manual and preflight never runs `publish.sh`. Local checks are recorded,
    never executed by preflight. `GIT_OPTIONAL_LOCKS=0` is set for the fixed
    read-only `git rev-parse`/`status` metadata reads.
  - **Interpretation:** built is reported from `candidate_build`
    independently of unrelated failures, while invalid candidate identity
    prevents `built=yes`. Output is prominently
    `EVIDENCE STRUCTURALLY VALID / UNVERIFIED` (or invalid/unverified),
    with `evidence_status` and `verification: "unverified"` in JSON.
    Qualification is reported local evidence only, never authenticity,
    authorization, or release clearance. Published and verified remain
    `manual/unimplemented`; no workflow or `publish.sh` enforcement
    integration is claimed, and preflight does not call either.
  - **Freshness:** external observations use a proposed configurable
    7-day default (`--max-observation-age-days`), not a previously ratified
    policy; immutable test evidence has no wall-clock expiry but is invalid
    for any other candidate SHA/version.
    `scripts/test_release.mjs` supplies the synthetic fixture suite, including
    fail-closed, strict-JSON, freshness and no-shell-execution cases. Runbook:
    [`docs/guides/release-runbook.md`](docs/guides/release-runbook.md#evidence-preflight-read-only).

- **Adapter fixture families and drift gates (KINTEG-007).** `sync-fixtures.mjs` now builds three versioned envelopes: Claude Code from `capture-cases.json`, OpenCode from `packages/kindling-adapter-opencode/test/fixtures/hook-payload-cases.json`, and PocketFlow from `packages/kindling-adapter-pocketflow/test/fixtures/hook-payload-cases.json`. Each writes a repo-root artifact and the package copy. The OpenCode suite feeds every event through `mapEvent`; the PocketFlow suite drives the real node/flow lifecycle with a fake daemon client and a mocked clock and compares every emitted observation input. `sync-fixtures.mjs --check` compares all six published copies structurally to their sources. The thin-client consumer suite imports all three package copies, validates kinds/scopes, round-trips the JSON and asserts source equality. Package exports add explicit `./fixtures/claude-code`, `./fixtures/opencode` and `./fixtures/pocketflow` subpaths; `./fixtures` remains the Claude Code alias. No engine, schema, daemon or wire behaviour changes.

- **Manual exact-SHA APFS benchmark report workflow (KINTEG-015e).**
  `.github/workflows/apfs-benchmark.yml` is `workflow_dispatch`-only and runs
  on clean ephemeral GitHub-hosted macOS. It takes one 40-hex candidate input,
  fetches that exact commit over unauthenticated HTTPS, and executes it only
  on the runner; the trusted controller comes from the workflow revision and
  validation runs in a separate fresh-runner job, so candidate helpers cannot
  replace it. A fresh data directory must be proven APFS with `df`, the df
  device, and `diskutil` before the candidate build; a second check precedes
  the benchmark. The locked command is `cargo run --locked --release -p
  kindling-bench --bin kindling-bench -- --profile standard --only-group
  keyed-durable --runs 5 --data-dir <verified APFS dir> --pretty`. Complete
  build/benchmark stdout/stderr and exit statuses, all five runs, ordinary
  p99, host/toolchain/filesystem/command/SHA evidence, and the
  synchronous/fullfsync/checkpointFullfsync/durabilityMeasured fields are
  captured; candidate output never reaches Actions command files. The
  candidate runs as `nobody` through `sudo -n`: only its home, Cargo
  home/target, temp directory, and fresh data directory are writable, so it
  cannot replace the runner-owned controller, write runner command files,
  inject into later actions, or read runner process credentials. The report
  marks its output candidate-asserted and internally consistent, keeps APFS
  `not-applicable` (no APFS numeric gate), and states that hosted macOS
  results are not power-loss proof. Raw artifacts are untrusted; the step
  summary is restricted to validated values. The workflow must reach the
  default branch before it can be dispatched; adding it does not itself
  produce an APFS result. The first hosted run exposed a prepare-time
  permission failure: GitHub-hosted macOS runner homes are mode 0700, so the
  `nobody` candidate could not reach the runner-owned cargo/rustup paths, and
  `$RUNNER_TEMP` would have been the next inaccessible path. The controller
  now creates a fresh 0711 work root under world-traversable `/private/tmp`,
  copies the workflow-installed toolchain into a runner-owned read-only
  `toolchain` directory there, and keeps all candidate-writable directories
  beneath that root. `prepare` writes `isolation.json` with path metadata and
  each sudo/cargo/rustc probe's exit status, stdout, and stderr before it can
  fail, so the pre-candidate artifact retains actionable diagnostics. APFS
  verification accepts firmlink real paths by device identity while rejecting
  symlinked path components, so the `/private/tmp` work root is not mistaken
  for a non-APFS path on modern macOS.

- **Completed APFS five-run report: run 48670941581 (KINTEG-015e).**
  [GitHub Actions run 48670941581, attempt 1](https://github.com/eddacraft/kindling/actions/runs/48670941581)
  completed the manual exact-SHA workflow at candidate
  `e50f9489a2c3fdd2d8a0bd4b4f00b7591cfff0ca` and workflow revision
  `0818c565cd7c28161887faa13317767b045488db`
  (`eddacraft/kindling/.github/workflows/apfs-benchmark.yml@refs/heads/main`).
  The local coordinator revalidated the report as `valid`; candidate build and
  benchmark exits were both `0`. The candidate checkout was the exact
  immutable SHA and clean before the build. The benchmark command was:

  ```sh
  /private/tmp/apfs-benchmark-48670941581-1/toolchain/bin/cargo run --locked --release -p kindling-bench --bin kindling-bench -- --profile standard --only-group keyed-durable --runs 5 --data-dir /private/tmp/apfs-benchmark-48670941581-1/data --pretty
  ```

  The fresh data directory
  `/private/tmp/apfs-benchmark-48670941581-1/data` was verified APFS with
  `df` and `diskutil`, on device `/dev/disk2s5` (volume `Data`, mount
  point `/System/Volumes/Data`). The host was GitHub-hosted macOS 26.7.3
  (25G342), kernel 25.6.0, arm64, Apple M1 (Virtual), with 3 logical CPUs.
  The toolchain was `cargo 1.100.1 (3acc79c0c 2026-11-05)` and
  `rustc 1.100.1 (20ddd0171 2026-11-25)`, host `aarch64-apple-darwin`.

  All five `standard`-profile `keyed-durable` runs are retained, including
  unfavourable runs; no favourable-run selection was made:

  | Run | ordinary p99 (us) | ordinary p95 (us) | ordinary max (us) | ordinary samples | replay p95 (us) |
  | --: | ----------------: | ----------------: | ----------------: | ---------------: | --------------: |
  |   1 |          8392.042 |          1352.958 |         39654.417 |            14798 |         532.083 |
  |   2 |          8148.958 |          1413.417 |         40353.833 |            14506 |         597.208 |
  |   3 |         10645.959 |          1707.541 |         50217.916 |            11928 |         749.000 |
  |   4 |          7324.625 |          1023.083 |         39156.041 |            17975 |         555.041 |
  |   5 |          6848.167 |          1031.875 |         52817.333 |            18661 |         379.333 |

  Every run also recorded the complete durability state:

  | Run | filesystem | synchronous                              | fullfsync | checkpointFullfsync | durabilityMeasured |
  | --: | ---------- | ---------------------------------------- | --------- | ------------------- | ------------------ |
  |   1 | apfs       | FULL for keyed commits, NORMAL otherwise | true      | true                | true               |
  |   2 | apfs       | FULL for keyed commits, NORMAL otherwise | true      | true                | true               |
  |   3 | apfs       | FULL for keyed commits, NORMAL otherwise | true      | true                | true               |
  |   4 | apfs       | FULL for keyed commits, NORMAL otherwise | true      | true                | true               |
  |   5 | apfs       | FULL for keyed commits, NORMAL otherwise | true      | true                | true               |

  The candidate gate object reported median p95s of `1352.958` us for
  `ordinary-append-mixed` and `555.041` us for `keyed-append-replay`,
  with overall outcome `not-applicable` on APFS. The 1 ms p95 budget and its
  `passed` checks are the ext4 release-gate calculation, not an APFS numeric
  gate or an APFS pass/fail result.

  This is candidate-asserted, internally consistent evidence from an
  ephemeral GitHub-hosted macOS VM on shared/virtualized storage, not an
  independent measurement or bare-metal APFS evidence. The benchmark process
  is candidate-controlled: schema and provenance checks cannot prove that the
  exact code ran or that the numbers were measured honestly, and the raw
  artifacts remain untrusted. `F_FULLFSYNC`/APFS flush semantics do not prove
  power-loss durability; that needs separate physical-media testing.

- **`keyed-durable` bench group and the ext4 release gate (KINTEG-015e; spec
  "Performance contract and bench (T3, G-2)").** `kindling-bench` gains the
  group in its default and isolated runs. It runs through the bundled daemon
  on one project:
  - `ordinary-append-mixed` (closed-loop spooled ordinary appends for the
    window, with keyed appends at 5/s alongside, reported as
    `keyed-append-mixed`);
  - `keyed-append-replay` (byte-identical replays of committed keys; the
    group fails if a replay returns a new event);
  - `keyed-append-durable-{1,5,20,50}ps` (paced closed loop, unique keys);
  - `keyed-append-durable-saturated` (back to back);
  - `keyed-append-durable-open-loop-50ps` (each send starts at its scheduled
    time and is timed from it, so queueing behind a slow commit counts).

  The group records its data directory's filesystem, the `synchronous` mode
  per path, `fullfsync` and `checkpoint_fullfsync` (macOS), and
  `durabilityMeasured`. The crate forbids `unsafe`, so the filesystem comes
  from `/proc/self/mountinfo` on Linux and `mount` on macOS (deepest
  containing mount point) rather than `statfs`; tmpfs, ramfs, overlays and
  unrecognised types are not measured. `--data-dir PATH` puts every group's
  temporary home under PATH. `--only-group keyed-durable --runs N` evaluates
  the gate. It takes the median across runs of each run's p95 for
  `ordinary-append-mixed` and `keyed-append-replay` and requires each to be
  under 1 ms; a run with no samples for either is refused rather than passed
  on a p95 of 0. The outcome is `pass`/`fail` on ext4 with durability measured,
  `not-applicable` on another disk filesystem (APFS is reported only), and
  `not-measured` otherwise. `fail` and `not-measured` exit 2, so tmpfs cannot
  pass. The gate decision lives in the bench (maintainer decision,
  2026-12-07). Workload sizes come from three new `Profile` fields
  (`keyedWindowMs`, `keyedReplays`, `keyedSaturatedOperations`).
  `default-run = "kindling-bench"` makes the documented
  `cargo run -p kindling-bench` commands work again; they had stopped
  resolving once the crate had three binaries. The 0.5.0 run is recorded in
  the next entry.

- **0.5.0 ext4 release gate: pass (KINTEG-015e).** Run on 2026-12-10 at the
  release-prep commit with
  `cargo run -p kindling-bench --release -- --profile standard --only-group keyed-durable --runs 5 --data-dir <ext4 dir>`:
  Linux x86_64, 4 logical CPUs, release build, data directory on ext4 (the OS
  disk). The bench recorded `durabilityMeasured: true`, `synchronous` FULL for
  keyed commits and NORMAL otherwise, and `fullfsync` and
  `checkpoint_fullfsync` off. It exited 0 with outcome `pass`. The gated
  values are medians of each run's p95, against a 1 ms budget:
  - `ordinary-append-mixed`: 468.8 µs (runs: 465.2, 471.8, 468.8, 466.9,
    473.2);
  - `keyed-append-replay`: 229.2 µs (runs: 229.2, 227.5, 416.3, 228.5,
    230.1).

  The other metrics are reported, not gated. Medians across the five runs:

  | Metric                                | p50 (µs) | p95 (µs) | p99 (µs) | ops/s |
  | ------------------------------------- | -------: | -------: | -------: | ----: |
  | `ordinary-append-mixed`               |      299 |      469 |   16,403 | 1,631 |
  | `keyed-append-mixed`                  |    9,472 |   20,629 |   21,810 |     5 |
  | `keyed-append-replay`                 |      169 |      229 |      282 | 5,575 |
  | `keyed-append-durable-1ps`            |    3,649 |    4,251 |    4,251 |     1 |
  | `keyed-append-durable-5ps`            |    3,609 |    3,990 |    5,010 |     5 |
  | `keyed-append-durable-20ps`           |    3,468 |    3,902 |    6,489 |    20 |
  | `keyed-append-durable-50ps`           |    3,434 |    4,026 |    6,276 |    50 |
  | `keyed-append-durable-saturated`      |    3,202 |    3,582 |    6,373 |   305 |
  | `keyed-append-durable-open-loop-50ps` |    4,232 |    5,585 |    7,804 |    50 |

  A durable keyed commit costs about 3.2–3.6 ms on this disk and saturates at
  about 300 commits/s. The gate is load-sensitive: an earlier run on this host
  while it was oversubscribed (15-minute load ~10 on 4 CPUs) failed
  `ordinary-append-mixed` (median p95 1908.8 µs); the run recorded here was
  taken with the host quiet (load ~2.0) and is the release gate result.

- **APFS report deferred (KINTEG-015e).** The spec and the release runbook ask
  for the same group's report on APFS before 0.5.0. APFS is report-only
  (outcome `not-applicable`), so the gate does not depend on it. The report
  could not be produced from the Linux release-prep host and will follow in a
  later docs change, from `--only-group keyed-durable --runs 5 --data-dir
  <APFS dir>`. The macOS durability caveat stays in the docs.

- **Daemon instance signal (KINTEG-016; maintainer decision in #451, design
  council plan-56f99c9d).** Server: `serve_with_state` mints the id once it
  holds the PID lock, 16 bytes from `getrandom` as 32 lowercase hex
  characters, never derived from the TCP bearer secret, the pid or the time.
  If the RNG fails the daemon serves with no id and sends no header. The
  outermost router layer (`map_response`) adds `X-Kindling-Instance` to every
  response the router writes, including 400, 401, 404, 405, 413, the draining
  503 and 5xx; responses hyper writes itself for malformed requests carry
  none. `Readiness::Ready` carries the id, so `ServeHandle::instance_id()` is
  `None` until ready and for a daemon that lost the lock race. `kindling
  serve` logs `daemon ready instance=… pid=… transport=…` and `daemon exit …`
  to stderr. `DAEMON_INSTANCE_HEADER` lives in `kindling-types`. Health and
  `Capability` are unchanged, so there is no bindings drift. Client: a
  `DaemonTracker` (a mutex over the last instance and a `u64` generation) is
  shared through an `Arc` by every clone and recorded in `exchange` when the
  response head arrives, so a failed body read and the keyed status-only
  fallback still record; a transport failure with no head records nothing.
  The header must be exactly one value of 1 to 64 RFC 9110 token characters;
  anything else is unknown, and an unknown identity always raises the
  generation (the council recorded a dissent on this rule). `RawResponse`
  carries its observation, so `generic_event_support_observed()` returns its
  own response's observation even while a clone records. Runtime: the cache
  holds `{limits, generation}` and is valid only while the generation is
  current; an answer older than the cached one never replaces it, and a
  support check during which another identity was recorded (its answer moved
  the generation by more than one) is not cached, since it may come from a
  daemon that was replaced while it was in flight; the start
  probe now calls `generic_event_support_observed()` and seeds the cache.
  `settings_applied`'s own-daemon ground compares the answering instance with
  the embedded slot's `ServeHandle::instance_id()`; `holds_running_daemon` is
  removed. Runtime tests count health calls and generic-event sends through a
  counting UDS proxy in front of real daemons and a scripted daemon, and each
  fails on the slice 2b runtime. The embedded-restart case is a unit test
  that stops the slot's daemon without closing the slot. Resolves ISS-007.
- **`generic-event@1` advertised (KINTEG-015d slice 4, council plan-551b78ef).**
  `GET /v1/health` always includes the `generic-event` v1 entry, with the
  fixed limits and the quota from `ServeOptions` (absent when none is set).
  The non-default `test-advertise` feature on `kindling-server`, its `cfg`
  gates and kindling-runtime's dev-dependency on it are removed; it was never
  released and was labelled temporary. Server tests that branched on it now
  assert the advertised entry unconditionally, and the CI step that ran
  `cargo test -p kindling-server` on its own to keep the default-off
  assertions is dropped. The thin TypeScript client's live-daemon test checks
  that the feature-less debug binary advertises it, and
  `cargo tree -e features -p eddacraft-kindling` shows no `test-` feature.
  This is the last KINTEG-015d slice; detecting a daemon replacement before a
  write is KINTEG-016.
- **Runtime facade for keyed generic events (KINTEG-015d slice 2b, council
  plan-551b78ef).** The embedded spawner now starts `serve_with_options` with
  the runtime's `GenericEventSettings` mapped to the server's settings, and a
  fresh serve control per start; the slot keeps each daemon's `ServeHandle`
  next to its task. `settings_applied` is true only while the slot holds a
  task that is not finished and whose handle is ready (it holds the PID lock
  and listener), or when the advertised quota equals the requested one and no
  floor was requested. It is never derived from the spawn flag, because an
  embedded daemon can lose the lock race or idle out and be replaced
  (`ServeHandle::is_ready` was added for this). Writes check support first and
  cache the limits from a supported answer (an unsupported answer clears the
  cache), then check schema names, keys and payloads locally, in the daemon's
  order and with its error shapes. A cached limit never rejects on its own:
  a write it would refuse triggers one fresh support check, and only the
  current limits reject it (KINTEG-016 constraint from #451 review: cached
  capabilities must not prevent discovery). Steady state adds no health call. `Runtime::shutdown` closes the
  embedded slot first, so a cloned client's spawner refuses, then requests
  shutdown and waits up to the configured bound; on expiry it aborts and joins
  the task and returns `ShutdownTimedOut`. `SpawnStrategy::External` keeps
  `Spawner::Command`: its daemon is a detached process the runtime never owns,
  so there is nothing for shutdown to close. `Runtime::project_id` trims the
  root and hashes it as `kindling-store` does (`sha2`, behind the `client`
  feature), because the daemon trims the project header. kindling-runtime's
  `test-advertise` dev-dependency on kindling-server unifies into every
  workspace test build, so CI now also runs `cargo test -p kindling-server` on
  its own to keep the default-off assertions running. Detecting a
  daemon replacement before a write waits for KINTEG-016 (ISS-007).
- **Keyed append crash suite (KINTEG-015d slice 3, council plan-551b78ef).**
  `kindling-service` gains a non-default `test-failpoints` feature (not
  semver-covered, never enabled in a release) that ends the process with
  `FAILPOINT_EXIT_CODE` (87) when `KINDLING_FAILPOINT` names the point it
  reaches: `keyed_before_commit`, inside the write transaction just before the
  insert, and `keyed_after_commit`, after a new row commits and before the
  reply. A replay or conflict never reaches the second point. `kindling-server`
  forwards the feature and gains the `failpoints` test target, which re-runs
  its own test binary as the daemon child (a Unix socket, or loopback TCP on
  Windows) and checks the death, that the request got no response (which
  `kindling-client` reports as `Indeterminate`), and the state after a
  restart: nothing then a fresh insert, or the committed row then
  a replay with the same event id and digest, one row either way. Disabling
  the failpoint makes both tests fail. The suite command is the spec's
  `cargo test -p kindling-store -p kindling-server --features test-failpoints`;
  the new `failpoints` workflow runs it on Linux and macOS and the server
  target on Windows, for pull requests and pushes that touch the store,
  service, server, types, schema or Cargo files, and by dispatch for the 015e
  release check. The target speaks plain HTTP/1 rather than using
  `kindling-client`: the publish-readiness check requires every intra-workspace
  dependency to be pinned, and a pinned client dev-dependency would form a
  publish cycle with the client's dev-dependency on the server. The macOS job
  runs with `TMPDIR` under the runner's work directory: the store refuses a
  database path with a symlink in any component (`SQLITE_OPEN_NOFOLLOW`), and
  macOS's default temp directory sits under the `/var` symlink, so every server
  test that opens a project failed there. That store behaviour is a separate
  bug in released 0.4.x, found by this job. The ignored
  `kindling-client` `crash_loop` test drives a release `kindling serve` with
  keyed appends and SIGKILLs it at seeded random moments; after each restart
  every acknowledged receipt must be `Found` unchanged, an append cut off by
  the kill must replay or insert on retry, and the row count must equal the
  settled appends. The `crash-nightly` workflow runs it on Linux (200 kills;
  not a required check). A local run of 15 kills kept all 7,329 receipts. This
  is process-crash evidence, not a power-loss durability claim.
- **Daemon settings entry point and drained shutdown (KINTEG-015d slice 2a,
  council plan-551b78ef).** `ServerConfig` keeps its public, exhaustive fields;
  serve-time settings live in the `#[non_exhaustive]` `ServeOptions` and
  `GenericEventServerSettings`. `AppState` applies them once, at the project's
  single writable open (`KindlingService::set_generic_event_settings`), and the
  capability feature advertises the configured quota. A per-call, non-`Clone`
  `ServeControl` carries a level-triggered shutdown `watch` (sticky, so a request
  sent before serve starts still stops it) and a readiness `watch` set after the
  PID lock and listener are held, so it is not part of the reusable options.
  On every exit after bind, serve stops accepting, waits up to
  `CONNECTION_DRAIN` (5 s) for connections after a shutdown request, then waits
  for the activity tracker's in-flight count to reach zero (a `Notify` fired by
  the last leaving guard) before it unlinks the socket or port file and drops
  the PID guard. A connection still open past the bound keeps its hyper task
  and router, so serve first sets a closed bit in the same atomic word as the
  in-flight count: the activity middleware admits a request only while the bit
  is clear (a compare-exchange loop), and answers `503` after it, so nothing new
  starts after the drain check. Work already admitted can still start keyed
  tasks until it leaves. Keyed tasks on the blocking pool outlive an aborted handler;
  releasing the lock first would let a new daemon open the database while an
  old commit runs. The runtime facade (bounded `Runtime::shutdown`,
  `settings_applied`) is slice 2b.
- **Keyed generic-event daemon append and lookup (KINTEG-015c, D-011).** The
  daemon routes keyed requests to the project database and maps service errors
  to typed wire codes without echoing payloads. The standalone daemon uses
  two to four async workers. A per-project keyed permit survives a dropped
  handler while its database work runs on the blocking pool. Validation,
  hashing and the free-space probe run before writer admission. Keyed project
  opening, barriers and database work share one SQLite busy-wait budget. The
  Rust client bounds
  connection setup and the HTTP exchange per attempt, retries an ambiguous
  append once with the same envelope, and keeps keyed writes outside the
  observation spool.
  `test-advertise` is the only way the daemon advertises the capability in
  this slice. Forget routing and runtime support are tracked by KINTEG-015d.

- **Keyed generic-event forget route and client method (KINTEG-015d, first
  slice).** `POST /v1/generic-events/forget` runs on the keyed path: the same
  per-project permit, writer admission and blocking task as append, with the
  service's busy wait capped by the request's remaining open budget
  (`forget_generic_event_with_busy_timeout`). Task failures map as append does:
  an open that never ran is `commit_failed`, and a lost worker is
  `commit_indeterminate`. `Client::forget_generic_event` returns
  `ForgetEventError`. A server 4xx, `store_busy` or `commit_failed` is terminal
  and means no tombstone was written. `commit_indeterminate`, any other 5xx, an
  invalid 200 body, or a transport failure or deadline after the first byte
  triggers exactly one identical re-send, on which only a valid `redacted` or
  `notFound` is terminal. The capability stays behind `test-advertise`; the
  runtime facade, crash tests and advertising follow in later KINTEG-015d
  slices.

- **`generic-event@1` design record (KINTEG-015, D-011; council
  plan-9ad9b830, revised after the Phase 4 review).** The
  [spec](plans/specs/2026-11-18-generic-event-keyed-append-design.md) records
  22 decisions. These are the ones whose reasoning the code does not show.
  - **Phase 4 review.** The review changed three areas before any code was
    written (spec decisions 10, 19 and 20). Recovery became one same-key
    re-append on which only a receipt or a 409 is terminal. The durability
    barrier and keyed-suspect state were added, so a COMMIT-step error never
    yields a receipt. Concurrency got a multi-thread `serve`, an owned permit
    moved into `spawn_blocking` so a dropped handler cannot release it early,
    and a stated bound on how long an ordinary append can wait.
  - **Barrier alternatives rejected.** FULL sync on every commit would have
    changed the ordinary-append budget, so only keyed transactions pay the
    fsync (Q-07, amendment 7). Trusting WAL frames recovered at open was
    rejected because they were never fsynced: a receipt replayed from them
    could name a row a power loss still erases. An eager barrier at every
    writable open would make every CLI command pay a synced checkpoint even
    when it never touches generic events; the lazy barrier is as safe, because
    the project stays keyed-suspect until it succeeds (open question 8).
    Letting the write fallback clear suspect after an I/O error was rejected
    because Linux may mark the failed pages clean, so a later fsync can succeed
    without the data reaching disk. Only a completed checkpoint counts then.
  - **Re-append versus lookup.** After an append whose outcome is unknown
    (bytes sent, then a transport failure, a deadline,
    `commit_indeterminate` or an unknown 5xx), the client re-sends the
    identical envelope under the same key once, rather than looking the key
    up. The re-append settles the question by itself: it returns the original
    receipt if the first attempt committed, commits now if it did not, and a
    409 shows a conflicting row. A lookup cannot do that. The reconnect may
    have auto-spawned a different daemon (a 0.4 binary from `PATH` or one a
    hook started), whose 404 or `notFound` says nothing about the row, and a
    miss would still need a second write. So on the recovery attempt only a
    receipt or a 409 is terminal. Anything else is `Indeterminate`, which is
    always safe to retry with the same key.
  - **Detector false-positive analysis.** A rejection loses the write, where
    masking only alters it, so the v1 profile is tuned to the keys and
    payloads a consumer sends. It leaves out the substring
    `credentialAssignment` rule, the shell and URL transforms, and the hook
    filter's 32-plus alphanumeric heuristic, which rejects every sha256 hex,
    the commonest key segment. A test asserts the generic path never calls
    that heuristic. The token rules need a non-identifier byte before the
    prefix, so `risk_sk-<sha>` and `task-<sha>` keys pass while
    `run/sk-<40hex>` is rejected. Keys get only the four token-shaped rules.
    The known false positive is `"token": "<uuid>"` under `credentialField`.
    anvil renames such fields (for example `idempotencyToken`) and runs the
    detector fixture in its CI. Detection runs only on a key miss, so a rule
    change, which bumps `secretDetectorVersion`, never breaks a replay.
    There is no allow-list in 0.5.0.
- **`generic-event@1` wire types, detector rule table, digest framing, and additive schema revision 7 (KINTEG-015a, D-011).**
  Added `GenericEvent`, `GenericEventScope`, `GenericEventReceipt`,
  `GenericEventLookup`, `GenericEventForget`, `GenericEventLimits`,
  `RejectReason`, `ConflictKind`, `CommitFailure`, and `CapabilityFeature` to
  `kindling-types` with strict padded RFC 4648 §4 base64 payload serialization
  and `ts-rs` bindings (`payload: string`, all `i64`/`u64` as `number`).
  Consolidated observation masking and the read-only `GenericEventDetector` v1
  (`(?-u)` byte regexes) into `kindling-service/src/filter/rules.rs`, published
  golden fixtures at `schema/fixtures/generic-event-detector-v1.json` and
  `schema/fixtures/generic-event-digest-v1.json`, and added server-side framed
  SHA-256 digest computation. Split `schema/version.json` into `version` (7),
  `minReader` (6, pinned as `PRAGMA user_version`), and `wireVersion` (6,
  reported as `Capability.schemaVersion` alongside `schemaRevision: 7`), with
  idempotent additive migration 007 (`generic_events`, `generic_event_usage`,
  and usage triggers) and wire-range checks in both the Rust and TypeScript
  clients. No `generic-event` capability is advertised yet.
- **Request timeout for `kindling-runtime` (#362).** `Runtime::start`
  built its client with `Client::with_config`, so runtime embedders were
  stuck with the 30 s `DEFAULT_REQUEST_TIMEOUT` from #341.
  `RuntimeConfig::with_request_timeout(Duration)` and the getter
  `RuntimeConfig::request_timeout()` set and read a private field, and
  `Runtime::start` applies it with `Client::with_request_timeout` before the
  health probe and before cloning the client into `SpooledClient`. So one
  budget covers the probe, `client()` and spooled delivery; per-operation
  budgets were not added. Adding the field is non-breaking because
  `RuntimeConfig` is `#[non_exhaustive]`. The field, builder and getter are
  behind the `client` feature, like `Runtime`, and the crate re-exports
  `DEFAULT_REQUEST_TIMEOUT` there. `connect_timeout` stays 5 s and is not
  exposed. Rustdoc and the README record the two trade-offs: a short budget
  spools more appends, and a write can commit after the client gave up
  under the store's 5 s busy timeout (spool replay is deduplicated by id).
  `crates/kindling-runtime/tests/request_timeout.rs` checks the defaults,
  the builder, the started client's budget, and that `Runtime::start`
  against a listener that accepts and never replies fails with
  `ClientError::Http` within 200 ms + 2 s instead of 30 s.
- **Keyed durable write path, durability barrier, forget tombstone and
  export/import (KINTEG-015b, D-011, PR #326).** The store and service half of
  `generic-event@1`; routes are 015c and advertising 015d.
  - **`durable_write`** (`kindling-store/src/durable.rs`) sets
    `synchronous=FULL` (plus `fullfsync` on macOS) on the project's existing
    connection, reads it back and refuses to begin unless it took, applies the
    caller's busy timeout (1 s keyed, 5 s import), and runs `BEGIN IMMEDIATE`,
    the closure and `COMMIT`. A drop guard restores `NORMAL`, `fullfsync=OFF`
    and 5 s on every path, including a panic caught inside the guard's scope.
    Errors split "rolled back, nothing committed" (busy, `SQLITE_FULL`, other)
    from a COMMIT-step error or panic, whose outcome is unknown. Writable
    connections set `checkpoint_fullfsync=ON` (amendment 7).
  - **Keyed-suspect state and the barrier.** Every writable
    `KindlingService` starts suspect and becomes suspect again after a
    COMMIT-step error or panic, which also reopens the connection in place
    (`SqliteKindlingStore::reopen_in_place`; a failed reopen is retried by the
    next request). The barrier is lazy: the first append, forget or lookup
    that hits an existing row runs `wal_checkpoint(FULL)` under FULL sync,
    succeeding only on `busy = 0` and `checkpointed = log`. If readers block
    it, a FULL write transaction (an increment and decrement of the usage row,
    so a frame is really written and synced) fsyncs the WAL instead, except
    after an I/O error, when only a completed checkpoint counts. Any error
    from the checkpoint itself counts as an I/O error. A pending reopen, or a
    read-only connection, never clears suspect. The barrier is skipped when
    `generic_events` is empty.
  - **Keyed sequence** (`kindling-service/src/keyed.rs`): validation, the
    detector, the digest and the free-space probe run outside the transaction;
    an existing key always wins (replay, `key_conflict`, `key_redacted`, each a
    rollback with no fsync); the detector counts only on a key miss; quota and
    the 64 MiB floor (`statvfs` on Unix, cached 5 s) reject new rows but never a
    replay. Errors before COMMIT re-check the row. Lookup recomputes the digest.
    Forget is one guarded `UPDATE … WHERE redacted_at IS NULL`, so a repeat
    changes nothing and fires no trigger.
  - **Shaping decisions.** The keyed methods are `#[doc(hidden)]` and take
    `&mut self` (reopen replaces the connection; the daemon's writer mutex
    gives `&mut`). A read-only service never vouches for a row: a lookup hit
    is `durability_unconfirmed`, and append and forget are refused with
    `commit_failed`, so 015c must serve every keyed request on the writer.
    Tests inject real COMMIT-step failures through rusqlite's `commit_hook`
    (a dev-only `hooks` feature) and use `cfg(test)` failpoints for a panic and
    an error before COMMIT, so no failpoint is public.
  - **Bundles.** Generic events make a bundle `"2.0"`; tombstones are always
    exported and `limit` never truncates them. Import recomputes live-row
    digests and runs every generic check before any entity write inside one
    `durable_write`; a mismatch or conflict fails the whole import naming the
    key. An incoming tombstone redacts a matching live row; a live row never
    resurrects a tombstone. Each row must also pass the append path's
    grammar and limits, so an imported row stays reachable. Unknown row fields
    are accepted so later 0.x bundles (such as a tombstone's `redactedBy`)
    still import. `kindling browse` exports with `omit_generic_events`, so its
    HTML never carries keyed payloads.
  - **Verification.** A blind verifier (cycle 0) found three blocking defects,
    all repaired with tests in cycle 1: read-only append and forget answered
    from existing rows, `kindling browse` embedded generic events, and a
    checkpoint error fell through to the write fallback. It also added the
    unsynced-WAL barrier test and import row validation.
    An assurance Council (adversarial and security lenses) then passed it
    with no critical or major findings; one bounded repair followed. The
    barrier's write fallback now requires the usage row to change, since an
    UPDATE that matches nothing writes and syncs no frame. Import also
    checks each row's eventId (1–64 visible ASCII, unique in the bundle and
    the store), digest shape (`sha256:` + 64 hex) and non-negative
    timestamps, because a tombstone's digest cannot be recomputed and its
    fields reach later receipts.
- **Interactive memory browser (CONV C6, PR #263).** `kindling tui` uses
  `eddacraft-tui` 0.6, the canonical TUI library for eddacraft products, with
  shared themed containers, `TextInput`, text-entry key handling, `HelpBar`
  and the panic-safe `TerminalGuard`. Direct ratatui 0.30/crossterm 0.29
  dependencies match the library. Filtering and pins-first ordering remain
  terminal-free; interaction and rendering tests cover query editing, empty
  results, preview scrolling and multiple terminal sizes. The immutable snapshot
  is sorted and labelled once; query matches and preview layout are cached, and
  only visible result rows are rendered. Scroll bounds use ratatui's rendered
  line count (the `unstable-rendered-line-info` feature) and are refreshed on
  resize. JSON output is rejected before opening the database.
- **Exclude sessions from retrieval candidates (#347).** `RetrieveOptions`
  and `ProviderSearchOptions` gain `exclude_session_ids: Vec<Id>`
  (`#[serde(default, skip_serializing_if = "Vec::is_empty")]`, wire
  `excludeSessionIds`, ts-rs `excludeSessionIds?: Array<string>`). The CLI
  adds `kindling search --exclude-session <id>` (repeatable) on both the
  embedded and `--via-daemon` paths. `/v1/retrieve` needs no handler change;
  the Rust client and the thin TS client forward the options unchanged.
  - **Where it applies.** The orchestrator copies the list into
    `ProviderSearchOptions`; pins and the current-summary tier ignore it.
    `candidate_query` appends
    `AND (x.session_id IS NULL OR x.session_id NOT IN (?, …))`, with `x` = `m`
    (`observation_meta`, or `observations` on an unmigrated revision-7 store)
    for observations and `c` (the summary's capsule) for summaries. The
    `IS NULL` arm keeps session-less rows, which `NOT IN` alone would drop.
    The parameters follow the `exclude_ids` ones. An empty list adds no SQL
    and no parameters, so requests without it run the same statement as
    before.
  - **Ranking.** The filter sits in the candidate scan, so BM25 normalisation
    runs over the filtered set, a limited result is a prefix of the unlimited
    one, and the recent window counts only rows that survive it: excluding
    the session that holds most window matches makes the window thin and the
    search falls back to the exact path. The session rowid span is unchanged.
  - **Semver.** The new field breaks struct-literal callers, as `query_mode`
    does in this release, so both ship in 0.5.0, not a 0.4.x patch.
    `ProviderSearchOptions` changes too because `RetrievalProvider::search`
    only receives that struct. Both structs now derive `Default` (every field
    is defaultable), so `..Default::default()` is the migration pattern and
    keeps literals compiling when later optional fields arrive. Their rustdoc
    says so; the line is gated off under the `ts-rs` feature so the TS
    bindings stay unchanged. `#[non_exhaustive]` was rejected: adding it is
    itself a break for struct-literal callers, not a workaround (maintainer
    decision on #371).
  - **Cost** (`retrieve_corpus`, 220k-observation corpus, `max_candidates`
    10, median of three interleaved rounds of the p50 over 20 reps, host load
    about 20; excluding 1 = the most recent session, 50 = repo0's 50 most
    recent sessions):

    | Scope, word share | `main`  | 0 ids   | 1 id    | 50 ids  |
    | ----------------- | ------- | ------- | ------- | ------- |
    | all, 50%          | 42.5 ms | 42.6 ms | 43.6 ms | 44.9 ms |
    | all, 10%          | 12.7 ms | 12.6 ms | 12.9 ms | 13.2 ms |
    | all, 1%           | 3.6 ms  | 3.6 ms  | 3.9 ms  | 4.0 ms  |
    | repo, 50%         | 22.3 ms | 22.5 ms | 22.6 ms | 19.9 ms |
    | repo, 10%         | 8.6 ms  | 8.6 ms  | 8.6 ms  | 17.4 ms |
    | repo, 1%          | 2.4 ms  | 2.1 ms  | 2.3 ms  | 2.4 ms  |

    With no ids, timings and candidate ids match `main`. One id costs up to
    about 0.3 ms. The repo-scope 10% word with 50 ids is the
    window fallback above: those sessions held most of the repo's last 30
    days, so the search ranks exactly. `provenance` does not echo the list;
    a list past SQLite's parameter limit fails the request.
- **Daemon recovery of abandoned session capsules (#358).** Nothing closed a
  Claude Code session capsule whose session ended without `SessionEnd`. The
  daemon now closes an open hook `session` capsule once its last activity is older
  than the threshold (24 h, or `KINDLING_ABANDONED_CAPSULE_HOURS` in whole
  hours; an invalid value logs one stderr line and uses 24). Last activity is
  the newest of `opened_at`, the newest observation with the capsule's
  `session_id` (one seek on `idx_obs_session_ts`) and the newest observation
  attached to the capsule (a seek on the `capsule_observations` primary key),
  so capsules without a session id are covered too. Idle time is the only
  rule; a new session never closes another. No schema change.
  - **Eligibility:** idle is not abandoned for a capsule a client still holds,
    so only capsules opened by the Claude Code hooks are eligible. The
    `capsules` table has no origin column, but the hook has always opened its
    capsules with the intent `Claude Code session`, and the adapters use other
    intents (`VS Code editor session`, `OpenCode session`; the CLI and SDK
    callers pass their own). The intent is now one public constant,
    `kindling_types::CLAUDE_CODE_SESSION_INTENT` (the one crate both the hook
    and the store depend on), and the eligibility SQL binds it as
    `c.intent = :intent` in both the candidate listing and the per-capsule
    re-check. Legacy `session-<ms>` ids came from the hook's pre-#350 fallback
    with the same intent, so they are closed too. A capsule with any other
    intent stays open, as before. Closing SDK-held capsules waits until the
    adapters handle expiry and reopening. The intent is reserved: a capsule
    any other caller opens with it (`kindling capsule open --intent`) is
    eligible.
  - **After recovery:** capture hooks never open a capsule, so a session that
    carries on stores its observations unattached (scoped by `session_id`,
    searchable) until the next SessionStart (resume or compaction) opens a new
    capsule. An append racing the close can be attached to the just-closed
    capsule after the recovery note; it is kept.
  - **Store:** `abandoned_session_capsules(cutoff, limit)`,
    `open_session_capsule_last_activity(id)` and
    `recent_observations_for_context(scope, limit)` (additive;
    `query_observations` is unchanged).
  - **Service** (`kindling-service/src/recovery.rs`):
    `recover_abandoned_capsules_at`, and its halves
    `abandoned_session_capsules_at` and `recover_abandoned_capsule_at`. Each
    capsule is closed in its own transaction that re-checks it is still open
    and idle, appends a `message` observation scoped like the capsule with
    provenance `{"sourceEvent":"recovery-close","evidence":"inferred",
    "lastActivityAt":…,"idleThresholdHours":…}`, attaches it, and closes the
    capsule at the recovery time with no summary. A pass with nothing to close
    writes nothing. `RECOVERY_CLOSE_SOURCE_EVENT` is exported, and
    `session_start_context` skips observations carrying it.
  - **Daemon:** opening a project starts one pass with `spawn_blocking` after
    the registry lock is released; the opening request does not wait for it
    (the hook's 3 s request and 500 ms capsule-lookup timeouts would otherwise
    fail on a backlog). `serve` also spawns a task that runs a pass over every
    open project each `RECOVERY_PERIOD` (1 h). Both run on the blocking pool
    without a `RequestGuard`, so they never touch the idle-shutdown clock: with
    the default 30-minute idle timeout the first-open pass does most of the
    work, and a daemon with a longer timeout still shuts down. Aborting a tokio
    task does not stop a closure already on the blocking pool, so `AppState`
    carries an `Arc<AtomicBool>` cancel flag that `serve` sets on return; both
    passes check it before each capsule. A pass lists candidates on a pooled
    reader (safe because each close re-checks in its own write transaction),
    closes at most 500 capsules, oldest first, and takes the writer lock per
    capsule, pausing 1 ms after each release (`RECOVERY_CAPSULE_PAUSE`)
    because `std::sync::Mutex` is not fair and a yield does not hand a futex
    mutex to a waiter, so hook writes interleave with it. With 500 abandoned capsules the
    first request returns in a few milliseconds in the test suite. The threshold is read from the
    environment into a private `AppState` field because `ServerConfig` is not
    `#[non_exhaustive]`. `kindling-runtime`'s in-process daemon gets the same
    behaviour; embedded CLI paths do not sweep.
  - The recovery note is an FTS-indexed `message`, so a search for words in it
    can match it. That is intended: it explains the close.
  - **Operations notes** (Council assurance, 2026-12-04). The idle threshold
    is exclusive in both the listing and the re-check: activity exactly at the
    threshold keeps a capsule open (service tests pin both comparisons). The
    candidate listing scans the open hook capsules and computes their activity
    with correlated subqueries; a probe with 2,000 open capsules of 300
    attached observations each (320 MB) took about 0.7 s warm. It runs on a
    pooled reader, so it blocks no append, but it holds one of the project's
    four readers meanwhile and the cancel flag is not checked during it. On
    shutdown `serve` sets the cancel flag and returns without awaiting the
    blocking pass, after releasing the PID lock and socket. The pass can
    therefore outlive `serve` by at most the rest of one listing or one
    capsule transaction, and a newly auto-spawned daemon can briefly open the
    same database meanwhile; SQLite's busy timeout serialises the two writers.
    With the default 30-minute idle timeout the hourly pass seldom fires, so a
    backlog above 500 drains about 500 capsules per daemon start. An
    auto-spawned daemon discards stderr, so a pass leaves no log beyond its
    recovery notes.

### Changed

- **One project-root resolver for every Rust integration (#344, 344a).** The
  hook resolver moved from `kindling::hook::project` to
  `kindling-client` as the public `resolve_project_root(cwd)`;
  `kindling::hook::project_root` is now a wrapper with the same signature, so
  the hooks, the embedded CLI and `--via-daemon` all route through it.
  `ClientConfig::for_cwd()` is the SDK opt-in; `ClientConfig::defaults()`
  keeps the raw current directory (recorded decision), and `ClientConfig`
  gains no field. The client crate gains no dependency: `git` is spawned with
  `std::process::Command`, a copy of the 20-line probe that `crate::git` keeps
  for the CLI's write-side `repoId` default.
  - **Rule.** Steps 1 (`KINDLING_REPO_ROOT`, lexical component-wise
    containment, raw env value returned) and 2 (`git rev-parse
    --show-toplevel`, `GIT_DIR`/`GIT_WORK_TREE` cleared, one trailing newline
    stripped, never post-processed, so forward slashes stay on Windows) are
    byte-identical to before, because the daemon hashes the string
    (`kindling-store` `paths.rs`) and any change orphans databases; the
    existing `project_routing.rs` parity tests pin them. Step 3 was lexical
    `path.resolve` while the docs claimed "canonicalized"; it is now
    `canonicalize(lexical_resolve(cwd))`, falling back to the lexical path on
    error. `..` is resolved lexically first, for parity with
    `realpath(path.resolve(cwd))`. Bind mounts are not resolved (not
    symlinks), and an offline mapped drive falls back to the lexical path.
  - **Windows verbatim prefixes.** `std::fs::canonicalize` returns
    `\\?\C:\..` and `\\?\UNC\server\share\..`, which would have re-routed
    every non-git Windows directory. A private pure function classifies the
    canonical path's `std::path::Prefix`: `VerbatimDisk` becomes `C:\..` and
    `VerbatimUNC` becomes `\\server\share\..`, unconditionally (no long-path,
    reserved-name or trailing-dot exception), matching libuv and Node's
    `fs.realpathSync.native`; the root is only hashed, never opened. Any other
    verbatim form (`\\?\Volume{GUID}`, `\\?\GLOBALROOT`) uses the lexical
    path, as Node throws on them. `dunce` was rejected: it keeps the verbatim
    form for deep, reserved or trailing-dot paths, so it diverges from Node,
    and it would add a dependency to the thin client. Not canonicalising on
    Windows was rejected because it forks the rule per platform and keeps the
    junction, `subst` and case splits. The pure function is tested on every
    platform from shared vectors; the `windows-tcp` CI job runs
    `cargo test -p kindling-client --lib project` for real-filesystem tests
    (the runner's 8.3 temp path, a junction, a lower-case drive letter, no
    result starting `\\?\`, and a directory symlink when the runner may
    create one).
  - **Plugin.** The Claude Code plugin's memory commands compute `--db`
    themselves (`scripts/lib/kindling.js`), so step 3 is mirrored there as
    `realpathSync.native(path.resolve(cwd))`, falling back to
    `path.resolve(cwd)`. The JS `realpathSync` is not used: it does not
    expand 8.3 names or normalise the drive case. The `startsWith(root + sep)`
    containment check, which never matched a filesystem-root override (`/`,
    `C:\`), is fixed. The plugin version is 0.1.4 so marketplace installs pick
    up the change. Dropping `--db` and letting the binary resolve was
    rejected for now: a 0.4.x binary resolves from the raw cwd, so the
    commands would silently read an empty database from repository
    subdirectories.
  - **Shared vectors.** `crates/kindling-client/tests/fixtures/project-root-vectors.json`
    holds the lexical-normalise (POSIX and Win32) and verbatim-strip tables.
    The Rust unit tests read both; the plugin tests check the normalise
    tables against `path.posix.resolve` and `path.win32.resolve`.
  - **Tests.** `project_routing.rs` adds the issue's reproduction: hooks run
    from a non-git directory and from a symlink to it create one project
    database (two before the change). It also checks the embedded and
    `--via-daemon` CLI from the symlink; on Unix the process cwd is already
    canonical, so those passed before and guard against regression. A unit
    test characterises the unchanged step-1 behaviour: a cwd reached through
    a symlink misses an override written as the real path.
  - **Not verified:** macOS (no macOS CI job; `/private` and case-insensitive
    paths are untested) and Windows end to end (only the `--lib project` tests
    run there).
  - **Follow-ups:** the plugin scripts dropping `--db` once the plugin
    requires binary 0.5.0 or later; a `kindling status` hint naming the
    legacy hash (discuss-first); a macOS CI job; linked worktrees sharing a
    project through `git-common-dir`; bind mounts; `kindling project link`.
- **The thin TypeScript client and the VS Code extension use the shared project-root rule (#344, 344b).**
  `resolveProjectRoot(cwd)` in `packages/kindling/src/config.ts` mirrors
  `kindling_client::resolve_project_root` by rule, not by code. Steps 1 and 2
  are unchanged. Step 3 was lexical `path.resolve(cwd)`; it is now
  `realpathSync.native(path.resolve(cwd))`, falling back to the lexical path
  on any error, as in the plugin. `.native` is required for the same reason
  as there: the JS `realpathSync` does not expand 8.3 names or normalise the
  drive case, so it would diverge from the Rust resolver on Windows. The
  containment check already appended a separator only when the root lacked
  one, so the filesystem-root (`/`, `C:\`) bug fixed in the plugin was not
  present here; a test now pins it.
  - **VS Code.** `WorkspaceCapture` maps a file to its workspace folder
    (`resolveWorkspaceRoot`, unchanged), then the folder to a project root
    through an injectable `resolveRoot` (default `resolveProjectRoot`),
    cached per folder in a `Map` and exposed as `rootFor(folder)`. Clients,
    session capsules and the observation `repoId` are keyed by the root, so
    two folders of one repository share one client and one capsule instead
    of opening a second capsule for the same session id in the same
    database. The extension passes `rootFor` results for activation, Log
    Selection, Search Memory and Status. A file outside every folder is
    skipped before any folder is resolved. Cost: one synchronous
    `git rev-parse` per folder per window, on the extension host thread.
  - **Windows.** Step 2 is never post-processed, so a git workspace's root is
    git's `C:/repo` form, where the extension used VS Code's `fsPath`
    (`c:\repo`). Every Windows git workspace therefore moves once to the
    database the hooks already used. This is reasoned from the rule, not
    tested on Windows.
  - **Tests.** `packages/kindling/test/config.spec.ts` reads
    `crates/kindling-client/tests/fixtures/project-root-vectors.json` by
    relative repository path: the POSIX normalise rows run through
    `resolveProjectRoot` itself (absent, non-git paths land on step 3), the
    Win32 rows through `path.win32.resolve`, and no result may start with a
    verbatim prefix. It adds a symlinked non-git directory (failed before:
    it returned the link path), a real non-git directory, `..` resolved
    lexically before a symlink, a missing path, and a filesystem-root
    override. `workspace.spec.ts` covers a subfolder workspace, one
    resolution per folder, two folders sharing a root, the outside-file
    skip, search by root, and the real resolver on a temp git subfolder and
    a symlinked folder (all failed before).
  - **Not changed:** VS Code search still filters on `{ repoId: root }`
    (follow-up: search the whole project database, as the CLI does after
    #343); the OpenCode and PocketFlow adapters take a caller-built
    `Kindling` whose default `projectRoot` picks up the new rule.
- **Hook captures carry the project root, and hook recall reads the whole project database (#343).**
  The hook mapping ported Node's `mapping.ts`, which stored the raw `cwd` as
  `scopeIds.repoId`, while database routing, the session capsule, pins and
  the context requests all used the project root. Work captured from a
  subdirectory was stored in the right database but never matched the
  `{ repoId: <project root> }` filter of session-start and pre-compact
  context, or the git-root default of `kindling search`.
  - **Capture.** The builders in `hook/mapping.rs` no longer set `repoId`.
    `mapping::in_project` sets it to the project root (sanitized like every
    hook field) and appends the raw cwd as `provenance.cwd`, the last
    provenance key. `hook::map_capture` keeps its signature and resolves the
    root with `project_root(cwd)`; the new public
    `hook::map_capture_in_project(hook_type, &input, root)` takes it, and
    `dispatch` passes the client's `project_root`, so git runs once per hook.
    The Node parity fixtures are unchanged: the parity test checks
    `provenance.cwd` against the input and removes it before comparing, and
    every fixture's `/repo` cwd is its own project root.
  - **Hook recall.** SessionStart's one context request (including the
    compact/resume summary section from #361) sends `scopeIds: {}`, which the
    daemon already treats as unscoped. The project database is the project,
    so rows stored with the old raw-cwd `repoId` are recalled without a data
    rewrite. `kindling-client` adds a `scope_ids` builder to
    `SessionStartContextOptions`, and `PreCompactContextOptions` (`scope_ids`)
    with `Client::pre_compact_context_with`, so SDK callers can make the same
    unscoped pre-compact request. The existing methods delegate with the
    `{ repoId: <project root> }` default, so SDK callers see no change. No
    daemon handler or DTO changed.
  - **CLI search.** `search::run` filters only on an explicit `--repo`;
    `--all-repos` is accepted and is now the default. `resolve_repo` loses its
    `all_repos` parameter and serves only the write verbs (`log`,
    `capsule open`, `wrap`), which keep the git-root default. The text output
    names the scope as `Repo: <id>` or
    `Repo: all (the whole project database)`. `SearchArgs` is unchanged (its
    fields are public).
  - **Known gap.** On Windows the hook's root is git's forward-slash output
    and the CLI write default uses native separators, so an explicit
    `--repo` can match one shape and not the other. Default reads don't
    filter, so only explicit `--repo` users see it.
  - **Tests.** Hook e2e: every capture hook run from a subdirectory stores
    the root and `provenance.cwd`; startup context injects a new capture and
    a pre-#343 subdirectory row; compact/resume inject a subdirectory pin and
    summary. `project_routing`: the issue's reproduction through the real
    hooks and daemon in a git repo with a nested directory (session-start and
    embedded and `--via-daemon` search from the root), and default search,
    `--repo` and `--all-repos` over rows with two `repoId` shapes. Client:
    an empty scope reads both shapes while the default still filters. The
    plugin's `memory-search.js` from a subdirectory finds both shapes. Each
    failed on `main` before the change.
- **Literal query compiler and an explicit advanced mode (#311).**
  `kindling-types` adds `QueryMode { Literal, Advanced }` (wire values
  `"literal"` and `"advanced"`, ts-rs binding `QueryMode.ts`) and an optional
  `query_mode` field on `RetrieveOptions` and `ProviderSearchOptions`. When it
  is absent, it means `Literal`. Adding a public field breaks Rust callers that
  build these structs with a literal; they add `query_mode: None`.
  - **The compiler.** `LocalFtsProvider` builds the FTS5 `MATCH` expression in
    one place (`compile_literal_query`). Literal mode splits on whitespace,
    doubles embedded `"` and quotes each term, joined by FTS5's implicit AND.
    NUL also separates terms, because FTS5 reads the query as a C string.
    Every input compiles to valid FTS5, so file names, paths and operator-like
    words are searched for as text. Advanced mode passes the query through.
    Empty and whitespace-only queries return nothing without running `MATCH`.
  - **Errors.** FTS5 syntax errors were swallowed into an empty result. They
    are now `ProviderError::InvalidQuery`. The classifier also recognises
    `expected integer, got` (a non-integer `NEAR` distance). `kindling-service` re-exports
    `ProviderError` so the daemon maps it to HTTP 400 without depending on the
    provider crate. The CLI gains `kindling search --advanced`.
  - **TS parity fixtures.** These replay in advanced mode, which is what the
    TS provider did; plain one-word cases also replay in literal mode. The
    `malformed query` case (`AND OR`) intentionally diverges: TS returned
    `[]`, and Rust now returns `InvalidQuery`. The fixture JSON is unchanged.
  - **Known limit.** Matching still runs on `porter unicode61` tokens, so
    punctuation is not significant (`C++` matches `C`, and `cache.rs` matches
    every `*/cache.rs`). Exact identifier lookup is a follow-up, per the
    design on #311.

- **Rust client honours `KINDLING_BIN` when auto-spawning the daemon (GH-184, PR #272).**
  `Spawner::Command` execs `$KINDLING_BIN` when it is set and non-empty, and
  `kindling` on `PATH` otherwise, matching the TypeScript client's
  `resolveBinaryPath`. The value is read with `var_os`, so a non-UTF-8 path is
  honoured rather than silently dropped, and a launcher that exits at once is
  reported under the binary that actually ran. This reaches the Claude Code
  hooks and `kindling-runtime` with `external-spawn`. The missing-binary test
  that sets the variable runs alone in its own test binary
  (`tests/default_spawner.rs`) so the environment is never changed under
  concurrent tests. The `kindling-runtime` integration suite is gated on
  `embedded-daemon`, and CI builds it with `--no-default-features` so the
  gating stays checked.
- **Tool-result capture contract for the Rust hook (#217).** The TS→Rust
  port dropped the retired Claude adapter's `captureResults` setting.
  `format_tool_content` in `crates/kindling/src/hook/mapping.rs` was left
  reading `hook.result()` only in its Bash arm. That is now the documented
  contract, not an accident of the port:
  - Bash's result is captured, passing through `filter_tool_result`
    (secret masking, `MAX_RESULT_LENGTH` cap). For a `{stdout, stderr}`
    response that is the joined text; other shapes are stored as-is (string)
    or pretty-printed (JSON).
  - Every other tool captures sanitized inputs only.
  - `tool_error` is captured, sanitized, for all tools.
  - Provenance reads only Bash's exit code (`exitCode`/`exit_code`) from a
    result.

  No setting was restored. Non-Bash results (file contents, fetched pages,
  search output) are large and likely to hold secrets. Unit tests pin the
  contract, including unknown tools and result-borne exit codes.
  `SKIP_RESULT_TOOLS` (`["WebSearch"]`) in `hook/filter.rs` is unreachable
  from capture and is kept only for parity with the filter port. SubagentStop
  output (`map_subagent_stop`, capped at 5,000) is a separate path. The old
  `captureResults` gated all PostToolUse capture, and no replacement switch
  exists.

- **Narrow metadata table for the candidate join (PERF-001, #316).** Schema
  revision 8 adds `observation_meta(rowid, id, ts, session_id, repo_id,
  agent_id, user_id, redacted)`, kept in sync with `observations` by AFTER
  INSERT, UPDATE and DELETE triggers. Migration 008 creates and backfills it
  inside `BEGIN IMMEDIATE`, only while `schema_migrations` row 8 is absent, so
  racing opens copy once. It doesn't write `user_version`, and older binaries'
  writes fire the triggers.
  - **Why.** The provider's observation candidate query now joins
    `observation_meta` instead of `observations`. Those columns sit after
    `content` in the wide row, so for large content every FTS match paid for
    overflow pages. That read was the largest single cost of a broad search
    (experiment 7 on #316). Ranking, normalisation and hydration are
    unchanged, and hydration still reads `observations`.
  - **Fallback.** A revision-7 database opened without migrating has no
    `observation_meta`, so the same query runs against `observations`.
    Results are identical either way; a test compares the two.
  - **Error classifier.** The `m` alias is a schema alias, so
    `no such column: m.<col>` propagates as a backend error.
  - **Measured.** On the 220k-row synthetic corpus, with `max_candidates`
    10, best of 6 rounds, in-process `retrieve_at`:

    | Query               | Scope    | Before | After  |
    | ------------------- | -------- | ------ | ------ |
    | Word in 50% of rows | All rows | 219 ms | 104 ms |
    | Word in 50% of rows | One repo | 158 ms | 46 ms  |
    | Word in 10% of rows | All rows | 67 ms  | 23 ms  |
    | Word in 10% of rows | One repo | 51 ms  | 12 ms  |

    Rare words and two-word ANDs are unchanged or slightly faster. The
    top-10 results are identical for every query. The first open migrates
    in 1.1 s and grows the file by 3.6%.

  - **Benchmark harness.** `kindling-bench` gains the `retrieve_corpus`
    binary used for these numbers.
- **The daemon reads and writes concurrently per project (PERF-002, #316).**
  Before this change, every handler took the project's single
  `Mutex<KindlingService>` and ran SQLite work inline on the async runtime.
  `kindling serve` uses a current-thread runtime, so one broad search stalled
  every request to the daemon. Now each project keeps one read-write
  connection, which serializes writes, plus a lazily opened pool of up to 4
  read-only connections. These serve `retrieve`, `observations/list`,
  `capsules/open` and `context/*`, each inside one read transaction.
  Read-only connections open only after the writer has created and migrated
  the database. All database work runs on tokio's blocking pool, and the
  activity tracker counts it as in flight until it ends. Responses, status
  codes, routing, ownership locking and idle shutdown are unchanged.
  `kindling-bench`'s `daemon_contention` binary measures this:
  120k observations, 60% containing the common word, 2 broad searches running
  back to back, and a hook-style append plus a small search every 20 ms. Under
  that load, append p95 fell from 130.6 ms to 8.4 ms, and small-search p95 fell
  from 130.7 ms to 3.5 ms.
- **Session-scoped searches read only the session's part of the index
  (PERF-003, #316).** The provider first reads the session's rowid span from
  `idx_obs_session_ts` (at most 10,000 index entries), then passes it to the
  observation FTS scan as `rowid BETWEEN first AND last`. FTS5 applies the
  range natively, so matches outside the span are never read or scored. Every
  row carrying the session id lies inside its span, and BM25 uses corpus-wide
  statistics, so candidates, scores and order are unchanged. A session with
  more than 10,000 rows searches unbounded, as before. The span lookup runs
  inside `search`'s read transaction, so a concurrent append can't land
  outside a stale span.
  - **Measured first.** On top of PERF-001, with the 220k-row synthetic
    corpus, a SQL-level comparison returned identical rows for every order.
    For one 200-row session, the rowid bound was 8–10× faster than FTS-first.
    Driving from the scope index and probing FTS per row was slower in every
    case, because FTS5 re-runs the MATCH for each rowid. For repo scope,
    FTS-first stays: repos interleave across the whole store, so a span
    doesn't narrow them, and an uncapped span lookup costs more than it
    saves. Real stores' sessions fill 89–100% of their rowid span.
  - **End to end.** `retrieve_corpus` (now with `session=` and `repo=`
    scopes), `max_candidates` 10, best of 3 rounds of 5:

    | Query               | Scope       | Before  | After  |
    | ------------------- | ----------- | ------- | ------ |
    | Word in 50% of rows | One session | 27.5 ms | 4.5 ms |
    | Word in 10% of rows | One session | 7.6 ms  | 1.1 ms |
    | Word in 1% of rows  | One session | 1.1 ms  | 0.4 ms |

    Repo and unscoped queries are unchanged. Result ids matched in all 40
    comparisons: two sessions, a missing session, one repo and no scope, with
    `max_candidates` 10 and 1,000.
- **Very broad searches rank only the last 30 days (PERF-004, #316).** This
  relaxes #306's exact ranking above a threshold, as agreed with the
  maintainer. Observation candidates come from observations with `ts` in the
  last 30 days, only when that window alone holds at least
  `max(1000, max_results)` in-scope matches. Otherwise the search is exact.
  - **Exact about time.** The FTS scan is bounded from the lowest rowid of any
    row in the window, found with a covering scan of `idx_observations_ts`
    (forced with `INDEXED BY`; the planner otherwise walks the table in rowid
    order, 83 ms against 4.8 ms for 73k recent rows). Rows are then filtered on
    `ts`, so rows out of time order are windowed by `ts`, never by position.
    The experiment's prototype took the earliest row by `ts` instead, which
    could drop low-rowid recent rows.
  - **Cheap checks first.** That bound costs one index entry per recent row,
    so it runs only after two checks that can only choose the exact path:
    - an FTS-only match count capped at the threshold;
    - the same count from an anchor, the lowest rowid among the window's 256
      earliest rows by `ts`.

    Without them, queries with 1,000–3,000 matches paid the bound and then
    fell back, 3–5× slower (1.5 → 6 ms). With them, the overhead on queries
    that stay exact is 0.06–0.4 ms.

  - **Measured.** On the 220k-row synthetic corpus spanning 90 days, with
    `retrieve_corpus`, best of 3 rounds, against PERF-001 and PERF-003 alone:

    | Query                                    | Scope                | Exact      | Window         | Top 10 / top 50 vs exact |
    | ---------------------------------------- | -------------------- | ---------- | -------------- | ------------------------ |
    | Word in 50% of rows                      | All rows             | 102 ms     | 41 ms (2.5×)   | 10/10, 50/50             |
    | Word in 10% of rows                      | All rows             | 22.7 ms    | 12.1 ms (1.9×) | 10/10, 50/50             |
    | Word in 50% of rows                      | One repo             | 46 ms      | 22 ms (2.1×)   | 10/10, 50/50             |
    | Word in 10% of rows                      | One repo             | 11.5 ms    | 8.2 ms (1.4×)  | 10/10, 49/50             |
    | 1,100–2,700 matches                      | All rows or one repo | 0.9–3.6 ms | +0.2–0.4 ms    | identical                |
    | Fewer than 1,000 matches, or one session | Any                  | 0.2–4.5 ms | +0.06–0.1 ms   | identical                |

    The synthetic corpus spans only 90 days, so the window is a third of it.
    On longer-lived stores, the window is a smaller share and the gain is
    larger.

  - **Scoped searches with a thin window pay a fixed cost.** The cheap checks
    count store-wide, so a repo with few recent matches in a busy store passes
    them, scans the window, and then ranks exactly. That fallback reuses the
    window's scan and reads only the rowid range below the window, since every
    row there is older than the cutoff, so no match is read twice. It still
    pays the checks and the window bound. On a copy of the corpus with a
    4,000-row repo (1,334 recent rows; best of 4 rounds, results identical to
    exact):

    | Query in the small repo                        | Exact   | This change     | Reading the window twice |
    | ---------------------------------------------- | ------- | --------------- | ------------------------ |
    | Word in 50% of rows (661 recent matches)       | 31.3 ms | 42.1 ms (1.35×) | 49.7 ms                  |
    | Word in 10% of rows (130 recent matches)       | 8.4 ms  | 13.8 ms (1.64×) | 16.1 ms                  |
    | Word in 1% of rows (stops at the cheap checks) | 1.15 ms | 1.60 ms         | 1.57 ms                  |

  - **Tests.** These cover the threshold boundary (unit tests, and an
    integration test at the real 1,000); the fallbacks for a window thin
    against the threshold, `max_results` or the scope; rows out of time order
    in both directions; a disordered window falling back to exact; the session
    span combined with the window; and prefix stability inside the window. The
    #306 ranking-contract tests pass unchanged.

- **Current-summary lookup probes the newest summaries first (#316).**
  `SqliteKindlingStore::latest_closed_summary_for_scope` runs on every
  `retrieve` (tier 2, since #339). SQLite drove it from `capsules`, through
  `idx_caps_repo` or a full scan, and sorted every summary in scope in a temp
  B-tree, so unscoped and repo-scoped calls were O(closed capsules in scope).
  The schema already has `idx_summaries_created_at`, but the planner would not
  drive from it, with or without `ANALYZE`. A probe now reads the 256 newest
  summaries by `(created_at DESC, id DESC)` from that index and seeks each
  one's capsule by id. `CROSS JOIN` pins that join order. If none is a closed
  capsule in scope, the unchanged capsule-driven query runs. The probe orders
  by the same total key as the result, so a hit is the newest match overall
  and results are identical. A session scope skips the probe, because
  `idx_caps_status_session` already makes it cheap. There is no schema or wire
  change.

  On bundled SQLite (release build, in memory, every capsule closed with one
  summary, best of 15):

  | Capsules | Scope                      | Before   | After    |
  | -------- | -------------------------- | -------- | -------- |
  | 20,000   | none                       | 11.1 ms  | 0.04 ms  |
  | 20,000   | one of four repos          | 4.24 ms  | 0.05 ms  |
  | 100,000  | none                       | 60.0 ms  | 0.04 ms  |
  | 100,000  | one of four repos          | 23.5 ms  | 0.05 ms  |
  | 100,000  | small repo, oldest 50 only | 0.06 ms  | 0.35 ms  |
  | 100,000  | repo with no capsules      | 0.03 ms  | 0.26 ms  |
  | 100,000  | session                    | 0.035 ms | 0.036 ms |

  A probe that misses costs about 0.3 ms and then pays the old query. One
  degenerate case is slower: `idx_summaries_created_at` orders by
  `created_at` alone, so the probe's `id DESC` tie-break is a partial sort
  that reads the whole tie group at the window's edge. With 100,000 summaries
  sharing one `created_at`, every non-session lookup takes about 80 ms
  (unscoped was about 50 ms). Summaries written by `close_capsule` carry
  millisecond timestamps, so this needs a bulk import with a constant
  timestamp. Results stay exact. A `(created_at DESC, id DESC)` index would
  remove it, at the cost of a schema change.

  A randomized differential test compares the method with the old query over
  24 stores of up to 699 capsules. The stores include `created_at` ties, open
  capsules, a repo that owns only the oldest capsules (which forces the
  fallback) and a missing repo. Removing the fallback makes that test fail. A
  second test puts more than 256 summaries in one or two tie groups, so the
  window's edge falls inside a tie, with ids shuffled against insertion
  order. Dropping or reversing the probe's `id DESC` makes it fail. A
  unit test pins the probe's plan: the index scan on summaries, a seek by id
  on capsules, and no capsule scan or scope index. `latest_summary_for_scope`
  (PreCompact) is unchanged.

- **Deterministic ids for Claude Code tool events (#345).** `map_tool_use`
  (`crates/kindling/src/hook/mapping.rs`) sets the observation id to
  `UUIDv5(KINDLING_HOOK_NAMESPACE, "claude-code:<session_id>:<tool_use_id>")`
  when the raw payload carries both values and neither is blank (whitespace-only
  counts as missing, as for the session capsule); otherwise the id stays
  `None` and the server assigns a random v4 id. The namespace is the fixed
  constant `763d83a8-fae6-4fde-b246-2454b1e374d2`; changing it would re-key
  every hook id and break dedup across versions. `HookInput` reads
  `tool_use_id` through the lenient known-field list. The key uses the raw
  `session_id`, not the sanitised scope value or the `"unknown"` default, so an
  event without a session never collapses with another. Dedup is the existing
  service path: `INSERT OR IGNORE` keeps the first row, and a re-send returns it
  with `deduplicated: true` without re-masking or replacing it. No service,
  store, schema or wire change; existing rows keep their ids. The binary crate
  gains `uuid` with the `v5` feature (pulling `sha1_smol`), used only for id
  derivation. User prompts and subagent stops keep server ids (no content
  hashing).
  - **Divergence from AGENT-7.** The 2026-11-15 multi-agent hook capture design
    keyed on `(session, tool_use_id)` without the harness, so a second harness
    copying Claude Code events would collapse with it. The 2026-12-01 decision
    puts the harness in the key: a future harness wiring the same events dedups
    against this one only if it uses the same `claude-code` key.
  - Makes hook replay idempotent, which unblocks spooling hook events on daemon
    failure (#346).

- **One source-aware SessionStart block after compaction and on resume
  (#361).** Since #337/#359 the hook's `session_start` ran
  `session_start_context` and `pre_compact_context` concurrently for `source`
  `compact`/`resume` and joined the two blocks with a blank line, so each pin
  was listed twice (once at the 200-unit session-start preview, once at the
  300-unit pre-compact one). The design is option 1 of the 2026-12-01 batch
  decisions.
  - **Wire.** `SessionStartContextRequest` (private `dto` module) gains
    `source: Option<String>`. Exactly `"compact"` or `"resume"` (case-sensitive)
    selects the summary section; anything else, `null` or absent gives today's
    output. It is a string, not an enum, so an unknown value never 4xxs. An older
    daemon ignores the key (no `deny_unknown_fields`), which is the documented
    version-skew gap; no `/v1/health` capability flag was added.
  - **Service.** `KindlingService::latest_summary(&ScopeIds)` holds the
    `latest_summary_for_scope(..)` call and the empty-content filter that were
    inline in `pre_compact_context_at`, which now calls it, so pre-compact output
    is unchanged. `SessionStartContext` and `PreCompactContext` are untouched
    (all-pub fields, no `#[non_exhaustive]`).
  - **Server.** The handler builds the context and, for compact/resume only, the
    summary in one `state.read` closure, so both come from one snapshot and pins
    are resolved once. New public formatter
    `inject::format_session_start_with_summary(ctx, Option<&Summary>, offset_of)`
    appends `## Session Summary` and the summary clamped to 500 UTF-16 units as
    further `"\n"`-joined lines (no blank line), and returns
    `format_session_start_with`'s output when the summary is `None`. It is new
    output with no Node original; the pre-compact heading
    `## Pinned Items (preserve across compaction)` is not used.
  - **Clients.** `kindling-client` adds `SessionStartContextOptions` (private
    fields, `Default`, `max_results`/`source` builders) and
    `Client::session_start_context_with`; `session_start_context` delegates.
    The body's `source` is `skip_serializing_if = "Option::is_none"`, so bodies
    without it are byte-identical. #343 adds `scope_ids` to the same type. The
    thin TS client takes `sessionStartContext(maxResults?, { source })` and
    exports `SessionStartContextOptions` and a documentation-only
    `SessionStartSource` union.
  - **Hook.** `session_start` sends `input.source` verbatim and makes one
    request; `restores_compaction_context` and `join_blocks` are gone. The old
    best-effort fallback (a failed pre-compact request still left the startup
    block) goes with them: a failed request now injects nothing, the same
    failure mode as `startup`.
  - **Tests.** `api.rs` pins every non-compact source (absent, `null`,
    `startup`, `clear`, `fork`, `Compact`, `RESUME`, unknown, empty) to the
    startup block even when a summary exists, the exact combined block for
    compact/resume with each pin once, summary-only and empty cases. The hook
    e2e fault proxy now fails `/v1/context/pre-compact` and asserts the output
    is unaffected and stderr is empty, proving the hook no longer calls it.
- **Release preflight implementation (Node).** `scripts/release.mjs` is
  dependency-free Node ESM (Node >=24 from `.nvmrc`), tested by the
  `node:test` suite in `scripts/test_release.mjs`. It makes the
  JavaScript-specific boundaries explicit: a purpose-built scanner rejects
  duplicate decoded keys (including escape equivalents) at every depth;
  integer tokens stay distinct from `1.0`/`1e0`; booleans and non-finite
  values fail numeric consumers; parsed objects use null prototypes/own-key
  access; input is decoded as fatal UTF-8; and a calendar-aware ISO 8601
  timestamp parser replaces host `Date` rollover. The parser accepts a space
  before the zone only with no fraction or a fraction of six or more digits,
  and treats a fractional offset with a zero whole-second part
  (`+00:00.5`/`-00:00.5`) as UTC. Regressions enumerate fraction lengths
  0–9, comma/dot and basic forms, ASCII whitespace characters and zone forms;
  freshness and future-skew boundary tests pin the zero-offset behaviour.
  Fixed read-only `git rev-parse`/`status` calls are the only subprocesses,
  with `GIT_OPTIONAL_LOCKS=0`. The release-docs workflow sets up Node from
  `.nvmrc` and runs the `node:test` suite.
- **Publish dry-run is a whole-workspace Cargo operation.** On Cargo 1.100.1
  the per-crate dry-run could pass `kindling-types` and then fail
  `kindling-store` with `failed to select a version for the requirement`
  because the unpublished workspace dependency was not resolvable as a
  published crate. `DRY_RUN=1 scripts/publish.sh` now executes one
  `cargo publish --dry-run --workspace --exclude kindling-bench`, which
  covers all eight publishable crates (`kindling-types`, `kindling-store`,
  `kindling-provider`, `kindling-service`, `kindling-server`,
  `kindling-client`, `kindling-runtime`, `eddacraft-kindling`) and excludes
  the private benchmark harness. The previous regex that treated
  `no matching package` as success is removed: every Cargo failure now
  propagates. The dry-run is one invocation with no sleep and no real
  publish. The real path is unchanged: dependency order, crates.io
  credential prerequisite, per-crate `cargo publish`, indexing sleep, and
  `set -e` stop-on-failure. It has no checkpoint or skip state: a partial
  real publication requires the maintainer to resume manually from the
  failed crate, and rerunning the script starts again at `kindling-types`.
  The release-docs workflow exercises the script with process mocks; the
  audited `publish_preflight` evidence command remains
  `DRY_RUN=1 scripts/publish.sh`, and a dry-run is never represented as a
  published/verified receipt.

### Security

- **Capture boundaries.** Inline URL redaction covers bracketed IP literals in
  the hook and service. Shell assignment redaction consumes escaped separators
  as part of the value. When wrap truncates output or stops reading before
  EOF, it drops the final token unless a whitespace boundary confirms it is
  complete.

- **JSON dependency floor.** The Rust workspace requires `serde_json` 1.0.157
  or later, including in published crate dependency metadata.
  [RUSTSEC-2026-0649](https://rustsec.org/advisories/RUSTSEC-2026-0649.html),
  [RUSTSEC-2026-0650](https://rustsec.org/advisories/RUSTSEC-2026-0650.html),
  [RUSTSEC-2026-0659](https://rustsec.org/advisories/RUSTSEC-2026-0659.html).

- **Authenticated loopback transport.** The daemon publishes a fresh TLS
  certificate and bearer together in a sibling credential file. The client
  trusts that certificate for the request connection before sending any HTTP
  bytes. Credential rotation installs a new file atomically, with Unix
  owner-only permissions from creation. An anonymous `/v1/health` response
  omits `storagePath` and `projects`. Authenticated TCP clients and Unix socket
  clients continue to receive both fields.
- **Hook input confidentiality.** The hook masker consumes quoted assignments
  through the closing delimiter, or to the end of input for an incomplete
  quoted value. Stdin parse errors format only a fixed category and position.

- **Vite test tooling upgraded (PR #278).** The workspace uses Vite 8.3.8
  with Vitest 5.1.1, moving outside the five Vite advisory ranges affecting
  7.3.5. Vite brings Rolldown 1.2.19 and the Rollup override is removed.
  The PostCSS and Picomatch overrides follow Vite’s declared minimums.
  VSIX packaging continues to use its direct esbuild dependency.

- **Development-tooling dependency alerts resolved (PR #299).** Two alerts
  that Dependabot could not fix within the existing version ranges are now
  closed, both under `@vscode/vsce`. `@azure/identity` refreshes to 4.14.1,
  which pulls `@azure/msal-node` 7.2. A `minimatch@10: ^11.0.1` override in
  `pnpm-workspace.yaml` lifts vsce's minimatch, since vsce 4.1.1 still requires
  `^10.2.6`; drop the override once vsce allows minimatch 11. Both are dev
  dependencies. The VSIX built with the override is byte-identical to the one
  built from main (same 7 files and contents) on Node 22 and Node 24. The two
  vitest-related alerts (`@vitest/mocker`, `tinypool`) were closed separately
  by the Dependabot vitest 5.1 bump.

- **Windows output-path guard compares file identity (#431).**
  `crates/kindling/src/commands/output_path.rs` compared `dev`/`ino` on Unix
  only. On Windows, `same_file_handle` returned `false` and the pre-check
  relied on `canonicalize`, which doesn't unify hard links, so a distinct
  hard-link name for the database reached `set_len(0)` in
  `open_output_verified`. Both checks now use the `same-file` crate (already
  in the lockfile via walkdir; now a direct dependency of
  `eddacraft-kindling`): `is_same_file` for the path pre-check (only when
  the output already exists as a regular file, because reading identity opens
  the path and opening a FIFO for reading blocks until a writer appears;
  blind verification caught `export out.fifo` hanging), and
  `Handle::from_file` on a clone of the opened handle against
  `Handle::from_path(db)` after open. Those compare `dev`/`ino` on Unix and
  volume serial plus file index (`GetFileInformationByHandle`) on Windows.
  `same_file_handle` now returns `Option<bool>`, and a regular file whose
  identity can't be read is refused instead of truncated. Special files
  (`/dev/null`, `NUL`) are never truncated and stay allowed. The hard-link
  unit and CLI tests (`export_security.rs`) are no longer `cfg(unix)`, and
  the existing `windows-latest` job in `rust.yml` now runs them natively.
  Symlink tests stay Unix-only, because creating a symlink on Windows needs
  a privilege the runner can't be assumed to hold.

### Fixed

- **Spool lock files unlock before they close (`kindling-client`).** `FileLock::Held` now wraps a `HeldLock` whose `Drop` calls `File::unlock`. A lock file is opened close-on-exec, but a process another thread is spawning holds a duplicate of the descriptor until it execs. A `flock` lock belongs to the open file description, so closing our descriptor did not release the lock while that duplicate existed, and the next `try_lock` on a freshly opened descriptor returned `WouldBlock`, skipping the drain. This made `overloaded_daemon_never_dead_letters_an_entry` (and, less often, `poison_head_is_dead_lettered_after_three_failures`) fail when other tests in the binary spawned child processes: under 8-way parallel runs of `spool_process_lock`, about half the runs failed before and 64 of 64 passed after. An explicit unlock releases the lock for every copy of the description.
- **Non-keyed client setup is bounded and off the runtime thread (#454).**
  `request_inner` (`crates/kindling-client/src/transport.rs`) now starts one
  setup deadline and passes it to the UDS and TCP connect paths and to the
  TCP token read; the old `offload_setup = progress.is_some()` switch is gone.
  Spawn, port-file reads and token-file reads all run through
  `run_blocking_setup` and a new `bounded_setup` helper, which maps an
  expired budget to `io::ErrorKind::TimedOut`; the token read is no longer
  dependent on the keyed attempt's outer timeout. Spawn-failure logging is a
  detached `spawn_blocking` write with the original detail, so a slow log
  filesystem does not hold the call and keyed logs no longer lose the
  message. The hook calls `shutdown_background()` after `block_on`:
  dropping a runtime waits for started blocking tasks, so offloading alone
  would still have let a stuck `exec` or setup read hold the hook until
  Claude Code killed it. Tests use a `Spawner::custom` that blocks until
  released: a caller's 100 ms timeout now fires while it is blocked, and UDS
  and TCP calls return at the connect budget; a hook unit test proves
  teardown does not wait for a surviving blocking task. The existing
  `default_spawner` external watchdogs stay.
- **Timeout tests bound the request they await, and prove the configured
  deadline (#413, #426, #427).** Recovery tests in
  `crates/kindling-server/tests/recovery.rs` wrapped each HTTP exchange in
  `tokio::time::timeout`, so a stuck `send` fails the test instead of hanging
  past the elapsed assertion. Runtime timeout tests tighten the allowed
  window to 200 ms + 400 ms (a fixed 1 s timeout misses it) and add
  `post_start_request_fails_within_budget`: a listener answers the start-up
  probe, then holds later connections, so `runtime.client()` uses the
  configured budget after start, not only the getter. The client stalled-body
  test delays response headers by 350 ms of a 500 ms budget, so a restarted
  body timer would miss the 200 ms slack. Production timeout code is
  unchanged; this does not overlap the #454 connect-budget work in #479.
- **Corpus p50, Homebrew formula tests and integration evidence.**
  `retrieve_corpus` takes p50 from `LatencySummary` (nearest rank:
  `ceil(quantile * n) - 1`), so even sample counts match the rest of
  `kindling-bench` (#389, #480). The Homebrew formula tests read each checksum
  from the platform block that owns its target URL, so hashes swapped across
  platforms fail (#391, #481). The integration evidence registry matches test
  snippets in uncommented source, so a commented-out test no longer counts as
  coverage (#392, #482).
- **Schema check reads one snapshot (#476).** `ensure_schema`
  (`kindling-store/src/db.rs`) read `PRAGMA user_version` and the
  `observations` table check as two autocommit statements. A peer's
  bootstrap (`BEGIN IMMEDIATE`, the schema DDL and `user_version = 6` in one
  transaction) could commit between them, so the opener saw version 0 and the
  tables, the pre-005 TypeScript signature, and returned `SchemaTooOld`. It
  now reads both in one `SELECT` (`pragma_user_version` and `sqlite_master`),
  so they share a snapshot. The race failed
  `fresh_bootstrap_is_atomic_under_concurrent_opens` about once in 300 runs
  locally and once in CI (#475). The new
  `a_peer_bootstrap_during_the_schema_check_is_seen_whole` test reproduces it
  deterministically: an authorizer hook commits a peer's bootstrap when the
  opener first prepares a read of `sqlite_master`, which is after the old
  version read and before any read of the combined statement. The concurrent
  test then passed 600 runs in a row.
- **Spool file robustness in `kindling-client` (#346, slice 346a).** The
  first of three slices for #346 (council decision 2026-12-07); the
  cross-process lock, drain budget, poison-head handling and hook wiring
  follow in 346b and 346c. Changes in `crates/kindling-client/src/spool.rs`:
  - `read_spool` reads bytes and returns `SpoolRead { entries, malformed }`.
    A line that fails `serde_json::from_slice` is skipped and counted
    wherever it is. Before, only the last line could fail; any other bad line
    returned `SpoolError::Serde` from every read path, so the spool stayed
    stuck until hand-edited, and invalid UTF-8 failed the whole read. Rewrites
    drop the skipped lines and add their count to a new `malformedDropped`
    sidecar field. No public status field was added.
  - `append_to_spool` opens the file read+append, checks the last byte, and
    writes `["\n"] + line + "\n"` in one `write_all`. Before, it made two
    writes, so a crash between them, or an earlier torn tail, joined the next
    entry to a fragment and lost it.
  - `flush` commits by id. It records the keys it delivered (observation id,
    or the serialized entry when the id is absent) as a multiset, re-reads
    the spool after replay, and removes only those. Before, it rewrote
    `entries[replayed..]` from its snapshot, deleting anything another
    `SpooledClient` on the same path appended during replay. The in-process
    lock is still held across replay; the drain-leader lock is 346b.
  - The parent directory is created with `DirBuilder` (recursive, `0700` on
    unix). The spool is created `0600`, temp files are created `0600` with
    `create_new`, and `replace_file` removes the temp file if the write or
    rename fails. Before, a failed sidecar rename left
    `*.status.json.tmp-<uuid>` behind.
  - Sidecar writes are read-modify-write: `update_runtime` re-reads the
    sidecar, applies field changes to it, adds this client's unwritten counter
    delta, and keeps the delta if the write fails. `spool_status` reads the
    sidecar the same way. Before, each client persisted its construction-time
    snapshot plus its own increments, so the last writer erased the other
    client's counts. `lastRetentionCheckMs` is now kept in the sidecar and
    loaded at construction, so a new process (one per hook) skips an age
    check another process ran less than a second ago. A persisted time in the
    future is ignored, so a clock stepped back cannot switch the check off. Old sidecars
    still load; both new fields are `#[serde(default)]`.
  - `append_to_spool` no longer wraps the "unknown" pending-count sentinel
    (`usize::MAX`) to 0 when it adds one.
  - Tests in `crates/kindling-client/tests/spool.rs`: torn tail then append,
    a malformed middle line (outage and recovery), missing directory and
    modes, temp cleanup after a failed sidecar write, an append during a gated
    replay against a mock daemon, counter merge across two clients, and
    persisted retention-check time. All seven fail on the previous code.
- **Cross-process spool lock, drain budget, dead-letter and loss counters
  in `kindling-client` (#346, slice 346b).** The second of three slices for
  #346 (council decision 2026-12-07: Q1 and amendments 3, 4 and 7). Hook
  wiring is 346c. Changes in `crates/kindling-client/src/spool.rs`:
  - `SpoolConfig::with_process_lock(bool)`, off by default, so
    `kindling-runtime` keeps in-process locking only. When on, the client
    uses two lock files named by appending to the spool path's `OsString`
    (not `with_extension`): `<spool>.lock` and `<spool>.drain.lock`. Both
    are opened read+write+create with `truncate(false)` and mode `0600`
    (the `kindling-server` `pid.rs` pattern), are never deleted, and the
    data file is never locked. Locks use `File::try_lock` (stable since
    Rust 1.89, the MSRV): `flock` on unix, `LockFileEx` on Windows.
  - `<spool>.lock` is taken by polling `try_lock` every 5 ms through
    `tokio::time::sleep` (`lock_file_within`), never a blocking `lock()`.
    It is held only around synchronous work: an append (`append_entry`, the
    346a single-write append), the commit rewrite, a retention-trim rewrite
    and the sidecar read-modify-write. It is never held across a daemon
    request, an awaited I/O call or a spawn. The order within a process is
    always the tokio mutex, then the lock file (`lock_spool`), and the
    commit drops the spool guard before its sidecar update, so `.lock` is
    never taken twice by one task. An append waits up to 500 ms; on timeout
    it writes nothing, returns `SpoolError::Io(TimedOut)` and adds one to
    `lost`. Appending unlocked could race a commit's rename and lose the
    line silently, so a counted, reported loss was chosen over a silent one.
    A sidecar update waits up to 100 ms and then writes anyway (zero wait
    when recording a loss caused by a busy lock), so a wedged lock never
    hides a counter; the cost is a possible missed concurrent increment.
  - Drain leadership: `drain()` tries the in-process `drain_lock` mutex,
    then `<spool>.drain.lock`, each once. The loser returns a skipped drain;
    `flush()` reports `replayed: 0` and the pending count, and
    `append_observation` sends its own observation directly instead of
    spooling it behind a backlog another process is draining. The leader
    snapshots the spool unlocked, replays, then commits under `.lock` with
    346a's re-read and remove-by-id. With the lock off, the drain still
    holds the in-process file mutex throughout, as before.
  - Fail open: a lock file that can't be opened, or a `try_lock` hard error
    (`TryLockError::Error`, such as `ENOLCK` or `ENOTSUP`), is
    `FileLock::Unavailable`. Appends still go ahead and the message is
    recorded as `last_error`. A drain or trim, which rewrites the spool, is
    skipped. Delivered entries left behind by a commit that could not lock
    are replayed later and deduplicated by id.
  - With the lock on, the backlog check is the spool file's size and
    `pending_count()` re-reads the file, since other processes change it.
    An empty spool on the healthy path takes no lock and creates no file.
  - Amendment 4: `SpoolConfig::with_drain_budget(Duration)`, default `None`.
    The deadline is checked before each replay request, progress is
    committed, and `append_observation` then spools its own observation.
    The budget applies to `flush()` as well.
  - Amendment 3, poison head: a non-connectivity replay error is classified
    by `rejection_kind`. `Api` `4xx` (except `408` and `429`) is final and
    the entry is dead-lettered at once. Other `Api` statuses and `Decode`
    are counted per entry key in a new sidecar map, `replayFailures`
    (serde default, omitted when empty); the third failure dead-letters the
    entry. Before that the drain stops with the entry kept at the head, so
    order holds. `SchemaMismatch`, `InvalidRequest` and `Io` are client-wide
    (every entry, and the new observation, would fail the same way): they
    stop the drain without counting and still propagate from both calls.
    Dead-lettered entries are appended to `<spool>.dead.ndjson` with
    `append_entry` (single write, `0600`) and removed at commit like
    delivered ones; failure counts of entries no longer in the spool are
    pruned at commit. Connectivity errors stop the drain without counting.
  - Behaviour change: `append_observation` used `self.flush().await?`, so
    any rejection of a backlog entry failed every later append and the entry
    never left the head of the spool. It now calls `drain()` and propagates
    only client-wide errors. `flush()` keeps returning the error while it
    keeps an entry.
  - Amendment 7: new `#[non_exhaustive]` `SpoolLossCounters { lost,
    quarantined, dead_lettered }` (`u64`, `Serialize`), with
    `SpooledClient::loss_counters()` and
    `SpooledClient::loss_counters_from_path()`. `quarantined` is 346a's
    `malformedDropped`; `lost` and `deadLettered` are new sidecar fields
    (serde default). `SpoolStatus` is unchanged. `kindling spool status`
    prints them and flattens them into its `--json` object.
  - Tests: new `crates/kindling-client/tests/spool_process_lock.rs` re-runs
    its own test binary as child processes (`child_role`, selected by
    `SPOOL_LOCK_ROLE`) and uses a Unix-socket mock daemon with latency,
    per-id rejections and a gate. It covers N×M concurrent appends without
    a daemon, an append storm during a slow drain, two concurrent drainers,
    a held `.lock` (bounded append, counted lost), a held `.drain.lock`
    (direct delivery), SIGKILL of a lock holder and of a drainer, a daemon
    spawned mid-drain not inheriting the drain lock, an unopenable lock path
    failing open, a healthy empty spool creating no files, the drain budget,
    a poison head dead-lettered after three failures, a `4xx` dead-lettered
    at once, and loss counters across processes. Ten fail on the 346a code
    (with the new API stubbed); the CLOEXEC, SIGKILL, N×M and empty-spool
    cases are regression guards. `tests/spool.rs` adds a real-daemon case
    (default config) where an entry for a missing capsule is dead-lettered,
    and `crates/kindling/tests/spool_cli.rs` checks the new JSON fields. The
    lock-only cases also run in the `windows-tcp` CI job.
- **Claude Code capture hooks spool on daemon failure (#346, slice 346c).**
  The last of three slices for #346 (council decision 2026-12-07: scope items,
  Q2 and amendments 2, 8 and 9). Closes #346.
  - Hooks: `post-tool-use`, `post-tool-use-failure`, `user-prompt-submit` and
    `subagent-stop` append through a `SpooledClient` (new
    `crates/kindling/src/hook/capture_spool.rs`) with the cross-process lock
    on, a 1.5 s drain budget and an 8 MiB / 7-day retention. The spool is per
    project, `~/.kindling/projects/<project_id>/hook-spool.ndjson`. Other
    hooks still use a plain client. The public `hook::dispatch` signature is
    unchanged and still appends directly.
  - Time budget: Claude Code kills a hook after 5 s. A first version summed
    lookup (0.5 s) + drain budget (1.5 s) + connect (1 s) + one request
    (2 s) to exactly 5 s, which review (F1) showed left out the health probe
    before a drain, the commit after it, and the spool, retention and sidecar
    lock waits (500 + 500 + 100 ms each). The fix is one deadline:
    `CAPTURE_DEADLINE`, 4.5 s from hook start (before stdin is read), passed
    to the new additive `SpooledClient::append_observation_with_deadline` and
    `spool_after_failure_with_deadline`. The existing methods are unchanged.
    With a deadline, every request (the health probe, each replay, the own
    event) is cut off at the smaller of the client's request timeout (2 s for
    capture hooks, `CAPTURE_REQUEST_TIMEOUT`; other hooks keep 3 s) and the
    deadline less a 300 ms spool reserve; a cut-off request is treated as a
    connectivity failure, so the event is spooled. The drain budget is
    shortened to the same point. With less than 50 ms of network time left,
    nothing is sent and the event is spooled. Every `<spool>.lock` wait
    (append, retention, commit, sidecar) is capped at the time left, and
    retention maintenance is skipped with less than 1 s left. The capsule
    lookup is capped at min(0.5 s, time left), and the direct fallback after a
    spool failure at the time left. Worst case: the hook returns 4.5 s after
    it starts, plus process start-up and exit, plus the file I/O the deadline
    does not bound: a drain parses the whole spool before replaying and
    re-reads and rewrites it after its commit lock wait, and retention
    maintenance (started only with 1 s or more left) parses it too. That
    grows with the spool and the host's load, and with a full 8 MB backlog on
    a heavily loaded host it can exceed the 500 ms margin (see Perf). The
    hook no longer re-reads the spool to print a pending count after
    spooling. In-process mutex waits are uncontended in a hook. The
    council asked for a drain budget of about 2 s; 1.5 s leaves the own event
    a full 2 s request inside the deadline (4.5 - 0.5 - 1.5 - 0.3 = 2.2 s).
  - Amendment 8: the hook stamps `ts` at capture (`capture()` in
    `hook/mod.rs`), so a late replay keeps the event's time. `mapping.rs` is
    unchanged. The hook also assigns a random v4 id to an event without a
    #345 deterministic id before the append, so a replay dedups.
  - Amendment 9: when the capsule lookup fails with a connectivity error
    (`Unavailable` or `Http`, not the lookup's own timeout), the hook calls the
    new `SpooledClient::spool_after_failure`, which writes the entry without a
    network attempt.
  - Amendment 2: if the spool fails with anything other than a client error
    (I/O, lock path, a directory in the way), the hook prints a warning and
    appends directly, bounded by a 4.5 s deadline from hook start. No
    `.corrupt-<ts>` rename at hook level: the library already skips and
    counts malformed lines.
  - Q2 masking: new additive `SpoolConfig::with_entry_sanitizer` (type
    `EntrySanitizer = Arc<dyn Fn(&mut ObservationInput) + Send + Sync>`, none
    by default) runs only where an entry is written to the spool;
    kindling-client gains no dependency on kindling-service. The hook's
    sanitizer builds an `Observation` and runs the service's
    `sanitize_observation_with_evidence`, then writes back content, scope and
    any provenance, so secrets never reach disk unmasked. The daemon masks
    again on replay; the healthy path is unchanged. `SpoolConfig` now has a
    hand-written `Debug`.
  - `rejection_kind`: `502`, `503` and `504` are a new `Overloaded` class that
    stops the drain like a connectivity error and never counts toward
    dead-lettering.
  - `kindling spool status` without `--spool-path` shows this project's hook
    spool, and prints `Dropped count`.
  - Tests: client tests for 502/503/504 (failed before: the first flush
    returned `daemon returned 502`), the sanitizer running only on spooled
    entries, and `spool_after_failure` making no request. Hook unit tests for
    masking: f(f(x)) == f(x) on realistic fixtures, a 20,000-input generated
    check that a second pass never reveals text the first hid (it does not
    assert idempotence: about 0.3 % of generated inputs change on a second
    pass, only by further masking), fake secrets built at runtime absent on
    disk. e2e tests: an outage hook exits 0 and spools; recovery replays each
    id once with its capture `ts`; two concurrent outage hooks leave two
    entries; a corrupt spool does not stop capture; a healthy capture creates
    no spool, lock or sidecar file; a replay of an event forgotten in between
    stays redacted. `spool_cli` checks the default path. The flaky
    `subagent_stop_wrong_typed_agent_field_still_captures` now warms the
    project before the hook runs, so the first capsule lookup does not race
    project creation.
  - Deadline tests (review F1): four in `spool_process_lock.rs`, with a 30 s
    client request timeout so only the deadline can bound the call: a daemon
    that never answers `/health` with a backlog, replays that never get an
    answer with no drain budget, a held `<spool>.lock` with the daemon down,
    and a deadline inside the reserve (no request at all). Each returns
    within its deadline plus 250 ms. All four failed with a stub that ignored
    the deadline: two ran past 10 s, one took 610 ms against a 200 ms
    deadline, and one delivered instead of spooling. An e2e test runs the
    hook with a backlog against a proxy that never answers `/health`: it
    returns in under 4.9 s with the event spooled behind the backlog. It
    passed before the fix too, because the 2 s request timeout already
    bounded that one probe; the unbounded sums need a slow connect or several
    stalls, which the client tests cover. The zero-margin sum test is
    replaced by one that checks the 500 ms margin and the own request's 2 s
    window.
  - Perf (release build, shared host, `kindling hook post-tool-use`): healthy
    path over 200 runs p50 6.3 ms / p95 12.8 ms before, 6.6 ms / 14.8 ms
    after. Outage with an empty spool: p50 12.1 ms before (event lost),
    7.3 ms after (event spooled). Outage with an 8 MB spool (20,620
    entries): p50 162 ms, p95 305 ms, and about 72 ms once the hook stopped
    re-reading the spool for its pending count. Hooks after recovery with
    that backlog, on a 4-core host at load average 6 to 9: 2.2 to 3.9 s, and
    once 5.5 s (load 9, while the healthy path's own max was 8.8 s). The
    drain and requests end by the deadline; the rest is parsing and
    rewriting the 8 MB file (review F2, not fixed here).
  - Later: capsule resolution by session id at replay, fsync, a
    cross-process outage fast path, SessionStart drain and surfaced counts,
    NFS segment mode, an MSRV CI job, masking for the kindling-runtime
    spool, and bounding the spool rewrite after a drain (review F2).
- **`kindling wrap` bounds pipe draining after the child exits (#385).**
  `spawn_and_capture` in `crates/kindling/src/commands/wrap.rs` waited for
  the child and then joined both drain threads, which only return at EOF. A
  background descendant that inherited the pipes kept them open after the
  direct child exited, so the joins (and `wrap`) could block forever. Each
  drain thread now reports on an `mpsc` channel when it finishes, and after
  `child.wait()` a new `wait_for_drains` waits at most `DRAIN_GRACE` (2 s,
  fixed; no flag or environment override, by maintainer decision) for both
  reports. If both arrive, the threads are joined as before. Otherwise they
  are left blocked in `read` and end with the process, the captures are read
  as they stand under their mutexes, and the child's exit status is
  unchanged. Trade-off: after `wrap` exits, a descendant still writing to the
  inherited pipe gets `EPIPE`/`SIGPIPE`. CLI tests cover a descendant that
  holds the pipes (`sleep 20 &`, exit 5: returns in about 2 s with exit code 5
  and the pre-exit output captured) and one that writes within the grace
  period (captured). Unit tests cover the timeout, completion and
  dropped-sender paths.

- **Provenance sanitizing keeps values whose keys collide (#402).**
  `sanitize_provenance_map` in `crates/kindling-service/src/filter/secrets.rs`
  inserted each sanitized key straight into the output map, so two distinct
  keys that sanitize to the same text (two token-shaped keys masked to
  `[REDACTED]`, or URL keys whose query strings are stripped) left only the
  later value. A new `ProvenanceKeyNames` gives the first key in input order (provenance maps keep insertion order
  through serde_json's `preserve_order`) the sanitized name and each later
  collider the first free `~N` suffix from `~2`. It skips names already
  written and the sanitized name of every key in the map, so a suffix never
  displaces a later key. The suffix comes from masked text only, so it leaks
  nothing, and the rule applies at every nesting level. Rejecting the
  observation or merging values into an array were rejected: rejection would
  start failing hook writes that used to succeed, and merging changes the
  value's type. The search for a free suffix resumes from a per-name cursor
  rather than restarting at `~2`: a passed-over name is in the output or the
  reserved set, neither of which shrinks, so it never becomes free again.
  That keeps the work linear. Restarting per key was quadratic: blind
  verification measured 94 s for 40k colliding keys in a release build. Service
  tests cover top-level and nested collisions, URL-strip collisions, a literal
  `~2` key before and after the colliders, unchanged redaction evidence, and
  20k colliding keys under a 30 s bound (about 2 s in a debug build).

- **`kindling wrap` stops relaying when the downstream pipe closes (#399).**
  `drain` in `crates/kindling/src/commands/wrap.rs` discarded the
  `write_all` and `flush` results, so after the parent's stdout or stderr
  closed it kept reading the child's pipe and the child never saw `EPIPE`.
  It now captures each chunk first, then stops on the first relay error;
  returning drops the reader, which closes the parent's end of the child's
  pipe. The stream that failed stops being captured from that point; the
  other stream keeps relaying. A unit test drives `drain` with a writer that
  returns `BrokenPipe`, and a CLI test wraps `yes`, closes the reader after one
  line and expects exit 141 within 10 s with the run recorded.

- **Import validates summaries and rejects future `createdAt` (#366).**
  `KindlingService::import` passed each bundle summary straight to
  `Store::import_summary`, a plain `INSERT OR IGNORE`, so only the schema's
  `confidence` CHECK and capsule FK applied. Since #351, tier 2 picks the
  closed summary in scope with the newest `created_at`, so a far-future
  imported summary stayed current indefinitely. A new crate-private
  `validate_imported_summary` (`crates/kindling-service/src/validation.rs`)
  runs the unchanged write-path `validate_summary` on the summary as given,
  then rejects `created_at > now + 5 min` (`IMPORT_FUTURE_TOLERANCE_MS`; the
  boundary itself is accepted). Rejection, not clamping, so no timestamp is
  invented. Summaries are checked before the dry-run short-circuit, so a dry
  run reports the same errors and counts only valid summaries; rejected ones
  are skipped with `Failed to import summary <id>: <messages>` and the rest of
  the bundle imports. `ImportOptions` and `ImportResult` are not
  `#[non_exhaustive]`, so the import clock is injected through a new additive
  `KindlingService::import_at(bundle, options, now)` following the service's
  `*_at` convention; `import` delegates with the system clock. Observations,
  capsules and pins are still not validated on import, direct writes are
  unchanged, and tier-2 ordering is unchanged. A pin whose target summary was
  rejected still imports and is skipped at retrieval. Tests:
  `crates/kindling-service/src/export.rs` (tolerance boundary, each validator
  rule, mixed bundle, dry run, current-summary selection) and
  `crates/kindling/tests/cli.rs` (`import --json` with a future-dated summary).
  The `v2_*` tests in `export.rs` cover "2.0" bundles with generic events: an
  invalid summary is skipped while everything else commits, an invalid
  generic row still fails the whole import, a dry run reports both, and
  tombstone precedence is unchanged.
- **VS Code Search Memory renders all three retrieval tiers (#363).**
  The `kindling.search` command rendered `result.candidates` inline in
  `extension.ts` and never read `pins` or `currentSummary`. Once #351 filled
  the current-summary tier from closed capsules, a repo-scoped search moved the
  latest summary out of the candidates (the contract excludes it before
  scoring), so the extension hid it and could print "No results found." for a
  non-empty result. Rendering moved to a pure `formatSearchResult` in
  `packages/kindling-adapter-vscode/src/search-format.ts` (no `vscode`
  import, so it is unit-tested under vitest). It prints `Pins (N):` with
  `[PIN] id (kind|summary)`, a preview and `Note: <reason>` when the reason is
  non-empty; `Current summary:` with id and confidence; then `Candidates:` with
  the unchanged `[id] (NN%)` entries. All tiers share one 200-character
  preview rule. `currentSummary` is treated as absent when it is `undefined`
  or `null`. The `Found:` line is relabelled `N candidates`, since
  `provenance.totalCandidates` excludes pins and the current summary. The
  retrieve request (repo-only scope, `maxCandidates` 10) is unchanged.
- **VS Code extension closes capsules without a placeholder summary (#364).**
  `deactivate()` called `WorkspaceCapture.closeAll` with
  `summaryContent: 'VS Code editor session ended.'` and
  `summaryConfidence: 0.5`, so `EditorSessionManager.onSessionEnd` sent
  `generateSummary: true` and the service wrote that text as a summary for
  every touched workspace folder. After #351 (tier 2 returns the newest
  closed-capsule summary in scope, `ORDER BY created_at DESC, id DESC`), that
  placeholder became the current summary for any repo where VS Code closed
  last. `workspace.ts` now exports `DEACTIVATE_CLOSE_SIGNALS`
  (`{ reason: 'extension_deactivate' }`) and
  `WorkspaceCapture.closeOnDeactivate()`, which `deactivate()` calls; each
  close is `PATCH /v1/capsules/:id/close` with body `{}`, so no summary row is
  written. `onSessionEnd` with explicit `summaryContent` is unchanged. Moving
  the call into the `vscode`-free `workspace.ts` makes it unit-testable; a
  live-daemon test checks that a repo-scoped retrieve keeps the earlier real
  summary as `currentSummary`. Existing placeholder rows are not rewritten.
  Opting the editor into the deterministic digest (#348) is a separate choice.
- **Hook observations attach to the session capsule (#333).** Every capture
  hook (PostToolUse, PostToolUseFailure, UserPromptSubmit, SubagentStop)
  appended with `capsuleId: None`. They now look up the session's open capsule
  (`GET /v1/capsules/open?sessionId=`, keyed by `HookInput::session_key()`)
  and pass its id to `append_observation`, so the service writes the
  `capsule_observations` link in the same transaction as the observation. One
  extra local daemon round trip per captured event; no API change (a
  server-side "attach to the session's open capsule" option was rejected as a
  daemon API change). With no session id or no open capsule the observation is
  appended unattached. Capture hooks never open a capsule: nothing would close
  one opened by an event that arrives after SessionEnd, and parallel tool
  hooks would race to open it. A failed lookup is logged and the observation
  is still appended unattached. The lookup is capped at 0.5 s, connect
  included, so it and the append (1 s connect budget plus a 3 s request) together
  stay inside the 5 s capture-hook timeout, at most 4.5 s, that #353's per-request deadline was sized for (one 3 s request per
  capture hook). An event that races SessionEnd can attach to
  the just-closed capsule (the store's attach doesn't check status), which is
  the session it belongs to.
- **Session capsule closes on `SessionEnd`, not `Stop` (#334).** Claude Code
  fires `Stop` per turn ("when the main Claude Code agent has finished
  responding") and `SessionEnd` once, with a `reason` (`clear`, `resume`,
  `logout`, `prompt_input_exit`, `other`); SessionEnd output is discarded and
  its hooks share a 1.5 s budget that plugin `timeout`s can't raise. Added
  `HookType::SessionEnd` (`kindling hook session-end`), which closes the
  session's open capsule by `session_key()` (passing a caller-supplied
  `summary` through, as `stop` did) and never touches another session's
  capsule. `HookType::Stop` stays parseable so existing registrations exit
  cleanly, but dispatches to a no-op. `hooks.json` registers `SessionEnd` and
  drops `Stop`, so no process is spawned per turn. A repeated SessionStart
  for a still-open session (`compact`, `resume`) keeps reusing it through the
  existing 409-as-success path; after `SessionEnd`, a resumed session opens a
  new capsule because capsules never reopen. The `reason` isn't stored: the
  close has no field for it and the schema is unchanged. `session-end` never
  starts the daemon: a cold spawn can use the client's whole 1 s connect
  budget before the two close requests, so it skips when the daemon's socket
  (or port file) is missing and gives its client a spawner that refuses, which
  covers a stale socket. The capsule then stays open for recovery (#358). This
  uses the existing `Spawner::custom` hook rather than a new client option,
  because `Spawner` and `ClientConfig` are exhaustive public types in the
  published `kindling-client`. Hooks route by the payload `cwd`, so a session
  whose cwd moves into a different repository mid-session captures unattached
  events there and leaves its capsule open in the first project (routing is
  tracked in #344).
- **Hook capsule key without a session id (#335).** SessionStart fell back to
  `session-<epoch ms>` when the payload had no `session_id`, while Stop and the
  capture mapping fell back to `"unknown"`, so the capsule could never be found
  again. A per-process timestamp can't be shared between hook processes, and a
  fixed placeholder would let unrelated id-less sessions open and close each
  other's capsule, so there is now no fallback for the capsule key:
  `HookInput::session_key()` returns the trimmed `session_id`, or `None` when
  it is missing, empty or blank, and the capsule lifecycle hooks skip capsule
  work on `None`. Trimming matches the daemon's `GET /v1/capsules/open`, which
  trims the id and rejects a blank one; without it a blank id opened a
  capsule the close could never look up, and a padded id was opened padded but
  looked up trimmed. Captured
  observations still record `scopeIds.sessionId: "unknown"` (unchanged, Node
  parity). Covered by hook end-to-end tests in `crates/kindling/tests/e2e.rs`.
- **CLI pins carry the project scope (#338).** `run_pin`
  (`crates/kindling/src/commands/pin.rs`) passed `scope_ids: None` on both the
  embedded and daemon paths, so `pins.repo_id` was `NULL`. Session-start and
  pre-compact context select pins with `{ repoId: <project root> }` through
  `list_active_pins`, an exact-match filter that `NULL` never satisfies, so
  CLI pins (including the plugin's `/memory pin`, which shells out to
  `kindling pin --db …`) were never injected. The pin's `repoId` now defaults
  to `current_project_root()`, the hooks' resolver (`KINDLING_REPO_ROOT` when
  cwd is inside it, else the raw Git toplevel, else cwd), which is also what
  the CLI routes the daemon and per-project database by. `resolve_repo`, the
  `log`/`search` default, was not reused: it yields no scope outside Git,
  ignores `KINDLING_REPO_ROOT`, and uses native separators on Windows, so it
  would not always match the injection scope. An additive `--repo <id>`
  overrides the default. Existing unscoped pins are not migrated. Tests:
  `crates/kindling/tests/pin_scope.rs` (daemon end-to-end through
  `hook session-start`, and embedded with a shared `--db`, including summary
  pins and `--repo`).
- **FTS corruption from a repeat forget; schema revision 9 (#321).**
  `observations_fts` is an external-content FTS5 table that leaves redacted
  rows out. The `observations_fts_update` and `observations_fts_delete`
  triggers always sent FTS5 a `'delete'` for the old row, even when it was
  redacted and so had never been indexed. FTS5 doesn't check `'delete'` values
  against what it stored, so the stray delete corrupted the index's statistics
  and `bm25()` returned NULL for terms the row shared; retrieval then failed
  with `InvalidColumnType(.., "fts_rank", Null)`. A repeat `forget` triggered
  it, as did any update or delete of a redacted row.
  - **Triggers:** both now use `INSERT … SELECT 'delete', … WHERE
    OLD.redacted = 0`.
  - **Store:** `redact_observation` updates only `WHERE redacted = 0`, so a
    repeat forget fires no trigger and returns `Ok` (HTTP 204, unchanged).
    Only an unknown id is `ObservationNotFound`.
  - **Migration 009 (`009_fts_redacted_guard`, additive, `user_version`
    stays 6):** in one `BEGIN IMMEDIATE` transaction, re-checking row 9 under
    the lock, it drops and recreates the two triggers, repairs the index if it
    is damaged, and records row 9. The repair is `'delete-all'` plus a
    re-insert of the non-redacted rows. The issue proposed `'rebuild'`, but
    that re-indexes every content row, redacted ones included. Legacy test
    databases without `observations_fts` only record row 9.
  - **Damage detection:** `'integrity-check'` can't be used (it flags every
    selectively indexed table), and `fts5vocab` counts don't move. FTS5's
    averages record (`observations_fts_data` block 1, first varint = indexed
    row count) does: every stray `'delete'` lowers it by one. Migration 009
    re-indexes only when that count differs from the non-redacted row count,
    and skips the check when no row is redacted. A missing or unreadable
    record counts as damaged, the safe direction. The record's layout is
    FTS5-internal but has been stable since FTS5 shipped (SQLite 3.9, 2015).
  - **Cost, measured on the 220k-row perf corpus (450 MB):** first open of a
    store with a forgotten row but an intact index takes 0.14 s (the check is
    about 26 ms); a damaged store's repair takes about 6.5 s, once. Later
    opens take 4 ms. None of the 10 real stores sampled (up to 2.1k rows) had
    a forgotten observation. An earlier draft re-indexed every store with a
    redacted row (6.4 s on the same corpus).
  - **Where the cost lands:** the daemon opens (and migrates) a project's
    store lazily, inside the shared project registry lock in
    `kindling-server` `state.rs` (`project_for`). A slow migration therefore
    briefly delays first requests to every project, as revision 8's backfill
    already did. Hook requests have no request timeout, so they wait rather
    than drop.
  - **Tests:** `crates/kindling-store/tests/schema_revision_9.rs` compares
    `observations_fts` with a freshly built reference index term by term
    (matching rowids and `bm25` scores).
- **Current-summary tier reads closed capsules (#339).** The orchestrator
  (`crates/kindling-provider/src/orchestrator.rs`) filled tier 2 only when
  `scopeIds.sessionId` was set, from `get_open_capsule_for_session` and that
  capsule's latest summary. `close_capsule` writes summaries in the same
  transaction that closes the capsule, so the tier was empty outside imported
  data. This port of the TS orchestrator contradicted
  `docs/retrieval-contract.md`, which specifies the latest closed-capsule
  summary scoped by `scopeIds`. New
  `SqliteKindlingStore::latest_closed_summary_for_scope` joins `summaries` to
  `capsules`, keeps `status = 'closed'`, applies each set scope dimension to
  the capsule's columns (as pins and the provider do), and orders by
  `created_at DESC, id DESC`, so ties never depend on insertion order. The
  orchestrator calls it for every scope and still passes the summary id in
  `exclude_ids`, so it is excluded before normalisation, as the contract
  states. The provider is unchanged and every search parity case is
  byte-identical. A summary that is already pinned in the request's scope
  (matched on target type and id) is returned only as a pin and tier 2 is
  left empty, so no entity appears in two tiers. In the frozen
  TS parity goldens both capsules are open, so the three session retrieve
  cases now expect no current summary. The session's summary joins the
  candidates: it is ranked in two cases and cut off by `maxCandidates: 2` in
  the third. In the `sess-2` case it also joins normalisation, and `obs-8`
  scores 0.29 instead of 0.64. PreCompact's `latest_summary_for_scope` is
  untouched (#337).
- **Request deadline in `kindling-client` (#341).** `transport::send_http`
  awaited the HTTP/1 handshake, `send_request` and the body `collect()` with
  no timeout; only `ensure_connected{,_tcp}` was bounded, by
  `connect_timeout`. The exchange now runs under `tokio::time::timeout`, so a
  call takes at most `connect_timeout + request_timeout`. The connection
  driver task is aborted through a drop guard on every exit path, including
  the timeout.
  - **API (additive).** `Client::with_request_timeout(Duration)`,
    `Client::request_timeout()` and `DEFAULT_REQUEST_TIMEOUT` (30 s). The
    setting lives on `Client`, not `ClientConfig`: `ClientConfig` has only
    public fields and is not `#[non_exhaustive]`, so a new field would break
    struct-literal construction.
  - **Error mapping.** A timeout is `ClientError::Http` with a message naming
    the method, path and budget. A new variant would break exhaustive matches,
    because `ClientError` is not `#[non_exhaustive]` either. `Http` rather
    than `Unavailable`, because the daemon was reached and the request may
    already have been sent or committed. `SpooledClient` already treats `Http`
    as a connectivity failure, so a timed-out append is spooled; its replay
    carries the same id and the daemon deduplicates it.
  - **Defaults.** 30 s for the SDK: a backstop, six times the store's 5 s
    busy timeout, with room for a first-open migration or a large retrieval.
    3 s for the Claude Code hooks (`HOOK_REQUEST_TIMEOUT`): 1 s connect + 3 s
    = 4 s per request, under the 5 s capture-hook timeout (one request) and
    the 10 s SessionStart/PreCompact/Stop timeout (at most two requests).
    `kindling-runtime` builds its client with `Client::with_config` and
    inherits the 30 s default; #362 adds `RuntimeConfig::with_request_timeout`.
  - **Tests.** `crates/kindling-client/tests/request_timeout.rs` runs
    listeners that accept and never reply (UDS and TCP), checks the error
    fires between the budget and budget + 2 s, checks a live daemon is
    unaffected under a 2 s budget, and checks a timed-out `SpooledClient`
    append is spooled. `crates/kindling/tests/e2e.rs` runs the
    `post-tool-use` hook against a stalled socket. It exits 0 in about 3 s
    and logs the timeout; before the fix it hung until the test's 30 s guard.

- **Benchmark resource sampling accuracy (#178).** Three fixes in
  `kindling-bench`'s `/proc` sampler (`crates/kindling-bench/src/resources.rs`):
  - **CPU normalisation.** `cpuCores` divided process jiffies by the host-wide
    `/proc/stat` totals but scaled by `available_parallelism()`, which follows
    the affinity mask or CPU quota. The CPU count now comes from the `cpuN`
    lines of the same `/proc/stat` read. **Earlier `cpuCores` results from
    affinity-restricted or quota-limited containers understated CPU use**, by
    the ratio of usable to online CPUs. For example, a process saturating 2 of
    8 CPUs reported 0.5 cores instead of 2.0. Unrestricted hosts were
    unaffected.
  - **Logical reads exclude the sampler.** Each poll read four `/proc` files,
    and every `read()` advanced the process's `rchar`, so `logicalReadBytes`
    included the sampler's own traffic. On the test host that was about 650 KB
    in an idle 200 ms window at a 1 ms interval. The amount per poll depends on
    the host, since `/proc/stat` grows with the CPU count. Trimming the poll
    alone would still leave about 690 KiB/s at the bench's 2 ms interval. The
    poll now reads only `/proc/self/status` and counts `/proc/self/fd`, which
    uses `getdents64` and is not counted in `rchar`. Every `/proc` read counts
    the bytes `read()` returns, which is exactly what `rchar` counts, and the
    total is subtracted. The start snapshot reads `/proc/self/io` last and the
    finish snapshot reads it first. The kernel adds an `io` read's own bytes
    after the value it reports, so the start snapshot's `io` read length is
    subtracted too. An idle window now reports exactly 0, and a test pins it.
    **Earlier `logicalReadBytes` figures are inflated** by that overhead.
  - **Final-sample peak test.** The worker no longer takes a snapshot when it
    starts, because that snapshot raced the workload. The test runs with an
    hour-long interval, so no poll fires, writes every byte of a 16 MiB buffer,
    and asserts that the peak over start reflects it, which only the finish
    snapshot can see. A mutation that drops the finish snapshot from the peak
    fails it.

- **Exact composite ranking in the local FTS provider (#188).**
  `LocalFtsProvider::search` applied `ORDER BY f.rank LIMIT max_results` to
  each entity type before BM25 normalization and the recency blend. A match
  outside a type's BM25 shortlist was never scored even when its composite
  score was higher, and normalization ran over the shortlist only, so scores
  changed with the limit. The orchestrator passes `max_candidates` (default 10)
  as that limit, so any query with more than 10 matches of one type could be
  affected. The provider now reads `(rowid, id, rank, recency)` for every
  filtered match of both types, normalizes and scores in Rust (same formula and
  rounding), takes the top `max_results` with `select_nth_unstable_by`, and
  hydrates only those rows by rowid. Ties are ordered observations first, then
  BM25 rank, then `id` (previously equal-rank order was unspecified). The scan
  and hydration share one read transaction when the connection is in autocommit
  mode; a hydration miss or id mismatch is an error. Non-finite scores map to
  0.0. Row-decoding errors now surface only for returned rows.
  - Two frozen TS-parity entries were hand-edited, both cases that limit below
    the match count: search "scoped to repo with maxResults" keeps the same ids
    with corrected scores (0.8176/0.8076 to 0.8551/0.8451), and retrieve
    "session scope with maxCandidates" changes from `[obs-4 0.7, obs-5 0.28]`
    to `[obs-5 0.8551, obs-6 0.8451]`, the prefix of the unlimited case.
  - Cost: every match's base row is now read to get `ts` and the scope
    columns. On the small-content `ranked-retrieve` bench (2k-200k matches) p50
    is unchanged (200k: 169 ms before, 156 ms after). With 8 KB content, where
    those columns sit behind the content overflow pages, an unscoped query over
    20k matches went from 15 ms to 83 ms (100k: 73 ms to 397 ms). The old query
    was fast there because `LIMIT` stopped the join early. Selective scopes got
    faster, because without `ORDER BY` the planner can drive from the scope
    index (200k matches, 1% scope: 225 ms to 44 ms). Moving `ts` and the scope
    ids into the FTS table as `UNINDEXED` columns would remove the base-row
    reads; that is a schema change and is left for a separate proposal.
- **Daemon ownership is an OS file lock (GH-171).** `acquire_pid_lock`
  replaced a check-then-act protocol on PID-file contents (read, liveness
  check, remove, write) that had no mutual exclusion: concurrent starters
  could all win (3 owners in the first round of a 6-starter test), stale
  cleanup could delete a successor's file, and on Windows the liveness check
  always reported "dead". PR #281's `create_new` variant still let 4 starters
  produce multiple owners in 2,084 of 3,000 rounds.
  - Ownership is `std::fs::File::try_lock()` (stable since 1.89, the MSRV;
    `flock` on Unix, `LockFileEx` on Windows) on `pid_path.with_extension("lock")`,
    held by `PidGuard` for the daemon's lifetime. The OS releases it on
    process death, so stale cleanup and `process_is_alive` are gone, and so is
    the `nix` dependency of `kindling-server`.
  - The lock file is opened with `create(true)` and no truncation, and is never
    deleted: unlinking it would let one starter lock the old inode while
    another creates a new one.
  - The PID is written to `pid_path` only after the lock is held, as a separate
    file because Windows blocks reads of a locked file. `PidGuard` removes it on
    drop, before releasing the lock.
  - `AlreadyRunning(Option<i32>)` comes only from `TryLockError::WouldBlock`,
    with `None` when the PID file is missing, mid-write or malformed; every
    other failure is `ServerError::Pid`.
  - Tests: 6 barrier-synchronised starters × 200 rounds with exactly one
    owner, live-owner blocking and release, leftover files from a crashed
    owner, unknown PID, and non-contention lock errors. The `windows-tcp` CI
    job runs them (`pid::tests`) against `LockFileEx`. Design agreed on #171; supersedes
    PR #281.
- **SessionStart context resolves the UTC offset per observation (GH-209, PR #274).**
  The handler resolved one local offset at request time and applied it to
  every historical timestamp, a regression from the PORT-009 port: the Node
  hook's `new Date(ts).toLocaleString()` resolves each instant separately.
  The new `inject::format_session_start_with(ctx, offset_of)` calls the
  resolver once per observation, and the handler passes
  `local_offset_seconds`. The published 0.4.1 signature,
  `format_session_start(ctx, offset_seconds: i32)`, stays as a
  `#[deprecated]` wrapper, so the fix ships as a patch release with no semver
  break. Unit tests pin both sides of the 2023-11-05 06:00 UTC
  America/New_York fall-back (1:59:59 AM EDT, then 1:00:00 AM EST) with a
  fixed resolver; no process `TZ` mutation.
- **`kindling search` filters see past the default candidate limit.**
  With `--kind`, `--after` or `--before`, the CLI passed
  `max_candidates: None` intending "the full ranked set", but `None` means the
  orchestrator default of 10, so filters ran over 10 candidates. It now fetches
  up to `FILTER_CANDIDATE_CAP` (10,000, or `--max` if larger), not
  `u32::MAX`: every candidate is hydrated and, via the daemon, sent over the
  socket, so an unbounded fetch would grow with the project's memory. When
  a filtered fetch fills the cap, the text output (or stderr with `--json`)
  notes that only the top matches were filtered. Split out of #306 (GH-188) at
  review, independent of the ranking change.

- **Contributor package-manager tooling now requires pnpm 12.** The exact
  package-manager pin is recorded in `package.json`; dependency overrides and
  build permissions live in `pnpm-workspace.yaml`.

- **Release evidence and publish dry-run no longer report success after failed checks (GH-194).**
  `capture-release-evidence.sh` records each fmt, clippy, test, and pnpm
  command's status so a later success cannot mask an earlier failure, and
  install stderr is kept in the transcript. `publish.sh` dry-run still treats
  a missing crates.io dependency as expected, and fails on any other cargo
  error.
- **`scopeIds` deserializes only from a JSON object (GH-216).**
  serde's derived `Deserialize` for a named struct also accepts a sequence and
  binds elements to fields by position, so every v1 route bound `["x"]` to
  `sessionId` and accepted `[]` as an empty scope. `ScopeIds` now has a
  hand-written `Deserialize` that calls `deserialize_map` and delegates the
  map to a private derived `ScopeIdsFields`, so a sequence fails with
  `invalid type: sequence`. Flattened bodies (`AppendObservationRequest`) keep
  working because the nested value is still a map. Type-level tests cover
  `ScopeIds` and the wire types that embed it; an API test checks each of the
  seven `scopeIds` routes accepts an object and returns a 4xx for `[]` and
  `["s1"]`. Other derived request structs still accept the positional sequence
  form for the whole body; that is left for a separate issue.
  Stored rows are decoded leniently. The retired TS store wrote
  `JSON.stringify(scopeIds)` and its validator allowed arrays, so a TS-era row
  can hold `scope_ids = '["x"]'` with NULL denormalized columns (TS read
  `.sessionId` from the array as `undefined`). `decode_stored_scope_ids` in
  `kindling-store` and `kindling-provider` reads an array-shaped blob as an
  empty scope, matching those columns, instead of failing the query; any
  other malformed blob is still an error.
- **Hook and client project-root override rejects sibling directory prefixes (GH-173).**
  `KINDLING_REPO_ROOT` is normalised and compared as path components, so a cwd
  such as `/work/repo-copy` is no longer treated as inside `/work/repo`.
- **Invalid project-root headers are not spooled as outages (GH-181).**
  Request builder failures, such as an `X-Kindling-Project` value that is not a
  valid HTTP header field, now surface as `ClientError::InvalidRequest` instead
  of `ClientError::Http`. The spool treats these as permanent local errors and
  does not buffer them ahead of later entries.
- **CLI project routing matches the hooks (GH-205).** The embedded
  `resolve_db_path` and the daemon `build_client` hashed
  `std::env::current_dir()`, while hooks hash `hook::project::project_root`
  (`KINDLING_REPO_ROOT` when cwd is inside it, else the Git toplevel, else
  cwd). Both CLI paths now resolve the root through one
  `current_project_root()` helper backed by that resolver; the daemon path sets
  `ClientConfig.project_root` explicitly. `kindling-client`'s
  `ClientConfig::defaults()` keeps its cwd fallback as the SDK default. No
  migration: the hooks already wrote the Git-root hash, so the CLI is
  re-pointed at the existing hook database. End-to-end tests in
  `crates/kindling/tests/project_routing.rs` cover root and nested
  invocations, embedded and over the daemon, and the override precedence.
- **Installer cargo fallback honours a pinned version and the Cargo install path (GH-193).**
  A failed archive download no longer runs unversioned `cargo install
  eddacraft-kindling` and then a bare `kindling` from PATH. The fallback
  passes `--version` when `KINDLING_VERSION` is set, refuses a non-default
  `KINDLING_REPO`, and invokes the binary cargo installed (including a
  nonstandard `CARGO_HOME` or `CARGO_INSTALL_ROOT`).
- **List cursor consistency contract corrected to snapshot-keyset semantics (GH-186).**
  `list_observations` documented its `(ts ASC, id ASC)` keyset cursor as
  complete under concurrent appends. That only holds for a monotonic insertion
  key; `ts` is the event time (caller-supplied or defaulted) and `id` is
  caller-generated, so a row inserted mid-traversal with an older `ts`, or an
  equal `ts` and smaller `id`, sorts before the cursor and is not returned by
  that traversal. The store, service, client, types and `CONTEXT.md` docs now
  state the real contract, and two store tests pin both cases. Even the
  daemon path with `ts` omitted is not complete: `ts` is stamped under the
  per-project service mutex and is non-decreasing (barring a wall-clock
  regression, since `now_ms()` reads `SystemTime` without enforcing
  monotonicity), but at millisecond resolution with a random UUID `id`, so a
  row stamped in the cursor anchor's millisecond with a lower `id` is missed.
  True change-stream completeness would need an insertion-sequence key
  (`rowid` is unstable across `VACUUM` and reuse; a new monotonic column is a
  schema migration) and is deferred until a consumer
  needs it. Stamping `ts` at spool time would turn every post-outage replay
  into a backdated insert, so it is coupled to that key.
- **PocketFlow confidence config drops unused increment options (GH-201).**
  `ConfidenceConfig.successIncrement` and `failureDecrement` described a
  running-tally model, but `calculateConfidence` is rate-based: the overall
  success rate blended with the newest five runs by `recencyWeight`, minus
  0.1 per consecutive failure (capped at 0.3), clamped to the configured
  bounds. The fields were never read, so they are removed rather than wired in;
  the doc comment now states the algorithm and `recencyWeight` has test
  coverage.

## [0.4.1] - 2026-11-10

### Security

- **Bundled SQLite follows rusqlite 0.41 (RUSTSEC-2026-0459).**
  `kindling`, `kindling-store`, and `kindling-provider` depend on `rusqlite`
  0.41 with the `bundled` feature, which builds `libsqlite3-sys` 0.39
  (SQLite 3.54.1). The 0.40 line bundled SQLite before 3.54.0. That SQLite can
  return uninitialized page-cache memory when a process opens a database
  together with a sibling `-wal` file whose page size differs. The workspace
  MSRV is 1.89, which is rusqlite 0.41's minimum.

### Fixed

- **Failed capsule closes and observation attachments roll back (GH-165, GH-204).**
  A close that fails while storing its summary leaves the capsule without that
  summary, and a failed attachment removes an observation inserted for that
  attempt. An observation that already existed stays in place and can be
  retried.
- **A failed capsule import rolls back that capsule (GH-203).**
  When linking observations fails, the import removes the new capsule and its
  links so a repaired bundle can be imported again. Other entities in the same
  import still commit.
- **`validate_db_path` accepts harmless adjacent dots in database paths.**
  Parent-directory rejection now matches `..` as a whole `/` or `\` component
  (`../x`, `a/../b`, `..\\x`, a bare `..`), so names such as `my..db` and
  `archive..old/kindling.db` can be opened.
- **Hook secret masking redacts padded Basic and Bearer credentials in full (GH-169).**
  Base64 padding `=` is no longer treated as a key/value separator, which kept
  the credential and appended `=[REDACTED]`.
- **Daemon socket cleanup no longer deletes a regular file at the socket path (GH-168).**
  Startup removes a leftover Unix socket only, and shutdown unlinks the bound
  socket's inode. A regular file already at that path, or one that replaces
  the socket after bind, is left in place.
- **Hook tool capture and service ingestion sanitize secrets across content, provenance, and scope metadata (GH-170).**
  `format_tool_content` and `extract_tool_use_provenance` now filter tool
  arguments, errors, shell variable assignments, and URL credentials/query
  parameters; `Bash` provenance skips leading variable assignments (and omits
  `command` when only assignments or secrets are present); and
  `append_observation_at` sanitizes `provenance` and `scope_ids` alongside
  `content`.

### Changed

- **Public SQLite errors use rusqlite 0.41.**
  `StoreError::Sqlite`, `ProviderError::Sqlite`, and `CliError::Sqlite` keep
  their names. Matching those variants yields rusqlite 0.41's `Error`.
- **`kindling search` defaults its repo scope to the current git repository
  (C3).** Without `--repo`, search filters on the enclosing git working-tree
  root (`git rev-parse --show-toplevel`), from any subdirectory; outside a git
  repository no repo filter is applied. A new `--all-repos` flag searches every
  repository, and an explicit `--repo` always overrides detection. The `log`
  and `capsule open` verbs default their recorded repo scope to the same root
  so CLI round trips stay consistent. The applied scope is shown in
  the text output and in `provenance.scopeIds` in `--json` output. The demo's
  suggested search now passes `--all-repos`, since demo memory has its own
  sample repo ID.

## [0.4.0] - 2026-10-19

Integration-hardening release. Closes out the post-0.3 downstream-integration
work (KINTEG-006, 007, 010, 011, 012, 013, 014) plus the CodeQL security
triage. This is a **breaking** release for `kindling-server` (the router
constructor gains a TCP secret), for mixed-version TCP deployments (the daemon
now requires a bearer token on the loopback-TCP transport), and it bumps the
SQLite schema contract from v5 to v6. Pre-1.0, a breaking change bumps the
minor, hence 0.4.0.

> **npm publishing discontinued (D-010).** kindling no longer publishes to
> npm. This release ships as GitHub Release assets (the 7 prebuilt binaries
> and the editor extension VSIX), the Homebrew tap, and crates.io. The
> `@eddacraft/kindling`, `@eddacraft/kindling-adapter-opencode` and
> `@eddacraft/kindling-adapter-pocketflow` packages are now `private` source
> packages; their npm `latest` remains the retired 0.1.2 TypeScript engine and
> is being deprecated with a notice pointing at the binary install. The
> `publish.yml` workflow and the per-platform `@eddacraft/kindling-<platform>`
> binary packages (never published) are removed, and the thin client no longer
> looks for a platform package when resolving the binary (`KINDLING_BIN`, then
> `kindling` on `PATH`). This is the first GitHub Release since v0.1.2; the
> 0.2.0 and 0.3.0 crates.io releases were tagged but never published as GitHub
> Releases.

### Breaking

- **Loopback-TCP daemon transport now requires a bearer token (KINTEG-010).**
  The daemon mints a 256-bit per-daemon secret at startup and writes it to an
  owner-only (0600) token file beside the port file. Every request except
  `GET /v1/health` must present `Authorization: Bearer <secret>` or it is
  rejected with 401. `kindling-client` 0.4 reads the sibling token file on the
  TCP path automatically; a 0.3 client talking to a 0.4 daemon over TCP (the
  Windows default) is rejected, so upgrade client and daemon together. The UDS
  path is unchanged and sends no token.
- **`kindling_server::build_router` takes a second argument,**
  `tcp_secret: Option<Arc<str>>`. Pass `None` for UDS-only embedding.
- **Schema contract v5 to v6.** Migration 006 rebuilds the repo and session
  scope indexes as `(scope_id, ts, id)` so keyset list queries no longer sort
  through a temporary B-tree (KINTEG-014). Read-write opens migrate v5
  databases in place on first open; read-only opens of v5 databases still
  work. A v6 database cannot be opened by a 0.3 engine.

### Added

- **Redaction evidence in append responses (KINTEG-006).** `AppendOutcome`
  (service), `AppendObservationResponse` (server) and `AppendResult` (client)
  now carry a `RedactionEvidence { count, classes }` value: the number of
  masked matches and the distinct secret classes matched (for example
  `credentialAssignment`, `bearerToken`), never the matched values. Produced by
  the same masking pass that redacts at the service boundary, reported even on
  a dedup hit, and decoded with a serde default so 0.4 clients tolerate older
  daemons. New shared type `kindling_types::RedactionEvidence` with ts-rs
  bindings; new `mask_secrets_with_evidence` in `kindling-service`.
- **Published hook-payload fixtures for adapter authors (KINTEG-007).**
  `fixtures/hook-payloads/claude-code.json` (repo root) and the vendored copy
  exported from `@eddacraft/kindling` under the `./fixtures` subpath, both
  carrying a pinnable `version: "1.0"` envelope and generated from the internal
  capture cases by `scripts/sync-fixtures.mjs` (`--check` gates drift). The
  export-bundle compatibility guarantee is now written down in
  `docs/data-model.md`.
- **`kindling-bench` workspace crate** (private, `publish = false`): a
  reproducible local benchmark harness covering bundled-daemon startup,
  direct and daemon writes, spooled outage writes and scoped reads, with
  `--isolated-process` resource groups and logical I/O reporting.
- **`kindling_store::validate_db_path`** rejects database paths containing
  `..`, NUL bytes or SQLite URI names before anything is created on disk.

### Changed

- **Outage spooling is independent of backlog depth (KINTEG-013).** A
  single-producer `SpooledClient` caches its live pending count, probes daemon
  health first with bounded backoff after a connectivity failure, and appends
  behind an existing backlog without rescanning it. Ordered replay, stable ids,
  retention trimming and exactly-once-ish application are unchanged.
- Project ids used for per-project database routing are confined to a hashed
  hex path component, and the store no longer opens SQLite with
  `SQLITE_OPEN_URI`.

### Fixed

- **Capsule close is atomic when the summary is missing (KINTEG-011).**
  `close_capsule` now checks that the summary exists before the status update,
  so a failed close leaves the capsule open instead of closed-without-summary.
- **`--via-daemon` with `--db` is rejected instead of silently mis-routing
  (KINTEG-012).** The daemon routes by project root, not database file, so the
  CLI now returns a clear error naming both flags for every daemon-backed verb
  (`log`, `capsule open/close`, `search`, `pin`, `unpin`, `forget`) rather than
  reading or writing a different project's database.
- CodeQL `rust/path-injection` alert #15 (store path validation, above).
- CodeQL `rust/cleartext-logging` alerts #11 to #14 triaged as false positives
  after redaction: a log-injection barrier model ships in
  `.github/codeql/extensions/kindling-rust/`, and the disposition is recorded
  in `SECURITY.md`.
- Dev-toolchain Dependabot alerts cleared by raising `pnpm.overrides` floors
  (no shipped package affected; the thin client has no runtime dependencies).

## [0.3.0] - 2026-06-26

Downstream-integration release. The daemon/client contract anvil consumes gains
an exhaustive read API and a bounded spool, plus a one-dependency runtime facade.
This is a **breaking** release for `kindling-client` (`SpoolConfig` is now
`#[non_exhaustive]`); pre-1.0, a breaking change bumps the minor — hence 0.3.0.

### Breaking

- **`kindling-client::SpoolConfig` is now `#[non_exhaustive]`** and gains
  `max_bytes` / `max_age_ms` fields. Construct it via `SpoolConfig::new(path)`
  plus the `with_max_bytes` / `with_max_age_ms` builders rather than a struct
  literal.
- **`kindling-runtime`'s public config/error/strategy types are
  `#[non_exhaustive]`** (built via their constructors/builders).

### Added

- **Observation list/enumerate read API (KINTEG-003).** New
  `POST /v1/observations/list` and `Client::list_observations` return the _full_
  set of observations matching a `(kind, scope, half-open time-range)` filter,
  deterministically paginated with an opaque keyset cursor over the stable
  `(ts, id)` order — distinct from the ranked, capped `POST /v1/retrieve`. Lets a
  consumer compute exact counts / set-differences over every matching row;
  redacted rows are excluded unless `includeRedacted` is set. No schema change
  (still v5). Unblocks anvil's daemon-backed usage views (KDS-004).
- **Spool retention cap (KINTEG-009).** `SpoolConfig` gains optional
  `max_bytes` / `max_age_ms` caps (default unbounded). When set, `flush()` trims
  the oldest entries (age, then bytes) under its file lock — preserving drain
  order and never dropping an un-drained entry ahead of a kept newer one; shed
  entries are counted in `SpoolStatus::dropped_count`. Lets a downstream replace
  a rolling NDJSON sidecar without a retention regression (KDS-005 prerequisite).
- **`kindling-runtime` facade crate (KINTEG-008).** A single dependency bundling
  attach-or-start daemon wiring and a spooled client, so a Rust consumer can embed
  kindling without the `kindling` CLI on `PATH` or manual client + server glue.
  First crates.io publish.
- **Conversion surface** merged to main: `kindling demo`, `kindling browse`, `@eddacraft/kindling-adapter-vscode`, onboarding docs (`docs/quickstart/`, `docs/integrations.md`, adapter cookbook), Homebrew formula updates (macOS + Linux glibc), and automated homebrew-tap PR on release.

### Removed

- Retired TypeScript implementation package directories (`kindling-core`, `kindling-store-sqlite`, `kindling-store-sqljs`, `kindling-provider-local`, `kindling-server`, `kindling-cli`, `kindling-adapter-claude-code`) and stale `tsconfig.base.json` path entries.

### Fixed

- Claude Code plugin test script: `node --test test/*.test.js` (Node 26 no longer accepts a bare `test/` directory path).
- `kindling browse` HTML viewer: escape `</` in embedded export JSON so observation content cannot break out of the bundle `<script>` block.

## [0.2.0] - 2026-06-22

The Rust cutover. kindling is now Rust-canonical: the engine ships as a Cargo
workspace (`crates/`) publishing to crates.io, and the npm `@eddacraft/kindling`
package is a thin client over the Rust binary. The Rust workspace is versioned
independently; `0.1.0` was the first crates.io publish and `0.2.0` is the first
to carry the opt-in `spool` durable-emit feature — `kindling-client`'s
`SpooledClient` — which unblocks daemon-backed downstream consumers (anvil).

### Added

- **`SpooledClient` durable-emit layer** for `kindling-client`, behind the
  opt-in `spool` feature
  (`kindling-client = { version = "0.2.0", features = ["spool"] }`). Wraps the
  client so an `append_observation` that cannot reach the daemon buffers the
  observation to a local append-only NDJSON spool and replays it — in append
  order, idempotent on a stable observation id assigned before spooling — on the
  next successful append or an explicit `flush()`. The daemon's SQLite store
  stays the sole source of truth; the spool is a transient write buffer, never a
  parallel one. Delivery is **at-least-once** in 0.2.0; daemon-side dedup for
  exactly-once is a tracked follow-up (KINTEG-002). New to crates.io — the
  published `0.1.0` `kindling-client` shipped no `spool` feature. There is no
  standalone `kindling-spool` crate; the module lives in `kindling-client`.
- **Rust engine** published to crates.io: `eddacraft-kindling` (the `kindling`
  CLI binary + Claude Code hooks), `kindling-client` (daemon-backed SDK, the
  default for integrations), `kindling-service` (embedded, in-process),
  `kindling-server` (daemon runtime, HTTP/1 over a Unix domain socket),
  `kindling-store` (SQLite + FTS5 + WAL), `kindling-provider` (deterministic
  FTS5 BM25 + recency retrieval) and `kindling-types` (shared domain types with
  optional `ts-rs` bindings). The binary crate is named `eddacraft-kindling`
  because `kindling` is taken on crates.io by an unrelated project; the
  installed command stays `kindling`.
- **`kindling serve`** daemon with per-project routing (`X-Kindling-Project`),
  auto-spawn on first client use, UDS transport (TCP loopback fallback on
  Windows), PID lock, and idle shutdown (default 30 min). Adds a `--daemonize`
  flag (PORT-016/017).
- **`kindling-client`** re-exports the domain types so it is a standalone SDK.
- **`kindling forget`** verb / `POST /v1/observations/:id/forget` for redaction;
  plugin `/memory` commands now run against the `kindling` binary (PORT-015).
- **Public crate READMEs and metadata** for the crates.io launch, plus
  cargo-publish readiness and install channels (PORT-014); `install.sh`.
- **Self-contained npm install:** `@eddacraft/kindling` now ships the `kindling`
  binary through per-platform `optionalDependencies`
  (`@eddacraft/kindling-<os>-<arch>[-musl]`, one prebuilt binary each with
  `os`/`cpu`/`libc` fields). Your package manager downloads only the matching
  one — no postinstall, works under `--ignore-scripts`. `$KINDLING_BIN` and a
  `kindling` on `PATH` still override the bundled binary. The packages are
  generated and published from the same cross-built artifacts as the GitHub
  Release (`scripts/build-platform-packages.mjs`).
- **Intent-capture health report** (KINTENT-006).

### Changed

- **Crate consolidation (11 → 7):** `filter` folded into `kindling-service`,
  `spool` into `kindling-client` (as an opt-in durable-emit feature), and
  `cli` + `hook` + the umbrella crate into a single `kindling` crate.
- **Adapters** (OpenCode, PocketFlow) and the **Claude Code hooks** were cut over
  to the thin client / `kindling` binary (PORT-015, PORT-019); the npm adapters
  now depend on `@eddacraft/kindling` rather than the TS core.
- **Branding:** lowercase `kindling`, `eddacraft`, and `anvil` in prose.
- **npm packages versioned to 0.2.0** in lockstep — the thin `@eddacraft/kindling`
  client and the `opencode` / `pocketflow` adapters (the only remaining npm
  packages), bumped from the published `0.1.2`.

### Removed

- **Retired the TypeScript implementation packages** — `-core`, `-store-sqlite`,
  `-store-sqljs`, `-provider-local`, `-server`, `-cli`, and
  `-adapter-claude-code` — and removed their source from the workspace (PORT-020).
  The Rust daemon + the thin `@eddacraft/kindling` client own this surface;
  Claude Code support is now the `kindling` binary's built-in hooks. `packages/`
  contains only `@eddacraft/kindling` and the `opencode` / `pocketflow` adapters,
  and `pnpm install` no longer pulls `better-sqlite3` (native), `sql.js`, or
  `fastify`.

### Deprecated

- The retired packages above keep their last-published `0.1.x` npm versions
  (still installable) and are marked **deprecated** on the registry, pointing
  consumers to `@eddacraft/kindling` or the `kindling` binary.

### Security

- **Dev-toolchain CVE sweep.** Cleared all 16 Dependabot alerts (1 critical, 7
  high, 6 moderate, 2 low), every one a development-only dependency — none ship
  in any published package (the thin client has no runtime deps). Bumped
  `vitest` to `^3.2.6` (clears the critical Vitest-UI RCE and pulls patched
  vite/rollup/postcss/picomatch), dropped a vestigial direct `esbuild` devDep,
  and pinned the remaining transitives to patched versions via `pnpm.overrides`
  (esbuild, vite, rollup, postcss, flatted, js-yaml, minimatch, picomatch, yaml,
  brace-expansion). One unrelated `ajv` advisory (via `eslint`, `$data` ReDoS) is
  left as-is: eslint pins `ajv@^6` with no in-range fix, the option isn't used,
  and forcing a major would break linting.

## [0.1.3] - 2026-05-08

### Added

- **CLI**: new `kindling log` and `kindling capsule` write commands, plus an
  install script and a substantially expanded README with cross-platform
  install guides.
- **Claude Code plugin**: `recall` skill for agent memory retrieval, with
  auto-invoke triggers and an explicit `/kindling:recall <query>` command.
- **Cross-language schema contract**: `schema/schema.sql` and
  `schema/version.json` are now the canonical SQLite schema for both the
  TypeScript store and the upcoming Rust store (SCHEMA-001..005).
- **Main package README** with cross-platform install instructions for
  `@eddacraft/kindling`.

### Changed

- **Dependencies**: bumped `fastify` 5.7.4 → 5.8.1 in `kindling-server`.
- **Repository structure**: `packages/kindling-api-server/` renamed to
  `packages/kindling-server/` to match the npm package name. The published
  package name (`@eddacraft/kindling-server`) is unchanged — no consumer
  action required.

### Internal

- Adopted a single-`main` branching model: feature work merges to `main`,
  releases are tagged from `main`, GitHub Releases on `main` trigger
  `publish.yml`. Documented in `docs/guides/`.
- Replaced `prettier` with `oxfmt` for formatting.
- Rebuilt the Claude Code plugin bundle.
- Began the Rust port (Phase 1, foundation): workspace scaffold landed in
  `crates/`. The crates are not published to npm and have no impact on this
  release — see the heads-up above.

## [0.1.2] - 2026-02-16

### Changed

- **Performance**: Denormalized scope ID columns replace `json_extract()` in queries (migration 004)
- **Performance**: FTS scoring moved to SQL with CTE-based queries; BM25 normalization done cross-table in JS
- **Performance**: Cached project root via `KINDLING_REPO_ROOT` env var in Claude Code hooks

### Fixed

- Shell argument injection in Claude Code command wrappers (`$ARGUMENTS` now quoted)
- Readonly export/import handles pre-migration-004 databases gracefully

### Internal

- Command scripts extracted from inline `node -e` blocks to standalone files
- Plugin bundle rebuilt with all optimizations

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
