# Engine Hardening

| ID     | Owner  | Status   |
| ------ | ------ | -------- |
| HARDEN | @aneki | Complete |

**Last reviewed:** 2026-12-16. All six items merged on `main`; the module stays
in the live index until a release includes them (see the index).

## Purpose

Close correctness, robustness and test-coverage gaps in the shipped Rust engine
that GitHub issues labelled `readiness:needs-design` raised. Each item records a
chosen design, the rejected alternatives and the evidence that the defect still
applies on `main` (`54b85c9`, 2026-12-15).

Items that only touch tests, packaging or internal behaviour are `Ready`. Items
that narrow public input, change a security boundary or pick a limit that users
can hit stay `Draft` until the maintainer records the decision named in the
item.

## In Scope

- Client transport limits and timeout coverage (`kindling-client`).
- Daemon socket setup and v1 request-body validation (`kindling-server`).
- Self-contained packaged tests (`kindling-service`).
- Hook-path coverage for embedded CLI writes (`eddacraft-kindling`).

## Out of Scope

- New endpoints, CLI commands, observation kinds or schema revisions.
- Retrieval ranking, retention or redaction behaviour (see module 13).
- Generic-event feature entries (see module 14).

## Interfaces

**Depends on:** the shipped v0.5.0 crates; no other active module.

**Exposes:** no new public API. HARDEN-001 and HARDEN-006 change observable
behaviour for inputs that are out of contract today; their items say so.

## Ready Checklist

- [x] Each item cites the issue and the current source it touches
- [x] Test-only and internal items are Ready
- [x] Maintainer decisions recorded for HARDEN-001, HARDEN-002 and HARDEN-006

## Work Items

### HARDEN-001: Bound the Rust client's response buffering

