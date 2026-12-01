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

- `kindling tui` browses local memory with editable search, pins first, and a wrapped, scrollable preview. Panels adapt to terminal width; press Esc or Ctrl-C to quit. Preview scrolling stops at the final page, and unsupported `--json` mode is rejected.
- `generic-event@1` wire types, `Capability.features` and `schemaRevision` fields, and golden digest/detector fixtures (not yet advertised; full endpoints ship in 0.5.0).

### Changed

- **Search treats your query as plain text (#311).** File names, paths, hyphenated words and `prefix:` text now match as typed. Before, `kindling search cache.rs`, `src/provider.rs`, `kindling-server` or `fix: cache` returned nothing, with no error, and `NOT` or `OR` in a sentence were applied as operators. Every word must still match.
  - **Upgrade action:** if you relied on SQLite FTS5 syntax (`auth*`, `OR`, `NOT`, `"exact phrase"`), add `--advanced` to `kindling search`, or set `"queryMode": "advanced"` on `/v1/retrieve` and `RetrieveOptions`. The VS Code extension and the Claude Code `/memory search` command always use plain text; they have no advanced option yet.
  - **Upgrade action (Rust crates):** `RetrieveOptions` and `ProviderSearchOptions` gain an optional `query_mode` field. Code that builds either with a struct literal must add `query_mode: None` (or a `QueryMode`).
  - **Restart a running daemon after upgrading.** An older daemon ignores `queryMode` and keeps the old behaviour until it is restarted on the new binary.
  - A malformed advanced query is now an error (exit code 1, or HTTP 400) instead of an empty result.
- SQLite schema advances additively to revision 8 (`generic_events` and `generic_event_usage` tables in 7; `observation_meta` in 8) while keeping `PRAGMA user_version` at 6 (`minReader`) so 0.4.x binaries remain compatible. Tools checking the exact schema revision should read `MAX(schema_migrations.version)` rather than `PRAGMA user_version`.
- `/v1/health` and `kindling status --json` report `schemaVersion` from `wireVersion` (6) alongside `schemaRevision` (8); Rust and TypeScript clients validate `schemaVersion` against the supported wire range.
- **Broad searches are 2–4× faster (#316).** A search for a common word over a large store reads a narrow per-observation table instead of each full row. On a 220k-observation store, a word in half the rows drops from 219 ms to 104 ms across all repos, and from 158 ms to 46 ms within one repo. Results are unchanged. The first open after upgrading builds the table once: about 1 second and 4% more disk for 220k observations. On a store of several hundred thousand observations, another process opening it during that first open may wait for it, or report that the database is busy; retrying succeeds.
- **Documented which tool results the Claude Code hooks capture.** Bash output is the only tool result stored (known secret patterns masked, capped at about 10,000 characters); other tools keep inputs only. Behaviour is unchanged, and there is no setting: the retired adapter's `captureResults`, `captureUserMessages` and `captureSubagents` switches have no replacement. See the plugin's [Privacy](plugins/kindling-claude-code/README.md#privacy) section for detail (#217).
- **Very broad searches rank only the last 30 days (#316).** When at least 1,000 observations from the last 30 days match a search, results are ranked from those alone. The search for a word in half the rows of a 220k-observation store drops from 102 ms to 41 ms. An older observation can drop out of such a search even if its text matches better; it already scored no recency. Searches with fewer recent matches are ranked exactly as before. See [Recent window](docs/retrieval-contract.md#recent-window).
- **Searches within one session are up to 7× faster (#316).** A session-scoped search reads only the part of the index that holds that session's observations. On a 220k-observation store, a common word within one session drops from 27.5 ms to 4.5 ms. Results are unchanged.
- **The daemon stays responsive during slow searches (#316).** Before, one broad search on a large store made every other request wait, including the hook writes that capture your session. Searches and other reads now run alongside writes. With two broad searches running on a 120k-observation store, a captured event took about 9 ms at p95 instead of about 130 ms. Responses are unchanged.
- The PocketFlow adapter's `ConfidenceConfig` no longer advertises `successIncrement` and `failureDecrement`, which never affected the confidence score. Remove them from any `ConfidenceTracker` configuration.
- The Rust client (`kindling-client`, the Claude Code hooks, and `kindling-runtime` with `external-spawn`) now honours `KINDLING_BIN` when it auto-spawns the daemon, matching the TypeScript client. An empty value is treated as unset; otherwise `kindling` on `PATH` is used as before.

### Deprecated

- `kindling_server::inject::format_session_start` is deprecated in favour of
  `format_session_start_with`, which takes a per-timestamp offset resolver.
  The old function still compiles and behaves as before.

### Security

- Updated the Vite test dependency to 8.3.8 to address five development-tooling
  advisories. Vite is used by Vitest during development (#278).

- Resolved Dependabot alerts in development tooling (`minimatch`, `@azure/msal-node`). None of these ship in kindling, its crates or the VSIX.

### Fixed

- **Claude Code observations are now attached to their session capsule (#333).** Tool calls, failed tool calls, prompts and subagent results captured by the hooks were stored but never linked to the session capsule, so a session capsule was always empty, in `kindling export` and anywhere else that works per capsule. Each captured observation is now attached to its session's open capsule. If no capsule is open for the session (a session that started before you upgraded, an event after the session ended, or a payload without a session id), the observation is stored unattached, as before. Observations captured before this release stay unattached.
- **A Claude Code session capsule now stays open for the whole session (#334).** Claude Code fires `Stop` after every response, and kindling closed the session capsule on it, so the capsule covered only the first response and a resumed session was split into several capsules. The capsule now closes on `SessionEnd`, when the session actually ends, through the new `kindling hook session-end`. `kindling hook stop` no longer changes the capsule, and the plugin no longer registers `Stop`.
  - **Upgrade action:** update the Claude Code plugin together with the binary. With the new binary and an older plugin, session capsules are never closed; with the new plugin and an older binary, `SessionEnd` logs an unknown hook type and the capsule closes after the first response as before.
  - Claude Code doesn't fire `SessionEnd` after a crash or a killed process, and `kindling hook session-end` doesn't start a daemon that has stopped (SessionEnd allows only about 1.5 s), so such sessions leave their capsule open. Nothing recovers those capsules yet; #358 tracks it. Capsules already closed early by the old behaviour are left as they are.
- **A Claude Code hook payload with a missing, empty or blank `session_id` no longer leaves a session capsule open forever (#335).** `kindling hook session-start` used to open a capsule under a generated id (or the blank id) that no later hook could find. Without a usable session id it now opens no capsule (context is still injected), and `kindling hook stop` closes nothing. Surrounding whitespace in a session id is ignored when finding the session's capsule. Claude Code always sends `session_id`, so this affects scripts, tests and other tools that call `kindling hook`. Capsules already left open this way are not closed automatically.
- **VS Code "Kindling: Search Memory" now searches the whole workspace (#312).** Before, it only found observations from the current VS Code window since it last started. It missed earlier editor sessions and everything the CLI, Claude Code hooks or OpenCode captured in the same repo. It now searches the workspace's repo across all sessions, the same as `kindling search`.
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
