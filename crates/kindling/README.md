# kindling

**The local-first memory CLI for AI-assisted development.**

`kindling` captures useful development context — commands, tool calls, file edits, errors, summaries and pinned findings — and makes it searchable later. It is designed for AI coding workflows where continuity matters and context should stay local.

## Install

```bash
cargo install eddacraft-kindling
```

This installs the `kindling` binary. (The crate is published as
`eddacraft-kindling` because the bare `kindling` name on crates.io is taken by
an unrelated project; the command you run is still `kindling`.)

## Quick start

```bash
kindling demo
kindling search "JWT"
kindling browse
kindling tui
kindling wrap -- echo "hello"
kindling log "JWT tokens expire after 15 minutes, not 1 hour"
kindling status
kindling stats
```

`kindling search` reads the whole project database by default, from the
repository root or any subdirectory. Pass `--repo <id>` to filter on one
repository ID (`--all-repos` is the default and is still accepted). Pass
`--exclude-session <id>` (repeatable) to leave a session's observations and
summaries out of the ranked results, for example the current one; pins and the
current summary are still shown.

To run the daemon:

```bash
kindling serve
```

For Claude Code hook usage:

```bash
kindling hook session-start
kindling hook post-tool-use
kindling hook session-end
```

`post-tool-use` and `post-tool-use-failure` store an event that carries both
`session_id` and `tool_use_id` under a deterministic id,
`UUIDv5(763d83a8-fae6-4fde-b246-2454b1e374d2, "claude-code:<session_id>:<tool_use_id>")`.
A re-delivered event is stored once: the first stored row wins, and a re-send
with different content does not replace it. Other events get random ids.
Existing rows keep their ids.

Most users should start with the CLI and only move to the Rust SDK crates when building integrations.

## What the binary includes

The `kindling` binary provides:

- CLI commands for logging, searching, wrapping commands, capsules, pins, export/import, status and stats.
- An interactive memory browser via `kindling tui`, built with `eddacraft-tui`.
- Command capture via `kindling wrap -- <command>`, which streams output and records a command observation.
- A daemon entry point via `kindling serve`.
- Hook support for Claude Code session capture. If the daemon can't be reached, a capture hook keeps its event in the project's hook spool (`~/.kindling/projects/<project-hash>/hook-spool.ndjson`) and the next hook replays it; `kindling spool status` shows the backlog.
- Local SQLite-backed project memory.

## Building Rust integrations?

- [`kindling-client`](https://crates.io/crates/kindling-client) — daemon-backed SDK, safe across concurrent tools. The default choice.
- [`kindling-service`](https://crates.io/crates/kindling-service) — embedded, in-process, zero-IPC access.

## Documentation

Full docs: **[docs.eddacraft.ai/kindling](https://docs.eddacraft.ai/kindling/overview)**

Start with:

- [Install guide](https://docs.eddacraft.ai/kindling/quickstart/install)
- [CLI reference](https://docs.eddacraft.ai/kindling/reference/cli)
- [Configuration](https://docs.eddacraft.ai/kindling/reference/config)

## Licence

Apache-2.0