- **Issue:** [#512](https://github.com/eddacraft/kindling/issues/512)
- **Status:** Complete. Evidence: PR #673, merge `79e3d48`.
- **Still applies:** `crates/kindling-client/src/transport.rs:376-381` collects
  the whole response body with `.collect()` and no byte cap. `send_http`
  (`transport.rs:291-314`) bounds time only.
- **Intent:** A daemon response that is larger than any supported response
  fails with a bounded, explained client error instead of allocating without
  limit.
- **Proposed design:** Collect response bodies through a byte-limited body
  (`http-body-util`'s `Limited`, already a dependency) with an internal
  constant cap. Check `Content-Length` first so an oversized declared body
  fails before reading. Report an overflow as the existing
  `ClientError::Http("response body exceeds N bytes")`. `ClientError` is not
  `#[non_exhaustive]`, so a new variant would be a breaking public API change.
  The spool already treats `Http` as a connectivity failure, so an oversized
  response is retried, not dropped.
- **Rejected alternatives:**
  - A new `ClientError::ResponseTooLarge` variant: breaks exhaustive matches
    in downstream crates.
  - Server-side response caps (byte-bounded list pages, a `maxCandidates`
    ceiling): changes v1 behaviour that clients see; larger than the bug.
- **Decision needed (maintainer):** the cap value, and whether it is a public
  knob. The daemon does not bound response size today: a list page holds up to
  1000 observations (`kindling-service/src/service.rs:388-389`), API appends
  accept up to axum's 2 MiB default body, and `maxCandidates` has no ceiling.
  Any cap can therefore refuse a response the daemon can legitimately produce.
  - A. Internal constant of 64 MiB, `ClientError::Http` on overflow, no
    public API (recommended; hook-filtered content is 10,000 characters, so
    real pages are far below it).
  - B. A plus an additive builder method `Client::with_max_response_bytes`.
  - C. Bound responses at the daemon and derive the client cap from them.
- **Expected Outcome:** A test daemon that streams a body past the cap, and one
  that declares an oversized `Content-Length`, both produce `ClientError::Http`
  naming the limit without buffering past it. Every existing client and spool
  test passes unchanged.
- **Validation:** `cargo test -p kindling-client`;
  `cargo clippy -p kindling-client --all-targets -- -D warnings`
- **Files:** `crates/kindling-client/src/transport.rs`,
  `crates/kindling-client/tests/`
- **Confidence:** high

### HARDEN-002: Preserve permissions on caller-supplied socket directories

- **Issue:** [#515](https://github.com/eddacraft/kindling/issues/515)
- **Status:** Complete. Evidence: PR #679, merge `ae964ac`.
- **Still applies:** `crates/kindling-server/src/lib.rs:649-658` runs
  `create_dir_all(parent)` and then always sets the parent to `0700`, even when
  `--socket` names an existing directory the caller owns. For a directory such
  as `/tmp` the chmod fails and the daemon cannot start; for a directory the
  user owns, the daemon silently narrows it.
- **Intent:** The socket stays private to its user without the daemon
  changing the permissions of a directory it did not create.
- **Proposed design:**
  - Directories kindling owns keep the current rule: the kindling home (the
    default socket parent) and any directory the daemon creates are `0700`.
    Create missing directories with mode `0700` rather than chmod afterwards.
  - An existing caller-supplied parent keeps its mode. To close the window in
    which the socket carries the process umask before the `0600` chmod, bind
    inside a fresh `0700` subdirectory of that parent, chmod the socket to
    `0600`, then `rename` it into place (same filesystem, so atomic), and
    remove the subdirectory. Socket ownership tracking records the final path.
  - `SECURITY.md` "Same-user access" states the rule for caller-supplied
    directories.
- **Rejected alternatives:**
  - Temporarily tightening the process umask around `bind`: umask is
    process-wide, and `kindling-runtime` can run the server inside a host
    application, so it would race the host's own file creation.
  - Refusing to start when the parent is group- or world-accessible: breaks
    `--socket /tmp/...` and gives the user no safe option.
- **Decision needed (maintainer):** socket permissions are a maintainer-led
  security boundary in CONTRIBUTING.md.
  - A. Preserve caller directories and close the window with bind-then-rename
    (recommended).
  - B. Preserve caller directories and accept the umask window, logging a
    warning when the parent is not private.
  - C. Keep the chmod but only when the current user owns the directory.
- **Expected Outcome:** Starting the daemon with `--socket` in an existing
  `0755` (or sticky `1777`) directory leaves that directory's mode unchanged,
  the socket is `0600`, and no other user can connect at any point during
  startup. The default home path is still `0700`.
- **Validation:** `cargo test -p kindling-server --test socket_cleanup`;
  `cargo test -p kindling-server`
- **Files:** `crates/kindling-server/src/lib.rs`,
  `crates/kindling-server/tests/socket_cleanup.rs`, `SECURITY.md`
- **Confidence:** medium

### HARDEN-003: Cover a stalled request-body upload in client timeout tests

- **Issue:** [#425](https://github.com/eddacraft/kindling/issues/425)
- **Status:** Complete. Evidence: PR #681, merge `fab6311`.
- **Still applies:**
  `crates/kindling-client/tests/request_timeout.rs:135-140` sends a small
  `append_observation` body to a listener that never reads. The body fits in
  the socket buffer, so the test proves only that the response wait times out.
- **Intent:** The request deadline is proven to cut off an upload that stalls
  because the daemon stops reading.
- **Proposed design:** Add UDS and TCP tests in `request_timeout.rs` whose
  listener accepts, reads a fixed small prefix, and then stops reading. The
  request body is several MiB, larger than any default socket buffer. Assert
  the timeout window already used by `assert_times_out`, and assert the
  listener received fewer bytes than the body, so the stall happened during
  upload. Test-only.
- **Rejected alternatives:** shrinking `SO_SNDBUF`/`SO_RCVBUF` on the sockets:
  platform-specific minimums make it flaky, and it tests the kernel more than
  the client.
- **Expected Outcome:** The new tests fail if the request timeout stops
  covering the body-write phase and pass on `main`.
- **Validation:** `cargo test -p kindling-client --test request_timeout`
- **Files:** `crates/kindling-client/tests/request_timeout.rs`
- **Confidence:** high

### HARDEN-004: Make packaged kindling-service tests self-contained

- **Issue:** [#400](https://github.com/eddacraft/kindling/issues/400)
- **Status:** Complete. Evidence: PR #680, merge `cb25b28` (delivered by another session).
- **Still applies:**
  `crates/kindling-service/tests/generic_event_contract.rs:21-28` walks two
  levels up from `CARGO_MANIFEST_DIR` to read
  `schema/fixtures/generic-event-{digest,detector}-v1.json` (lines 75, 176)
  and the design spec under `plans/specs/` (line 184). None of these files is in
  the packaged crate, so the test fails when it runs from the published
  `.crate`.
- **Intent:** Every test shipped in the `kindling-service` crate runs from the
  packaged crate alone.
- **Proposed design:**
  - Vendor the two fixture files into `crates/kindling-service/tests/fixtures/`
    through `scripts/sync-vendored-schema.sh`. The existing
    `vendored-schema` CI drift gate then fails when a copy differs from
    `schema/fixtures/`. The contract test reads the crate-local copies.
  - Move the spec-block parity check (fixture rules equal the design spec's
    detector block) into its own test file and list that file in the crate's
    `exclude`. It keeps running in the workspace; cargo drops the target from
    the package because its source is not included.
- **Rejected alternatives:**
  - `include_str!` of the workspace paths: still reaches outside the crate,
    and `cargo package` rejects it.
  - Skipping the tests when the files are missing: hides a broken fixture.
- **Expected Outcome:** `cargo package -p kindling-service --list` includes
  both fixtures and omits the spec-parity test. The contract and parity tests
  pass in the workspace, and the drift gate catches an edited canonical
  fixture.
- **Validation:** `scripts/sync-vendored-schema.sh && git diff --exit-code`;
  `cargo package -p kindling-service --list --allow-dirty | grep tests/fixtures/generic-event-`;
  `cargo test -p kindling-service --test generic_event_contract`
- **Files:** `crates/kindling-service/Cargo.toml`,
  `crates/kindling-service/tests/`, `scripts/sync-vendored-schema.sh`
- **Non-scope:** `eddacraft-kindling`'s repository-level tests
  (`homebrew_formula.rs`, `install_script.rs`, `publish_readiness.rs`,
  `release_scripts.rs`, `integration_matrix.rs`) also read workspace files. Note
  them in the PR as discovered work; do not change them here.
- **Confidence:** high

### HARDEN-005: Exercise embedded pin writes through the SessionStart hook

- **Issue:** [#397](https://github.com/eddacraft/kindling/issues/397)
- **Status:** Complete. Evidence: PR #683, merge `edc1047`.
- **Still applies:**
  `crates/kindling/tests/pin_scope.rs:289-393`
  (`embedded_pin_with_explicit_db_is_scoped_to_the_project`) checks embedded
  `--db` pins through `KindlingService::session_start_context` directly. Every
  test that runs `kindling hook session-start` (lines 257, 424, 724, 787) writes
  through the daemon.
- **Intent:** A pin written by the embedded CLI into a project database, as the
  plugin's `/kindling:memory-pin` does, is proven to reach that project's
  SessionStart injection through the real hook.
- **Proposed design:** Add a `pin_scope.rs` test that writes the observation
  and pin with the embedded CLI and `--db` set to alpha's routed database
  (`kindling_store::project_db_path`). It then runs the real SessionStart hook
  (`kindling hook session-start`) in alpha and in beta against a running
  daemon. A second
  case opens alpha in the daemon before the embedded write, so the test covers
  a write made by another process while the daemon holds the database. Assert
  alpha injects the pin and beta does not. Test-only.
- **Rejected alternatives:** testing only through
  `KindlingService::session_start_context`: that is today's gap.
- **Expected Outcome:** Both cases pass, and fail if an embedded write lands in
  a database the hook does not read or if the daemon serves a stale view.
- **Validation:** `cargo test -p eddacraft-kindling --test pin_scope`
- **Files:** `crates/kindling/tests/pin_scope.rs`
- **Confidence:** high

### HARDEN-006: Reject array-shaped v1 request bodies

- **Issue:** [#301](https://github.com/eddacraft/kindling/issues/301)
- **Status:** Complete. Evidence: PR #674, merge `5903dc1`.
- **Still applies:** every body-taking handler in
  `crates/kindling-server/src/handlers.rs` (lines 167, 181, 235, 253, 266, 277,
  338, 373) uses `axum::Json<T>` over a derived struct. serde binds a JSON
  array to struct fields by position, so `POST /v1/retrieve` accepts
  `["needle", {"sessionId":"s1"}]`. The generic-event routes decode with
  `Json::<T>::from_bytes` (`generic_events.rs:206-209`) and share the defect.
- **Intent:** Every v1 request body is a JSON object, and field order is not
  part of the wire format.
- **Proposed design:** the design in the
  [issue comment of 2026-11-22](https://github.com/eddacraft/kindling/issues/301#issuecomment-7087657050):
  - A `JsonObject<T>` extractor in `kindling-server` replaces `Json<T>` for
    request bodies, with the same `OptionalFromRequest` behaviour for the
    optional-body routes. It keeps the content-type check, rejects a body
    whose first non-whitespace byte is `[` with 422
    `expected a JSON object body`, then defers to `Json::<T>::from_bytes`.
  - The generic-event decoder applies the same check and answers with its
    existing `400 invalid_envelope {field: "envelope"}`, so the
    `generic-event@1` error contract is unchanged.
  - A table-driven test in `tests/api.rs` sends `[]` and a positional array
    to every body route and checks that the object form still succeeds. A
    guard test fails when `handlers.rs` uses `Json<` as an extractor or the
    table and extractor counts differ.
  - `docs/architecture.md` states that bodies are objects; CHANGELOG `Fixed`
    and ENGINEERING-HISTORY entries.
- **Rejected alternatives:**
  - Map-only `Deserialize` on each `kindling-types` request type: protects
    direct Rust deserialisation too, but needs a hand-written impl per type for
    a case no known caller has.
  - Accept and document positional bodies: makes struct field order a wire
    contract.
- **Decision needed (maintainer):** this narrows accepted input on the public
  daemon API ("Discuss first").
  - A. Server-side extractor, 422 for ordinary routes, existing 400
    `invalid_envelope` for generic-event routes, source-scan guard
    (recommended).
  - B. As A, but 400 for every wrong-shape body.
  - C. As A, plus map-only `Deserialize` in `kindling-types`.
- **Expected Outcome:** Every v1 route with a body rejects an array body
  before any side effect and still accepts the object form. The guard test
  fails on a new route that skips the table. No first-party client changes.
- **Validation:** `cargo test -p kindling-server --test api`;
  `cargo test -p kindling-server --test generic_events`;
  `python3 scripts/check-release-docs.py`
- **Files:** `crates/kindling-server/src/handlers.rs`,
  `crates/kindling-server/src/generic_events.rs`,
  `crates/kindling-server/tests/api.rs`, `docs/architecture.md`,
  `CHANGELOG.md`, `ENGINEERING-HISTORY.md`
- **Confidence:** high
