# Quickstart without Claude Code

Use kindling as a standalone local memory engine. No Claude Code hooks, no IDE
plugin, and no Rust toolchain required for the basic path.

kindling captures what happened in your project (commands, errors, decisions,
summaries) and retrieves it later with deterministic, explainable results.
Everything stays on your machine in SQLite.

## Install

Download the prebuilt `kindling` binary with the one-line installer:

```bash
curl -fsSL https://raw.githubusercontent.com/eddacraft/kindling/main/install.sh | sh
```

The script detects your platform, verifies the release checksum, and installs
`kindling` to `~/.local/bin` by default. Add that directory to your `PATH` if the
installer asks you to.

Other install options:

- **Cargo:** `cargo install eddacraft-kindling`
- **Homebrew (macOS/Linux):** `brew install eddacraft/tap/kindling` from the same [eddacraft/homebrew-tap](https://github.com/eddacraft/homebrew-tap) that ships anvil (glibc Linux; Alpine/musl: use the install script)

- **GitHub Release:** download a prebuilt archive (with its `.sha256`) from [Releases](https://github.com/eddacraft/kindling/releases)

kindling is not published to npm; the `@eddacraft/*` packages there are the retired TypeScript engine.

Full install guide: [docs.eddacraft.ai/kindling/quickstart/install](https://docs.eddacraft.ai/kindling/quickstart/install)

## Try it with sample data

Load the bundled demo dataset so you can search and browse immediately:

```bash
kindling demo
```

This imports sample observations, capsules, summaries and pins into
`~/.kindling/demo/kindling.db`. The command prints suggested next steps,
including the exact `--db` flag for later commands.

## Search your memory

Search across captured context with full-text retrieval:

```bash
kindling search "JWT" --all-repos --db ~/.kindling/demo/kindling.db
```

Results are ranked deterministically: pins first, then the current session
summary, then provider hits with provenance explaining why each item matched.

Inside a git repository, search is scoped to that repository by default: the
repo filter is the repository root (as reported by
`git rev-parse --show-toplevel`), so it works from any subdirectory. Outside a
git repository no repo filter is applied. `kindling log` and
`kindling capsule open` record the same root as their repo scope, so what you
log is what you find.

The demo data above belongs to its own sample repository, which is why that
search passes `--all-repos`.

Override the default when you need to:

```bash
kindling search "authentication" --repo ./my-project   # a specific repo ID
kindling search "authentication" --all-repos           # every repository
kindling search "authentication" --session session-1   # narrow by session too
kindling search "authentication" --exclude-session session-2   # everything but a session
```

An explicit `--repo` always wins over auto-detection, and `--repo` and
`--all-repos` cannot be combined. The repo scope that was applied is printed
in the text output and recorded in `provenance.scopeIds` in the `--json`
output.

Narrow results with kind and time filters:

```bash
kindling search "JWT" --kind error          # only error observations
kindling search "JWT" --after "1 week ago"  # from the last week
kindling search "JWT" --kind command --after 1700000000000
```

`--kind` restricts results to observations of that kind (summaries are
excluded). `--after` and `--before` bound the observation timestamp and accept
either epoch milliseconds or a relative `<N> <unit> ago` phrase (for example
`30 minutes ago`, `2 days ago`, `1 week ago`).

Filters apply to the top 10,000 text matches. If a filtered search reaches that
limit, the output says so; narrow the query to reach weaker matches.

## Browse in a local viewer

Export your database to a self-contained HTML page and inspect it offline:

```bash
kindling browse --db ~/.kindling/demo/kindling.db --no-open
```

The command prints the path to the generated HTML file. Open it in any browser,
or omit `--no-open` to launch your default browser automatically.

## Capture context manually

You do not need an adapter to write memory. Log observations from the shell:

```bash
kindling log "JWT tokens expire after 15 minutes, not 1 hour"
kindling log --kind error "segfault in auth middleware after upgrade"
```

Open and close capsules for bounded sessions:

```bash
kindling capsule open --intent "investigating memory leak" --repo ./my-project
kindling capsule close cap_abc123 --summary "root cause: unbounded cache in SessionStore"
```

Pin important findings so they always appear first in searches:

```bash
kindling pin observation obs_abc123 --note "Root cause identified"
```

A pin is scoped to the current project root (the same root the Claude Code
hooks use), so it is also included in that project's session-start context.
Pass `--repo <id>` to scope it to a different repository ID. `--repo` sets
only the scope: the pin is still stored in the current project's database (or
the `--db` file), so it is not injected into another project's sessions.

## Optional: daemon mode for multi-tool access

When several tools or agents need to share the same project memory, start the
daemon:

```bash
kindling serve
```

The daemon listens on a Unix domain socket (`~/.kindling/kindling.sock` by
default). Rust integrations use [`kindling-client`](https://crates.io/crates/kindling-client);
Node integrations use the thin client in [`packages/kindling`](../../packages/kindling/) (from source; not on npm).
Both auto-spawn the daemon on first use if it is not already running.

## Connect your own tool

To capture context automatically from your editor, agent framework or workflow
runner, build a thin adapter over the Node client or Rust SDK.

- **Integrations matrix:** [docs/integrations.md](../integrations.md)
- **Adapter cookbook (10 minutes):** [docs/adapters/cookbook.md](../adapters/cookbook.md)
- **Minimal working example:** [examples/adapter-minimal](../../examples/adapter-minimal/)

## What next?

| Goal                                         | Where to go                                                                                          |
| -------------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| Core concepts (observations, capsules, pins) | [docs.eddacraft.ai/kindling/concepts/capsules](https://docs.eddacraft.ai/kindling/concepts/capsules) |
| CLI reference                                | [docs.eddacraft.ai/kindling/reference/cli](https://docs.eddacraft.ai/kindling/reference/cli)         |
| Rust SDK                                     | [`kindling-client` on crates.io](https://crates.io/crates/kindling-client)                           |
| OpenCode adapter                             | [`packages/kindling-adapter-opencode`](../../packages/kindling-adapter-opencode/) (from source)      |
| PocketFlow adapter                           | [`packages/kindling-adapter-pocketflow`](../../packages/kindling-adapter-pocketflow/) (from source)  |
