# @eddacraft/kindling

Local memory and continuity engine for AI-assisted development.

[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](../../LICENSE)

**kindling** captures observations (tool calls, diffs, commands, errors) from AI workflows, organizes them into capsules, and makes context retrievable with deterministic, explainable results. All data is stored locally by the kindling daemon (Rust).

This package is a **thin TypeScript client** for the kindling daemon. It has no native dependencies — it speaks the daemon's v1 HTTP API over a Unix domain socket (`~/.kindling/kindling.sock`) and auto-spawns `kindling serve` on first use.

## Installation

> **Not published to npm.** kindling no longer publishes to npm. The versions of
> `@eddacraft/kindling` on npm are the retired 0.1.x TypeScript engine and are
> deprecated. Use this package from a clone of the repository, as below.

From a clone of [the repository](https://github.com/eddacraft/kindling) (Node.js 24 and pnpm required):

```bash
git clone https://github.com/eddacraft/kindling.git && cd kindling
pnpm install
pnpm --filter @eddacraft/kindling run build
```

Inside the workspace, depend on it with `"@eddacraft/kindling": "workspace:*"`. Outside it, bundle the built `packages/kindling/dist` into your own tool (the editor extension bundles the thin client this way with esbuild).

The client talks to the Rust `kindling` daemon, which is installed separately:

```bash
# via cargo
cargo install eddacraft-kindling

# or via the install script
curl -fsSL https://raw.githubusercontent.com/eddacraft/kindling/main/install.sh | sh
```

### Installation Documentation

For other installation options and detailed setup instructions, visit [kindling installation quickstart](https://docs.eddacraft.ai/kindling/quickstart/install).

## Quick Start

```typescript
import { Kindling } from '@eddacraft/kindling';

// Connect to the daemon (auto-spawns `kindling serve` on first use)
const kindling = new Kindling();

// Open a session capsule
const capsule = await kindling.openCapsule({
  kind: 'session',
  intent: 'debug authentication issue',
  scopeIds: { sessionId: 'session-1', repoId: 'my-project' },
});

// Capture observations (the daemon owns id, timestamp, and redaction)
await kindling.appendObservation(
  {
    kind: 'error',
    content: 'JWT validation failed: token expired',
    provenance: { stack: 'Error: Token expired\n  at validateToken.ts:42' },
    scopeIds: { sessionId: 'session-1' },
  },
  { capsuleId: capsule.id },
);

// Retrieve relevant context. Queries are plain text by default; pass
// queryMode: 'advanced' for FTS5 syntax. excludeSessionIds (repeatable)
// leaves those sessions out of ranked hits; pins and the current summary stay.
const results = await kindling.retrieve({
  query: 'authentication token',
  scopeIds: { sessionId: 'session-1' },
});

// Close session with summary
await kindling.closeCapsule(capsule.id, {
  generateSummary: true,
  summaryContent: 'Fixed JWT expiration check in token validation middleware',
});
```

### Session-start context

`sessionStartContext(maxResults?, { source })` returns the daemon-built Markdown a Claude Code SessionStart hook injects (pinned items, then recent activity), or `null`. Pass the SessionStart `source`: with `'compact'` or `'resume'` the block also ends with a `## Session Summary` section holding the latest session summary. Any other value gives the same output as no source.

```typescript
const markdown = await kindling.sessionStartContext(10, { source: 'resume' });
```

### Project root

Every data request carries a project root (`X-Kindling-Project`), which picks the project database. Without a `projectRoot` option, the client uses `resolveProjectRoot(process.cwd())`. You can also call `resolveProjectRoot(dir)` yourself. It applies the same rule as the Claude Code hooks, the CLI and the Rust `kindling_client::resolve_project_root`, so every integration opened on one project shares one database:

1. `KINDLING_REPO_ROOT`, returned as set, when the directory is that path or inside it.
2. The git toplevel (`git rev-parse --show-toplevel`, ignoring `GIT_DIR` and `GIT_WORK_TREE`).
3. The real path of the directory: `..` is resolved first, then symlinks (and Windows junctions) are followed with `fs.realpathSync.native`. A symlink to a non-git directory therefore shares its target's database. A path that does not exist is used as given, normalised.

## What's Included

This package exports the thin client and its types:

| Export                                       | Description                                                      |
| -------------------------------------------- | ---------------------------------------------------------------- |
| `Kindling`                                   | Daemon client: capsule lifecycle, observation capture, retrieval |
| `KindlingError`, `DaemonUnavailableError`, … | Typed errors for daemon transport and API failures               |
| `resolveConfig`, `defaultSocketPath`, …      | Configuration + socket/project resolution helpers                |
| Generated domain types                       | `Capsule`, `Observation`, `Pin`, `RetrieveResult`, and friends   |

All persistence, FTS retrieval, and concurrency are handled by the Rust daemon, not this package.

## Hook-payload fixtures (for adapter authors)

Building an adapter? Test your capture pipeline against the engine's **published,
versioned** hook-payload fixtures instead of hand-copying doc examples. Each case
pairs an adapter input with the exact observation(s) kindling produces, and every
family is derived from and drift-gated against the in-repository adapter source.
Three families ship:

| Family      | Import                                     | Case shape                                                           |
| ----------- | ------------------------------------------ | -------------------------------------------------------------------- |
| Claude Code | `@eddacraft/kindling/fixtures/claude-code` | `hookType`, `hookInput`, one `expected` observation                  |
| OpenCode    | `@eddacraft/kindling/fixtures/opencode`    | `eventType`, `event`, one `expected` observation input               |
| PocketFlow  | `@eddacraft/kindling/fixtures/pocketflow`  | Node/flow lifecycle inputs and an `expected` observation-input array |

```typescript
import claudeCode from '@eddacraft/kindling/fixtures/claude-code' with { type: 'json' };
import openCode from '@eddacraft/kindling/fixtures/opencode' with { type: 'json' };
import pocketFlow from '@eddacraft/kindling/fixtures/pocketflow' with { type: 'json' };

for (const { name, hookInput, expected } of claudeCode.cases) {
  const observation = myClaudeAdapter.map(hookInput);
  expect(observation).toMatchObject(expected);
}

for (const { name, event, expected } of openCode.cases) {
  expect(myOpenCodeAdapter.map(event)).toMatchObject(expected);
}

for (const { name, scenario, expected } of pocketFlow.cases) {
  expect(await myPocketFlowRunner.run(scenario)).toMatchObject(expected);
}
```

The original `@eddacraft/kindling/fixtures` export remains an alias for the
Claude Code family. The same JSON is published at the repo root under
`fixtures/hook-payloads/` for non-npm consumers. Pin on `fixtures.version` to
detect format changes.

## Adapters

- [`@eddacraft/kindling-adapter-opencode`](../kindling-adapter-opencode): OpenCode session integration
- [`@eddacraft/kindling-adapter-pocketflow`](../kindling-adapter-pocketflow): PocketFlow workflow integration
- [`@eddacraft/kindling-adapter-vscode`](../kindling-adapter-vscode): VS Code, Cursor and Windsurf extension (bundles this client)

## Documentation

Full documentation at [docs.eddacraft.ai/kindling](https://docs.eddacraft.ai/kindling/overview).

## Requirements

- Node.js >= 24
- ESM only (`"type": "module"`)

## License

Apache-2.0

## Related

- [anvil](https://eddacraft.ai) — policy and enforcement layer for AI-assisted development; complements kindling by enforcing what should happen rather than capturing what did.
