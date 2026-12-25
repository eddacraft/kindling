# Integrations

kindling is a local memory engine. Integrations capture context into it (write)
or retrieve context from it (read). Most paths go through the `kindling` daemon
(`kindling serve`) or the in-process Rust service for embedded use.

This matrix is for developers who are **not** using [anvil](https://eddacraft.ai).
anvil builds on kindling with governed plans and policy; kindling itself is
tool-agnostic.

## Matrix

| Integration                                                   | Status           | Package / entry point                                                                                                                     | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| ------------------------------------------------------------- | ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| [Claude Code](https://docs.anthropic.com/en/docs/claude-code) | **Supported**    | Built into the `kindling` binary; [plugin](../plugins/kindling-claude-code/)                                                              | Hooks capture tool calls, edits, commands and errors automatically. Install the plugin from inside Claude Code: `/plugin marketplace add eddacraft/kindling`, then `/plugin install kindling@kindling-plugins`. `kindling init --claude-code` checks the setup and prints these steps.                                                                                                                                                                                                                 |
| [OpenCode](https://github.com/opencode-ai/opencode)           | **Supported**    | Bundled into the `kindling` binary; [source](../packages/kindling-adapter-opencode/) (`@eddacraft/kindling-adapter-opencode`, not on npm) | Session lifecycle adapter over the thin Node client, bundled into the binary. Install with `kindling init --opencode` (writes `~/.config/opencode/plugins/kindling.js`); the adapter is also usable from source.                                                                                                                                                                                                                                                                                       |
| [PocketFlow](https://github.com/The-Pocket/PocketFlow)        | **Supported**    | [source](../packages/kindling-adapter-pocketflow/) (`@eddacraft/kindling-adapter-pocketflow`, not on npm)                                 | Workflow node adapter; one `pocketflow_node` capsule per node. Use from source.                                                                                                                                                                                                                                                                                                                                                                                                                        |
| VS Code / Cursor / Windsurf                                   | **Supported**    | VSIX on each [GitHub Release](https://github.com/eddacraft/kindling/releases) · [source](../packages/kindling-adapter-vscode/)            | Editor capture only: the extension captures file saves, with commands for search, log, and status. It does not capture the editor's AI agent (Copilot agent mode, Cursor's agent, Windsurf Cascade): agent tool calls, commands and errors are not recorded. Terminal commands: use [`kindling wrap` in tasks.json](../packages/kindling-adapter-vscode/README.md#capture-terminal-commands-with-kindling-wrap). Install from VSIX: [Cursor and Windsurf quickstart](./quickstart/cursor-windsurf.md). |
| Plain CLI                                                     | **Supported**    | [`eddacraft-kindling`](https://crates.io/crates/eddacraft-kindling) (binary: `kindling`)                                                  | Read and write without any SDK. `kindling log`, `kindling search`, `kindling wrap`, `kindling tui`, `kindling browse`, `kindling spool status`, `kindling stats`, export/import, and more.                                                                                                                                                                                                                                                                                                             |
| Rust SDK                                                      | **Supported**    | [`kindling-client`](https://crates.io/crates/kindling-client)                                                                             | Daemon-backed client; recommended for Rust integrations. Auto-spawns `kindling serve`.                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Embedded Rust runtime                                         | **Supported**    | [`kindling-runtime`](https://crates.io/crates/kindling-runtime)                                                                           | Attaches to a running daemon or starts one in-process, so an app can bundle kindling without the CLI. Adds a spooled client and keyed generic events.                                                                                                                                                                                                                                                                                                                                                  |
| Rust SDK (embedded)                                           | **Supported**    | [`kindling-service`](https://crates.io/crates/kindling-service)                                                                           | In-process API when you want a single binary with no IPC. The client's observation, capsule and retrieval operations; keyed generic events need the client or runtime.                                                                                                                                                                                                                                                                                                                                 |
| Node client                                                   | **Supported**    | [source](../packages/kindling/) (`@eddacraft/kindling`, not on npm)                                                                       | Thin TypeScript client over the daemon. Use from source or bundle it; needs the `kindling` binary.                                                                                                                                                                                                                                                                                                                                                                                                     |
| Any editor or agent (manual)                                  | **Via CLI only** | `kindling` binary                                                                                                                         | Log observations and search from the terminal. No automatic capture until you wire an adapter.                                                                                                                                                                                                                                                                                                                                                                                                         |
| Custom adapter                                                | **Supported**    | [`packages/kindling`](../packages/kindling/) (from source) or [`kindling-client`](https://crates.io/crates/kindling-client)               | Build your own capture layer. Start with the [cookbook](./adapters/cookbook.md) and [minimal example](../examples/adapter-minimal/).                                                                                                                                                                                                                                                                                                                                                                   |

None of the Node packages are published to npm: the `@eddacraft/*` versions on
npm are the retired 0.1.x TypeScript engine and are deprecated. Install the
`kindling` binary (install script, `cargo install eddacraft-kindling` or
Homebrew) and use the Node packages from a clone of this repository.

### How this matrix is tested

`crates/kindling/tests/integration_matrix.rs` fails when a row here or in the
README's integrations table is marked Supported without a named test that
drives it. The named tests run in CI, through the daemon or in-process as the
integration does, each against temporary state rather than your real profile.
The check finds each test by name; it does not prove that the test ran, so CI
running those suites is part of the guarantee. It also checks that the matrix
links resolve and that the Claude Code plugin manifests agree with what
`kindling init --claude-code` prints.

No test performs a real install: not `install.sh`, `cargo install`,
Homebrew, `/plugin install` in Claude Code, or the VSIX in a real editor. The
release workflow checks that the VSIX version matches the tag. The tests drive
the same binary, hooks and session manager those installs provide.

## Keyed generic events (Rust)

`generic-event@1` stores an opaque payload under a schema name and a key you
choose, and returns a **receipt** once the write is durably committed. It is for
Rust integrations that need an idempotent record of their own events: replaying
a key with the same content returns the same receipt, and different content is
a conflict. kindling never parses, indexes or retrieves the payload.

Use [`kindling-client`](../crates/kindling-client/README.md#keyed-generic-events)
(`Client::append_generic_event`, `lookup_generic_event`, `forget_generic_event`)
or [`kindling-runtime`](../crates/kindling-runtime/README.md#keyed-generic-events)
(the same methods on `Runtime`, plus a feature check before the first write).
The thin TypeScript client and the embedded `kindling-service` API do not offer
it.

- **For owner-only IPC**, use the optional
  [restricted runtime](../crates/kindling-runtime/README.md#restricted-embedded-events)
  with a private home and an application-owned registry. It supports keyed
  append and lookup. Only the default runtime also offers forget.
- **Check support.** `generic_event_support()` returns the daemon's advertised
  limits. A 0.4 daemon advertises nothing, so the methods return `Unsupported`
  until the daemon is restarted on 0.5.
- **Use a dedicated kindling home.** Build the runtime with
  `RuntimeConfig::with_home`, so a 0.4 daemon a Claude Code hook started on the
  default socket cannot answer first and leave generic events `Unsupported`.
- **`project_root` is an opaque routing string.** kindling only hashes it to
  pick the project database. It never parses it, canonicalises it or uses it as
  a path. Any stable, non-empty, visible-ASCII identifier works. One logical
  project must send byte-identical bytes every time: `/repo` and `/repo/`, a
  symlink and its target, or macOS `/var/…` and `/private/var/…` reach
  different databases, and a lookup there returns `notFound`. If you send
  filesystem paths, canonicalise them first.
- **Check the project in tests.** Assert
  `receipt.scope.project_id == runtime.project_id()` before a lookup, and that a
  lookup under a different root returns `notFound`.
- **Secrets are rejected, not masked.** A payload, scope value or key that
  matches a secret rule is refused with `secret_detected`, naming the field and
  the secret classes. Rename the field and retry with the same key. Keys appear
  in clear in receipts, exports and errors, and survive forget, so never put a
  secret in one.
- **Forget is logical.** It clears the payload and keeps the key reserved.
  Older bytes can remain in the WAL, in free pages, in backups and in earlier
  export bundles.

**What a receipt guarantees.** The row survives a crash of any process, and a
power loss on a local disk that honours cache flushes. On macOS the power-loss
part holds only while every process writing the project database is kindling
0.5 or later, because 0.4 checkpoints with a plain `fsync`: stop 0.4 hooks and
daemons when you upgrade. Network filesystems, and other tools that checkpoint
the database without `checkpoint_fullfsync`, are not covered.

## Status definitions

| Status           | Meaning                                                                      |
| ---------------- | ---------------------------------------------------------------------------- |
| **Supported**    | Released artefact, built-in path or in-repo source package, maintained here. |
| **Planned**      | On the roadmap; use CLI or client APIs in the meantime.                      |
| **Via CLI only** | No dedicated adapter yet; the `kindling` binary covers read/write manually.  |

## Choosing an integration path

```text
Need automatic capture from a specific tool?
  ├─ Claude Code     → /plugin install kindling@kindling-plugins (hooks call the binary)
  ├─ OpenCode        → kindling init --opencode (bundled plugin)
  ├─ PocketFlow      → packages/kindling-adapter-pocketflow (from source)
  ├─ VS Code family  → kindling VSIX from the GitHub Release
  └─ Your own agent  → kindling-client (Rust) or packages/kindling (Node, from source)

Need manual capture from the shell?
  └─ kindling log / kindling capsule open|close

Need programmatic read/write from application code?
  ├─ Rust + shared daemon  → kindling-client
  ├─ Rust, bundled daemon  → kindling-runtime
  ├─ Rust + embedded       → kindling-service
  └─ Node/TypeScript       → packages/kindling (from source)
```

## Related documentation

- [Quickstart without Claude Code](./quickstart/without-claude-code.md)
- [Quickstart: Cursor and Windsurf](./quickstart/cursor-windsurf.md)
- [Build your adapter in 10 minutes](./adapters/cookbook.md)
- [Architecture](./architecture.md)
- [Retrieval contract](./retrieval-contract.md)
