# kindling for Claude Code

**Remember what you worked on across sessions.**

kindling automatically captures your Claude Code sessions and injects prior context when you start a new one. All data is stored locally in SQLite with full-text search.

## Install

**Prerequisite — the `kindling` binary.** The capture/injection hooks run
`kindling hook <type>`, so the `kindling` binary must be on your `PATH`.
Install it via any channel:

```bash
# prebuilt binary (recommended; Linux/macOS — no Node.js or Rust needed)
curl -fsSL https://raw.githubusercontent.com/eddacraft/kindling/main/install.sh | sh
# or from crates.io (the published crate is `eddacraft-kindling`; the binary is `kindling`)
cargo install eddacraft-kindling
```

Verify with `kindling --version`. (Hooks fail open — if the binary is missing
they no-op and never block your session.) Install the marketplace plugin
**0.1.4** together with binary **0.5.0**.

**Add the marketplace, then install the plugin:**

```
/plugin marketplace add eddacraft/kindling
/plugin install kindling@kindling-plugins
```

**Or load directly for development/testing:**

```bash
claude --plugin-dir ./plugins/kindling-claude-code
```

The plugin has no build step or npm dependencies. The capture hooks run the
`kindling` binary directly. The memory commands listed below also need `node`
on your `PATH` to run their bundled scripts.

## What It Does

When you start a Claude Code session, kindling:

1. **Opens a session capsule** to track all activity
2. **Injects prior context** from previous sessions in this project
3. **Captures tool calls** (Read, Write, Edit, Bash, etc.). See [Privacy](#privacy) for what is kept.
4. **Captures your messages** as observations
5. **Closes the capsule** when the session ends (Claude Code's `SessionEnd`), not after each response

After compaction or on resume, kindling injects one context block with your
pins, recent activity and the latest summary in the project, when available.
Before compaction, it asks the summariser to keep the current task and its
next steps.

If a session ends without `SessionEnd`, the daemon closes its capsule after
24 hours without activity by default. Set `KINDLING_ABANDONED_CAPSULE_HOURS`
in the daemon's environment to change the threshold.

All captured data is stored in a project-scoped SQLite database with FTS5 full-text search.

## Commands

| Command                                  | Description                         |
| ---------------------------------------- | ----------------------------------- |
| `/kindling:memory-search <query>`        | Search past sessions                |
| `/kindling:memory-status`                | Show database stats                 |
| `/kindling:memory-pin [note] [--ttl 7d]` | Pin last observation (optional TTL) |
| `/kindling:memory-pins`                  | List all pins                       |
| `/kindling:memory-unpin <id>`            | Remove a pin                        |
| `/kindling:memory-forget <id>`           | Redact an observation               |

## Use Cases

### Resume yesterday's work

```
/kindling:memory-search authentication
```

Shows your recent work on auth, including files edited and commands run.

### Pin important decisions

```
/kindling:memory-pin "Root cause: token expiry check was off by one"
```

Pins the last observation for quick retrieval. The pin is scoped to the
current project and is included in that project's session-start context.

### Forget something sensitive

```
/kindling:memory-forget a3f2b1c4
```

Redacts an observation from search results while preserving referential integrity.

## Configuration

Environment variables:

| Variable               | Default        | Description                                                              |
| ---------------------- | -------------- | ------------------------------------------------------------------------ |
| `KINDLING_MAX_CONTEXT` | `10`           | Maximum recent observations injected on session start                    |
| `KINDLING_REPO_ROOT`   | unset          | Project-root override, used only when the working directory is inside it |
| `KINDLING_SOCK`        | default socket | Daemon socket path override                                              |

Context injection is always on. The hooks choose the database from the project
root (see [Data Storage](#data-storage)).

## Data Storage

Data is stored locally per-project:

```
~/.kindling/projects/<project-hash>/kindling.db
```

Each project gets its own isolated database. No data is shared between projects by default.

If the kindling daemon can't be reached (it can't start, stalls, or is busy),
a capture hook doesn't drop its event: it writes it, with secrets masked as
the database would mask them, to the project's hook spool,
`~/.kindling/projects/<project-hash>/hook-spool.ndjson`, and the next hook
that reaches the daemon stores it with its original time. The spool keeps at
most 8 MiB and 7 days of events. Until an event is replayed it sits in that
file, outside `kindling forget`. To see whether capture has fallen behind, run
this in the project:

```
kindling spool status
```

It prints the pending count, the last error, and how many events were lost,
dead-lettered or dropped by the retention cap.

## Privacy

- **Local only** — no data leaves your machine
- **Secret filtering** — API keys and tokens are automatically masked
- **Tool results** — Bash is the only tool whose result is stored: its output (stdout/stderr, or the raw result if it has another shape), with known secret patterns masked and capped at about 10,000 characters. Recognised tools record selected inputs (file path, search pattern, URL, query, subagent task), and other tools, such as MCP tools, record only their argument names, not values. No other tool's result is stored, so files read with Read and pages fetched with WebFetch are not stored. Anything a Bash command prints, such as `cat` of a file, is stored. Error messages are kept for every tool, and a subagent's final output is kept (capped at about 5,000 characters), both with known secret patterns masked. There is no setting to turn tool capture off; disable the plugin to stop capture.
- **Repeated tool events** — a tool event that Claude Code delivers twice (a retried hook, or the hooks wired twice) is stored once. Its id is derived from the session and Claude Code's `tool_use_id`, and the first stored copy is kept: a re-send with different content does not replace it. Events without those ids, your messages and subagent results get random ids, and rows stored before this change keep theirs. When the hooks are wired twice, this needs every copy to run a kindling version with this change: an older binary sends no id, so its copy is still stored separately.
- **Per-project isolation** — projects don't share data
- **You control it** — delete `~/.kindling/` to clear all memory, or use `/kindling:memory-forget` for individual items

## Requirements

- Claude Code
- The `kindling` binary on your `PATH` (powers both the capture/injection hooks and the memory slash commands — see [Install](#install))
- Node.js >= 18 (already required by Claude Code; the memory slash commands are thin Node wrappers that shell out to the `kindling` binary)

## License

Apache-2.0
