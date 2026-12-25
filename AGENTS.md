# AGENTS.md

Guidance for AI coding agents (Claude Code, Codex, Cursor, OpenCode, and others) working in this repository. Humans should start with [README.md](README.md#development) and [CONTRIBUTING.md](CONTRIBUTING.md).

## Project Overview

kindling is a local memory and continuity engine for AI-assisted development. It captures observations (tool calls, diffs, commands, errors) from AI workflows, organizes them into capsules (bounded units of meaning), and makes context retrievable with deterministic, explainable results. All data is stored locally using embedded SQLite with FTS5.

**kindling is Rust-canonical.** The engine is a Cargo workspace in `crates/`; the binary is `kindling` (published as the `eddacraft-kindling` crate — the bare `kindling` name is taken on crates.io). The TypeScript `@eddacraft/kindling` package (`packages/kindling`) is a thin HTTP-over-UDS client for that binary. kindling no longer publishes to npm (D-010): it ships as the binary (cargo, Homebrew, install.sh), the crates on crates.io, and GitHub Release assets. The older TypeScript implementation packages were removed; they, and the 0.1.x `@eddacraft/kindling` and adapter versions, live on only as deprecated npm versions.

## Developer docs

- `CONTEXT.md` — domain vocabulary (observation, capsule, pin, scope, project, spool, …). Use these terms.
- `docs/architecture.md` — crate topology, daemon model, v1 API, data flow.
- `docs/development.md` — repo map, generated files + CI drift gates, test suites, invariants, change recipes (new observation kind, schema migration, v1 endpoint, CLI subcommand, hook changes).
- `docs/README.md` — index of all docs (reference vs. guides vs. historical).
- `schema/README.md` — schema contract and migration procedure.

Keep these in sync when you change what they describe (crates, endpoints, CLI verbs, schema version, kinds).

## Commands

```bash
# --- Rust engine (canonical) ---
cargo build
cargo test
cargo fmt --all
cargo clippy --all-targets --all-features -- -D warnings
cargo test -p kindling-types --features ts-rs   # regenerate + check ts-rs bindings
cargo test -p kindling-store -p kindling-server --features test-failpoints   # keyed-append crash suite
cargo test -p kindling-runtime --no-default-features --features restricted --lib --test restricted

# --- TypeScript packages (thin client + adapters; local dev, not published) ---
pnpm install
pnpm run build
pnpm run test
pnpm run type-check
pnpm run lint
```

## Architecture

### Crates (the engine, `crates/`)

```
eddacraft-kindling   → the `kindling` CLI binary + Claude Code hooks (lib + bin)
kindling-client      → daemon-backed Rust SDK (HTTP/1 over UDS; TLS loopback TCP on Windows); default for integrations; opt-in `spool` (durable emit)
kindling-runtime     → facade for Rust downstreams: attach-or-start daemon (in-process) + spooled client, or opt-in restricted local events
kindling-service     → in-process orchestration (embedded, zero-IPC)
kindling-server      → daemon runtime (`kindling serve`); per-project routing
kindling-store       → SQLite persistence (FTS5 + WAL); schema in `schema/`
kindling-provider    → deterministic local retrieval (FTS5 BM25 + recency)
kindling-types       → shared domain types (+ optional ts-rs bindings)
kindling-bench       → private benchmark/resource-profile harness (not published)
```

Dependency flow: `types ← store ← provider`; `service → types,store,provider`; `server → types,store,service`; `client → types`; `runtime → types, client (optional), server (optional)`; the binary → all. Most integrations use `kindling-client` (daemon) or `kindling-service` (embedded). The daemon makes concurrent multi-tool access safe.

### TypeScript packages (`packages/`)

All four are `"private": true` and **not published to npm** (D-010). They live on as source: the thin client is bundled into the editor extension VSIX. The OpenCode adapter is used from a clone of this repository.

```
@eddacraft/kindling                    → thin HTTP-over-UDS client for the Rust daemon (no native deps)
@eddacraft/kindling-adapter-opencode   → OpenCode session integration (over the thin client)
@eddacraft/kindling-adapter-pocketflow → PocketFlow workflow integration (over the thin client)
@eddacraft/kindling-adapter-vscode     → VS Code / Cursor / Windsurf extension, shipped as a VSIX on GitHub Releases
```

The adapters depend only on `@eddacraft/kindling`. Claude Code integration is built into the `kindling` binary (hooks), not a TS package.

### Domain Model

**Observations** are atomic units of captured context:

- `tool_call`, `command`, `file_diff`, `error`, `message`
- `node_start`, `node_output`, `node_error`, `node_end` (workflow events)

**Capsules** are bounded units that group observations:

- Types: `session`, `pocketflow_node`
- Lifecycle: open → close (with optional summary generation)
- Scope: `sessionId`, `repoId`, `agentId`, `userId`, `taskId` (`taskId` is carried for provenance and is not retrieval-filterable)

**Retrieval** is three-tiered:

1. Pins (user-controlled, non-evictable)
2. Current Summary (latest closed-capsule summary in scope)
3. Provider Hits (ranked FTS results)

**Generic events** (`generic-event@1`) are a separate record from observations: an opaque payload a downstream app stores under a schema name and its own key, with a durable, byte-identical receipt. They are never masked (the `GenericEventDetector` rejects secrets instead), never indexed or retrieved, and their forget is logical. Routes: `POST /v1/generic-events`, `/lookup`, `/forget`; Rust only (`kindling-client`, `kindling-runtime`), with no thin-client method. See `CONTEXT.md` and `docs/integrations.md`.

### Key Abstractions

**KindlingService** (`kindling-service` crate) orchestrates the in-process engine:

- `open_capsule()`, `close_capsule()` - lifecycle management
- `append_observation()` - capture events (masks secrets at the service boundary)
- `retrieve()` - deterministic search with provenance
- `pin()`, `unpin()`, `forget()` - priority content + redaction

**Client** (`kindling-client` crate) is the daemon-backed SDK with the same surface over HTTP/1-over-UDS, plus the keyed generic-event methods; it auto-spawns the daemon and re-exports the domain types.

**Store** (`kindling-store` crate): SQLite persistence with FTS5 + WAL. The schema is the cross-language contract in `schema/schema.sql` + `schema/version.json`. Read the schema revision from `MAX(schema_migrations.version)`, not `PRAGMA user_version`, which stays at `minReader` (6) so 0.4 binaries can still open the database.

**PocketFlow integration** (`@eddacraft/kindling-adapter-pocketflow`, in-repo source): `KindlingNode`/`KindlingFlow` extend PocketFlow's Node/Flow, auto-create a `pocketflow_node` capsule per node, and record `node_start`/`node_output`/`node_error`/`node_end` — written through the `@eddacraft/kindling` thin client to the daemon.

### Code Patterns

Domain types live in `crates/kindling-types/src/` (`observation.rs`, `capsule.rs`, `retrieval.rs`, `common.rs`). They serialize as camelCase JSON; the optional `ts-rs` feature emits TypeScript bindings under `crates/kindling-types/bindings/` (CI fails on drift), which the thin TS client consumes.

The TypeScript packages are ESM-only (`"type": "module"`) with `.js` extensions in imports.

## Picking Up Work

Planned work lives in APS specs under `plans/` (see `plans/aps-rules.md` for the format and `plans/project-context.md` for kindling-specific context). Before writing code:

1. **Find authority.** The change needs a work item with status `Ready` in `plans/modules/*.aps.md`, or a GitHub issue. Check that it isn't already claimed: no open PR referencing the work item ID or issue. The work item's status is not a reliable signal, because statuses are only updated in a later bookkeeping pass.
2. **Open an issue first only when needed:**
   - the work is in the "Discuss first" lane of [CONTRIBUTING.md](CONTRIBUTING.md#discuss-first) (schema, public API, ranking, retention/redaction, new adapters, new CLI commands, heavy dependencies). Wait for a maintainer to agree the approach before opening a PR.
   - no Ready work item exists. Propose it in an issue (or add a `Draft` work item) rather than inventing scope.

   Do not create a GitHub issue that only mirrors an existing Ready work item.

3. **Claim with a draft PR.** Branch from `main`, push, and open a **draft** PR against `main` straight away. The draft PR is the claim. Its body must include the work item ID (e.g. `PORT-011`) and/or `Closes #N`. Trivial fixes with neither should say why in a `No APS item:` line.
4. **Finish.** Mark the PR ready for review once checks pass.

**Do not change APS statuses on a feature branch.** Leave `Status:` fields and the "What's Next" list in `plans/` alone, and note discovered work in the PR description instead of adding Draft items. A separate bookkeeping pass, in its own PR, updates statuses and plan files after work merges, so feature PRs don't churn or conflict on the plan files.

A claim is stale if its draft PR has had no activity for 14 days. Ask on the PR before taking the work over.

## Branching Workflow

This repository uses a single permanent branch model with short-lived work
branches.

- `main` is the default branch, integration branch, and stable release branch.
- normal feat, fix, docs, and chore branches are created from `main`.
- hotfix branches are created from `main` or the active `release/*` branch.

Keep `main` as the only permanent worktree. Treat all other worktrees as
disposable and remove them once the branch is merged, replaced, or paused.

Release guidance:

- small releases may tag directly from `main` after release prep lands
- larger releases should use a short-lived `release/*` branch cut from `main`
- tagging `vX.Y.Z` on `main` and creating a GitHub Release triggers
  `.github/workflows/release.yml` (uploads the prebuilt `kindling` binaries and
  the VSIX, and opens the Homebrew tap PR). The Rust crates are published to
  crates.io separately via `scripts/publish.sh`. Nothing is published to npm;
  `scripts/deprecate.sh` deprecates the retired npm packages.

See the detailed guides for the full policy:

- `docs/guides/branching-strategy.md`
- `docs/guides/worktree-policy.md`
- `docs/guides/release-runbook.md`

Never push directly to `main` — always use pull requests.

## Release Documentation

- Record user-visible changes, security outcomes, deprecations, and required
  upgrade actions in [CHANGELOG.md](CHANGELOG.md).
- Record implementation, architecture, performance, security analysis, and
  schema or API details in [ENGINEERING-HISTORY.md](ENGINEERING-HISTORY.md).
  Link to relevant PRs, issues, ADRs, and APS work items where available.
- Add entries under `Unreleased` for changes landing on `main` with the PR or
  already present there. Update both records when the change affects both
  audiences. Routine housekeeping can go undocumented.
- Keep the `Unreleased` and version/date headings aligned across both files.
  Preserve historical dates. Run `python3 scripts/check-release-docs.py` after
  editing either record.
- Follow the [release runbook](docs/guides/release-runbook.md) to promote the
  entries and generate GitHub Release notes from the changelog.

## PocketFlow (Vendored)

The project vendors PocketFlow at `packages/kindling-adapter-pocketflow/vendor/pocketflow/`. Key concepts:

- **Node**: prep → exec → post lifecycle
- **Flow**: orchestrates nodes via action-based transitions
- **Shared Store**: global state accessible by all nodes
- **BatchNode/BatchFlow**: process arrays of items
- Design patterns: Agent, Workflow, RAG, MapReduce

The `.cursorrules` file in the vendor directory contains extensive PocketFlow guidance for agentic coding workflows.
