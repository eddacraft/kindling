# Development Guide

How to work on the kindling engine. It covers where code lives, which generated
files and drift gates exist, and step-by-step recipes for the changes people
make most often.

Before you start:

- [CONTEXT.md](../CONTEXT.md) defines the domain vocabulary. Use its terms.
- [architecture.md](architecture.md) explains the crate topology and data flow.
- [CONTRIBUTING.md](../CONTRIBUTING.md) explains what we accept, the PR process,
  and commit style.

## Toolchain

- Rust: the version is pinned by `rust-toolchain.toml`, with an MSRV of 1.89 in
  `Cargo.toml`.
- Node.js 24 or later and pnpm: only needed for `packages/` (the thin client and
  adapters), `plugins/kindling-claude-code`, the binding copy step, and the
  Markdown/TS formatter (`oxfmt`).

```bash
cargo build && cargo test                       # engine
pnpm install && pnpm build && pnpm test         # TS packages (optional)
```

## Repository map

| Path                              | What it is                                                                                           |
| --------------------------------- | ---------------------------------------------------------------------------------------------------- |
| `crates/`                         | The engine, as a Rust workspace. See [architecture.md § Crates](architecture.md#crates).             |
| `schema/`                         | The canonical SQLite schema contract (`schema.sql`, `version.json`).                                 |
| `crates/kindling-types/bindings/` | Generated ts-rs TypeScript bindings. Committed and drift-checked.                                    |
| `crates/kindling-store/schema/`   | Vendored copy of `schema/`. Committed and drift-checked.                                             |
| `packages/kindling/`              | Thin TS HTTP-over-UDS client. `src/generated/` is a copy of the bindings.                            |
| `packages/kindling-adapter-*`     | OpenCode, PocketFlow, and VS Code adapters (private, not on npm).                                    |
| `plugins/kindling-claude-code/`   | Claude Code plugin: `hooks.json` (`kindling hook <type>`), plus `/kindling:memory-*` commands.       |
| `examples/`                       | Minimal adapter example.                                                                             |
| `fixtures/`                       | Published Claude Code, OpenCode and PocketFlow adapter fixture families, plus test/example data.     |
| `packaging/`, `install.sh`        | Homebrew tap and install script.                                                                     |
| `scripts/`                        | Release, publish, schema sync, and npm deprecation scripts.                                          |
| `docs/`                           | Developer and user docs. See [docs/README.md](README.md); historical research under `docs/archive/`. |
| `plans/`                          | APS index, active modules, current specs and planning history under `plans/archive/`.                |

## Generated files and drift gates

CI fails if any of these are stale. Regenerate them and commit the result in the
same PR.

| If you changed…                              | Run                                                                                                                                                                                            | CI job                                 |
| -------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------- |
| A type in `kindling-types` that derives `TS` | `cargo test -p kindling-types --features ts-rs`, then `node packages/kindling/scripts/sync-types.mjs`                                                                                          | `ts-bindings`, `ts-generated-copy`     |
| `schema/schema.sql` or `schema/version.json` | `scripts/sync-vendored-schema.sh`, then the binding steps above (the thin client copies the schema too)                                                                                        | `vendored-schema`, `ts-generated-copy` |
| Any Rust code                                | `cargo fmt --all` and `cargo clippy --all-targets --all-features -- -D warnings`                                                                                                               | `fmt`, `clippy`                        |
| TS, JS, JSON, YAML, TOML or Markdown         | `pnpm run format` (oxfmt; CI runs `pnpm run format:check`) and `pnpm run lint` (oxlint on the whole repo, `scripts/` included)                                                                 | `ci.yml / check`                       |
| A Markdown link, heading or linked file      | `python3 scripts/check-md-links.py` (`vendor/` and the APS templates are excluded)                                                                                                             | `docs-links.yml / check`               |
| Adapter fixture source cases                 | `node packages/kindling/scripts/sync-fixtures.mjs`, then the adapter and consumer fixture tests                                                                                                | `ci.yml / test`                        |
| `schema/fixtures/generic-event-*-v1.json`    | Nothing: these are frozen `generic-event@1` contracts. Changing one needs `@2` (see invariant 5). `scripts/sync-vendored-schema.sh` copies them into `crates/kindling-service/tests/fixtures/` | `vendored-schema`, `test`              |

Whole-repo formatting commits are listed in `.git-blame-ignore-revs`. Run
`git config blame.ignoreRevsFile .git-blame-ignore-revs` once per clone so
`git blame` skips them.

The `windows-tcp` job runs on a native Windows runner. It runs the loopback-TCP
transport, the demo recipe quoting, the daemon ownership lock (`LockFileEx`) and
the export/browse output-path guard (hard-link file identity). If you touch
`kindling-server` or `kindling-client` transport code, make sure your change also
works on the non-UDS path. If you touch platform-specific file handling, add its
tests to that job.

Run `cargo test -p kindling-runtime --no-default-features --features restricted --lib --test restricted`
for the opt-in embedded profile. The Rust workflow exercises peer credentials
on Linux and macOS and owner-only named pipes on Windows. The integration
tests start a second process to check attachment and ownership.

## Tests

Each crate keeps its unit tests inline and its integration tests in
`crates/<crate>/tests/`. These test suites are worth knowing:

| Suite                                                                           | Guards                                                                                            |
| ------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| `kindling-store/tests/golden_file.rs`                                           | Fresh-database DDL matches the schema contract.                                                   |
| `kindling-provider/tests/ts_parity.rs`                                          | Ranking matches frozen golden fixtures from the retired TS provider.                              |
| `kindling-service/tests/filter_node_fixtures.rs`                                | Secret masking and truncation match the Node hook filter byte for byte.                           |
| `kindling-service/tests/generic_event_contract.rs`                              | Digest vectors and detector rules match the crate's copies of the frozen fixtures.                |
| `kindling-service/tests/generic_event_spec_parity.rs`                           | Detector fixture matches the design spec, and the copies match `schema/fixtures/` (not packaged). |
| `kindling-types/tests/ts_export.rs`, `registry.rs`                              | Bindings export and the kind registry stays consistent with `ObservationKind::ALL`.               |
| `kindling-server/tests/api.rs`                                                  | The v1 HTTP API over a real socket.                                                               |
| `kindling-client/tests/spool.rs`, `tcp.rs`                                      | Spool delivery and retention, and the TCP and bearer path.                                        |
| `kindling-server/tests/failpoints.rs` (`--features test-failpoints`)            | Keyed append receipt, replay and recovery across a daemon crash at a failpoint.                   |
| `kindling-client/tests/crash_loop.rs` (ignored; nightly)                        | Every receipt survives random SIGKILLs of a release `kindling serve`.                             |
| `kindling/tests/parity.rs`, `capture_mapping.rs`                                | Hook capture mapping and injection Markdown match the original Node hooks.                        |
| `kindling/tests/e2e.rs`, `daemon.rs`, `integration_matrix.rs`                   | The binary end to end against a spawned daemon.                                                   |
| `kindling/tests/install_script.rs`, `homebrew_formula.rs`, `release_scripts.rs` | Packaging and release scripts.                                                                    |

The crash suite runs as `cargo test -p kindling-store -p kindling-server
--features test-failpoints` (the `failpoints` workflow, on Linux, macOS and
Windows). The crash loop needs a built binary:
`KINDLING_BIN=target/release/kindling cargo test --release -p kindling-client
--test crash_loop -- --ignored`, with `KINDLING_CRASH_ITERATIONS` and
`KINDLING_CRASH_SEED` to size or replay a run. Both prove behaviour across a
process crash, not power-loss durability.

Performance work needs before-and-after numbers from `kindling-bench`. See its
[README](../crates/kindling-bench/README.md).

## Invariants to preserve

Reviewers check these. Breaking one needs an issue and a decision first.

1. **Determinism.** Retrieval and list ordering must not depend on hash-map
   iteration, wall-clock time (use `retrieve_at` or explicit timestamps), or
   insertion races. Break ties on stable keys (`id`).
2. **Masking is server-side.** Secret filtering happens in `kindling-service` on
   append. Never move it into a client or adapter, and never add an append path
   that skips the service. Generic events are the exception to masking: the
   service screens them with `GenericEventDetector` and rejects a match
   (`secret_detected`) rather than storing it altered. The detector runs in the
   service too, never in a client.
3. **The daemon is the only writer in multi-tool setups.** New integrations
   should use `kindling-client` or `kindling-runtime`, not open the database
   directly.
4. **Mechanism, not policy.** No server-side aggregation, scoring policy,
   promotion, or token budgeting. Expose data and let downstreams decide.
5. **Wire compatibility.** The v1 API is camelCase JSON. Adding optional fields
   is fine. Renaming or removing fields, or changing semantics, is a breaking
   change. A capability feature (`Capability.features`, such as
   `generic-event@1`) is frozen once it ships: changing its digest framing,
   payload encoding, limits downwards, charsets, conflict semantics, states or
   status codes needs a new feature version (`@2`). New optional fields, new
   `limits` keys and new feature entries are additive.
6. **`unsafe_code = "forbid"`** applies to the whole workspace.

## Recipes

### Add an observation kind

An observation kind is part of the schema contract and the public wire format.
Open an issue first.

1. `crates/kindling-types/src/observation.rs`: add the variant, add it to
   `ObservationKind::ALL`, and add its required provenance fields in
   `capability.rs` (the kind registry).
2. `schema/schema.sql`: extend the `kind IN (…)` `CHECK` list. Changing a `CHECK`
   constraint is a breaking schema change: follow
   [schema/README.md](../schema/README.md#how-to-add-a-migration), including a
   migration (SQLite cannot alter a `CHECK` in place).
3. Regenerate the bindings and the thin-client copy (see the drift-gate table).
4. Update [data-model.md](data-model.md), [architecture.md](architecture.md#domain-model),
   [CONTEXT.md](../CONTEXT.md), and `AGENTS.md`.

### Change the schema

Follow [schema/README.md § How to add a migration](../schema/README.md#how-to-add-a-migration).
An additive migration raises the revision (`version` in `schema/version.json`)
and leaves `minReader` and `PRAGMA user_version` alone, so older binaries can
still open the database. Only a change an older binary cannot read raises
`minReader`. Then update the revision in `architecture.md`, `data-model.md` and
`CONTEXT.md`.

### Add or change a v1 endpoint

1. Request and response types: put shared domain shapes in `kindling-types`, and
   server-only DTOs in `kindling-server/src/dto.rs`.
2. Logic goes in `kindling-service` (or `kindling-provider` for ranking), never in
   the handler.
3. `kindling-server/src/handlers.rs` holds the handler, and `build_router` in
   `lib.rs` holds the route. Data routes must require `X-Kindling-Project`.
4. Add a client method in `kindling-client/src/lib.rs`, and the mirror method in
   `packages/kindling/src/client.ts`. A route meant only for Rust integrations
   (the `generic-event@1` routes, for example) has no TS mirror: its types still
   derive `TS` so the bindings stay complete, but the thin client gets no method.
5. Add a test in `kindling-server/tests/api.rs` and a client test.
6. Update the endpoint table in [architecture.md](architecture.md#kindling-server)
   and the thin-client README.

### Add a CLI subcommand

1. `crates/kindling/src/cli.rs`: add the `Command` variant and its args struct.
   Include `CommonOpts` if it reads the database, so it gets `--db` and `--json`.
2. `crates/kindling/src/commands/<name>.rs`: implement it and register it in
   `commands/mod.rs`. Dispatch happens in `lib.rs`.
3. Give it human output and `--json` output through `output.rs`.
4. Add a test in `crates/kindling/tests/cli.rs`.
5. Update the subcommand list in [architecture.md](architecture.md#eddacraft-kindling-binary)
   and `crates/kindling/README.md`.

The terminal UI uses `eddacraft-tui`, the canonical TUI library for eddacraft
products. Reuse its widgets, theme, keyboard handling and lifecycle guard when
adding terminal surfaces; keep direct ratatui/crossterm dependencies aligned
with the shared library. Browser interaction and rendering tests run without a
terminal in `commands::tui::tests`.

### Change hook behaviour

The Rust hooks (`crates/kindling/src/hook/`) replaced Node hooks and must stay
byte-compatible with them:

- Capture mapping (`mapping.rs`, `filter.rs`) is covered by `capture_mapping.rs`.
- Injection Markdown (`kindling-server/src/inject.rs`) is covered by `parity.rs`.
  The date format deliberately reproduces Node's en-US `toLocaleString`.
- Project-root resolution decides which database a hook writes to. The rule is
  `kindling_client::resolve_project_root` (`crates/kindling-client/src/project.rs`);
  `hook/project.rs` wraps it, and the plugin's `scripts/lib/kindling.js` mirrors
  it. A change here can silently split a user's memory across two databases.
  The shared vectors in `crates/kindling-client/tests/fixtures/project-root-vectors.json`
  are tested from both the Rust and the plugin side; `project_routing.rs` pins
  the git and `KINDLING_REPO_ROOT` hashes.
- Capture hooks append through the hook spool (`hook/capture_spool.rs`, #346).
  Keep the capture hook inside Claude Code's 5 s hook timeout: its network and
  lock work is bounded by one deadline, `CAPTURE_DEADLINE` (4.5 s from hook
  start), passed to `SpooledClient::append_observation_with_deadline`. Don't
  add a wait or request that ignores it. The drain's spool file I/O is not
  bounded, so a hook with a backlog of several MB on a loaded host can be
  killed and lose its own event; don't add more unbounded work to that path. The deadline tests are in
  `crates/kindling-client/tests/spool_process_lock.rs` and in `e2e.rs`
  (`capture_hook_meets_its_deadline_when_health_stalls_with_a_backlog`).
  The spool masks entries with the service's `sanitize_observation_with_evidence`;
  its tests check that a second (daemon) pass never reveals anything the first
  hid. The outage, replay and healthy-path tests are in `e2e.rs` under
  "Hook spool". Run them with a temp `HOME`, so no spool lands in your own.

If you change the output on purpose, update the fixtures in the same PR and say
so in the PR description.

### Release

See [guides/release-runbook.md](guides/release-runbook.md). Nothing publishes to
npm. The read-only release evidence preflight is `scripts/release.mjs` (run
`node scripts/release.mjs --help`). It is dependency-free Node ESM and requires
Node >=24 (`package.json` engines and `.nvmrc`); it does not invoke Python. Its
synthetic fixture suite runs with `node:test`:

```sh
node --test scripts/test_release.mjs
```

`scripts/publish.sh` first runs `scripts/check-yanked.mjs` (GH-584), which
fails if `Cargo.lock` pins a yanked crates.io version. It is dependency-free
Node with the same Node >=24 requirement and needs network access to
`index.crates.io`. Its tests use a local fixture index and no network:

```sh
node --test scripts/test_check_yanked.mjs
```

The unrelated release-document and APFS benchmark checks remain Python and run
separately:

```sh
python3 -m unittest discover -s scripts -p 'test_*.py' -v
```

The release-process tests cover `scripts/publish.sh` with process mocks in the
Node suite and `crates/kindling/tests/release_scripts.rs`; CI runs them with:

```sh
cargo test -p eddacraft-kindling --test release_scripts
```
